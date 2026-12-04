//! Local artifact adapter. Paths never enter portable artifact identities.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Maximum single-artifact byte length `Store::read` will buffer in memory.
pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

static SERIAL: AtomicU64 = AtomicU64::new(0);
#[path = "artifact_verification.rs"]
mod verification;
pub(crate) use verification::VerificationSession;
#[path = "canonical_refs.rs"]
mod canonical_refs;
#[path = "decoded_json.rs"]
mod decoded;
#[cfg(test)]
pub(crate) use decoded::TestScope as DecodeCacheScope;
#[path = "process_verified.rs"]
mod process_verified;
#[cfg(test)]
pub(crate) use process_verified::forget_store as forget_verified;
#[cfg(test)]
pub(crate) use process_verified::recorded as verified_recorded;
pub(crate) use process_verified::Fingerprint;

/// An immutable command input, borrowed only after its exact fresh bytes match.
pub(crate) enum VerifiedJson<'a> {
    Borrowed(&'a Value),
    Shared(std::sync::Arc<Value>),
}
impl std::ops::Deref for VerifiedJson<'_> {
    type Target = Value;
    fn deref(&self) -> &Value {
        match self {
            Self::Borrowed(value) => value,
            Self::Shared(value) => value,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRef {
    pub schema_id: String,
    pub schema_version: u32,
    pub sha256: String,
    pub media_type: String,
    pub byte_length: u64,
}
pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    serde_jcs::to_vec(value).map_err(|e| Error::domain("invalid_json", e.to_string()))
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn key(value: &Value) -> Result<String> {
    Ok(digest(&canonical(value)?))
}
pub fn reference(value: &Value) -> Result<ArtifactRef> {
    let bytes = canonical(value)?;
    Ok(ArtifactRef {
        schema_id: value["schema_id"]
            .as_str()
            .ok_or_else(|| Error::domain("invalid_artifact", "missing schema_id"))?
            .into(),
        schema_version: value["schema_version"]
            .as_u64()
            .ok_or_else(|| Error::domain("invalid_artifact", "missing schema_version"))?
            as u32,
        sha256: digest(&bytes),
        media_type: "application/json".into(),
        byte_length: bytes.len() as u64,
    })
}
/// Artifact versions this implementation knows. Version 2 of these schemas exists
/// only under the negotiated features `cast.chapter_slice.v1`,
/// `reading.block_language.v1` and `cast.candidate_gender.v1` (a gender on
/// cast_candidates and voice_library, which the Conductor stores and binds but
/// does not read); every other schema is version 1. A `script_fragment` has the
/// version of the Script it binds.
pub fn schema_versions(schema_id: &str) -> &'static [u32] {
    match schema_id {
        "whisperbook.reading_book"
        | "whisperbook.segmentation"
        | "whisperbook.mentions"
        | "whisperbook.attribution"
        | "whisperbook.script"
        | "whisperbook.script_fragment"
        | "whisperbook.cast_candidates"
        | "whisperbook.voice_library" => &[1, 2],
        _ => &[1],
    }
}
impl ArtifactRef {
    pub fn validate(&self) -> Result<()> {
        let schema_suffix = self.schema_id.strip_prefix("whisperbook.");
        let schema_valid = schema_suffix.is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix.as_bytes()[0].is_ascii_lowercase()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        });
        if !schema_versions(&self.schema_id).contains(&self.schema_version)
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || !schema_valid
            || self.media_type.is_empty()
        {
            return Err(Error::domain(
                "invalid_artifact_ref",
                "invalid v1 reference",
            ));
        }
        Ok(())
    }
}
/// The decoded JSON of `bytes`, which the caller has checked are the
/// artifact's (grant, length and SHA-256): its envelope and canonical form are
/// checked, through the process's decoded-JSON cache.
pub(crate) fn verified_json(artifact: &ArtifactRef, bytes: &[u8]) -> Result<std::sync::Arc<Value>> {
    let canonical_proven = match decoded::get(artifact) {
        Some(decoded::Hit::Decoded(value)) => return Ok(value),
        Some(decoded::Hit::Canonical) => true,
        None => false,
    };
    #[cfg(test)]
    DECODE_COUNTS.with(|counts| *counts.borrow_mut().entry(artifact.clone()).or_default() += 1);
    let value: Value = serde_json::from_slice(bytes)?;
    if value["schema_id"] != artifact.schema_id
        || value["schema_version"] != artifact.schema_version
        || (!canonical_proven && checked_canonical(&value, artifact)? != bytes)
    {
        return Err(Error::domain(
            "artifact_integrity",
            "JSON identity/canonicalization mismatch",
        ));
    }
    let value = std::sync::Arc::new(value);
    decoded::insert(artifact.clone(), value.clone());
    Ok(value)
}
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    /// Present only on a store made by `Store::with_read_log`.
    reads: Option<ReadLog>,
}
/// The digests a `Store` has read, in order. Shared by the clones of the store
/// that made it; for tests that bound how often an operation reads an artifact.
#[derive(Debug, Clone, Default)]
pub struct ReadLog(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
impl ReadLog {
    /// How many times the artifact with this digest was read.
    pub fn count(&self, sha256: &str) -> usize {
        self.0
            .lock()
            .map(|log| log.iter().filter(|s| s.as_str() == sha256).count())
            .unwrap_or(0)
    }
    pub fn clear(&self) {
        if let Ok(mut log) = self.0.lock() {
            log.clear();
        }
    }
}
impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            reads: None,
        }
    }
    /// A store that also records every artifact read in the returned log.
    pub fn with_read_log(root: impl Into<PathBuf>) -> (Self, ReadLog) {
        let log = ReadLog::default();
        (
            Self {
                root: root.into(),
                reads: Some(log.clone()),
            },
            log,
        )
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn read(&self, artifact: &ArtifactRef, grants: &[ArtifactRef]) -> Result<Vec<u8>> {
        artifact.validate()?;
        if !grants.contains(artifact) {
            return Err(Error::domain(
                "artifact_not_granted",
                artifact.sha256.clone(),
            ));
        }
        if artifact.byte_length > MAX_ARTIFACT_BYTES {
            return Err(Error::domain(
                "resource_exhausted",
                format!(
                    "artifact {} exceeds maximum size ({} > {})",
                    artifact.sha256, artifact.byte_length, MAX_ARTIFACT_BYTES
                ),
            ));
        }
        if let Some(log) = &self.reads {
            if let Ok(mut log) = log.0.lock() {
                log.push(artifact.sha256.clone());
            }
        }
        #[cfg(test)]
        READ_COUNTS.with(|counts| *counts.borrow_mut().entry(artifact.clone()).or_default() += 1);
        #[cfg(test)]
        count_store_read(&self.root, &artifact.sha256);
        let objects = self.root.join("objects");
        let path = objects.join(&artifact.sha256);
        let file = open_regular_object(&objects, &path)?;
        let limit = artifact.byte_length.saturating_add(1);
        let initial_cap = file.metadata()?.len().saturating_add(1).min(limit) as usize;
        let mut bytes = Vec::with_capacity(initial_cap);
        file.take(limit).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != artifact.byte_length || digest(&bytes) != artifact.sha256 {
            return Err(Error::domain("artifact_integrity", artifact.sha256.clone()));
        }
        Ok(bytes)
    }
    /// Stream-verify a non-JSON artifact's length and SHA-256 in O(1) memory without
    /// buffering into RAM, so pinned binary `whisperbook.model_asset` files larger than
    /// `MAX_ARTIFACT_BYTES` (e.g. multi-GiB GGUF weights) verify without OOM.
    pub(crate) fn verify_bytes(
        &self,
        artifact: &ArtifactRef,
        grants: &[ArtifactRef],
    ) -> Result<()> {
        artifact.validate()?;
        if !grants.contains(artifact) {
            return Err(Error::domain(
                "artifact_not_granted",
                artifact.sha256.clone(),
            ));
        }
        if let Some(log) = &self.reads {
            if let Ok(mut log) = log.0.lock() {
                log.push(artifact.sha256.clone());
            }
        }
        #[cfg(test)]
        READ_COUNTS.with(|counts| *counts.borrow_mut().entry(artifact.clone()).or_default() += 1);
        #[cfg(test)]
        count_store_read(&self.root, &artifact.sha256);
        let objects = self.root.join("objects");
        let path = objects.join(&artifact.sha256);
        let mut file = open_regular_object(&objects, &path)?;
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        let mut buf = [0u8; 64 * 1024];
        let limit = artifact.byte_length.saturating_add(1);
        let mut limited = (&mut file).take(limit);
        loop {
            match limited.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    total += n as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::Io(e)),
            }
        }
        if total != artifact.byte_length || format!("{:x}", hasher.finalize()) != artifact.sha256 {
            return Err(Error::domain("artifact_integrity", artifact.sha256.clone()));
        }
        Ok(())
    }
    /// Whether the object file of `artifact` may exist: false only when it
    /// is plainly not there (`NotFound`) inside a valid non-symlink `objects/`
    /// directory. Any other failure to examine it (permission, I/O, symlinked
    /// `objects/`, a path component that is no directory) counts as held, so
    /// that a read gives its error, as it always has.
    pub(crate) fn holds(&self, artifact: &ArtifactRef) -> bool {
        if artifact.validate().is_err() {
            return false;
        }
        match verify_objects_dir(&self.root.join("objects")) {
            Ok(()) => {}
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        }
        !matches!(
            fs::symlink_metadata(self.object(artifact)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        )
    }
    /// The one rule that lets a file go unread: `artifact` is a model file
    /// the phone does not hold, because a server runs Voice. It is accepted
    /// on its pin (digest and length, in its reference) when it is a
    /// `whisperbook.model_asset`, granted, among `pinned` (the book's pinned
    /// profile) and absent. A file that is present is read and checked.
    pub(crate) fn unheld_pinned_model(
        &self,
        artifact: &ArtifactRef,
        grants: &[ArtifactRef],
        pinned: &[ArtifactRef],
    ) -> bool {
        artifact.media_type != "application/json"
            && artifact.schema_id == "whisperbook.model_asset"
            && grants.contains(artifact)
            && pinned.contains(artifact)
            && !self.holds(artifact)
    }
    fn object(&self, artifact: &ArtifactRef) -> PathBuf {
        self.root.join("objects").join(&artifact.sha256)
    }
    /// The file of `artifact` as it is now, when it can be recorded once its
    /// bytes are verified: a regular file whose last change is settled
    /// (src/process_verified.rs). Taken before the read that verifies it.
    pub(crate) fn settled(&self, artifact: &ArtifactRef) -> Option<Fingerprint> {
        artifact.validate().ok()?;
        process_verified::settled(&self.object(artifact))
    }
    /// What an unheld pinned model is, to be recorded as verified: no file.
    /// It stands only while the file stays absent (`record_verified` and
    /// `verified_before` compare it with the file as it is then).
    pub(crate) fn absent(&self, artifact: &ArtifactRef) -> Option<Fingerprint> {
        (artifact.validate().is_ok() && !self.holds(artifact)).then_some(Fingerprint::ABSENT)
    }
    fn current(&self, artifact: &ArtifactRef) -> Option<Fingerprint> {
        process_verified::fingerprint(&self.object(artifact)).or_else(|| self.absent(artifact))
    }
    /// Records that this process verified `artifact` from `file`: its bytes
    /// against its reference (for JSON, its envelope and canonical form too)
    /// and, with their own closures, every reference in `names`, which are all
    /// it names. Nothing is recorded when the file is no longer `file`.
    pub(crate) fn record_verified(
        &self,
        artifact: &ArtifactRef,
        file: Fingerprint,
        names: &[ArtifactRef],
    ) {
        if self.current(artifact) == Some(file) {
            process_verified::record(&self.root, artifact, file, names);
        }
    }
    /// `artifact` and its whole closure, when this process verified every one
    /// of them from a file that is still the same file, and every one is
    /// `allowed` (the caller's grants: none is kept here). A member in
    /// `verified` is the caller's and is not looked into. None means: verify
    /// `artifact` in full, which gives every error a full verification gives.
    /// No artifact is read, only examined (one `lstat` each). Each member
    /// comes with whether it was recorded without a file (`Store::absent`):
    /// the caller re-checks its pin and grant, which are not kept here.
    pub(crate) fn verified_before(
        &self,
        artifact: &ArtifactRef,
        verified: &std::collections::BTreeSet<ArtifactRef>,
        allowed: impl FnMut(&ArtifactRef) -> bool,
    ) -> Option<Vec<(ArtifactRef, bool)>> {
        verify_objects_dir(&self.root.join("objects")).ok()?;
        let members = process_verified::closure(&self.root, artifact, verified, allowed)?;
        for (member, file) in &members {
            if self.current(member) != Some(*file) {
                process_verified::forget(&self.root, member);
                return None;
            }
        }
        Some(
            members
                .into_iter()
                .map(|(member, file)| ((*member).clone(), file == Fingerprint::ABSENT))
                .collect(),
        )
    }
    pub fn json(&self, artifact: &ArtifactRef, grants: &[ArtifactRef]) -> Result<Value> {
        let shared = self.json_shared(artifact, grants)?;
        Ok(std::sync::Arc::try_unwrap(shared).unwrap_or_else(|shared| (*shared).clone()))
    }
    pub(crate) fn json_shared(
        &self,
        artifact: &ArtifactRef,
        grants: &[ArtifactRef],
    ) -> Result<std::sync::Arc<Value>> {
        if artifact.media_type != "application/json" {
            return Err(Error::domain("invalid_artifact", "expected JSON"));
        }
        let bytes = self.read(artifact, grants)?;
        self.decode_verified_json(artifact, &bytes)
    }
    pub(crate) fn json_seeded<'a>(
        &self,
        artifact: &ArtifactRef,
        grants: &[ArtifactRef],
        seed: Option<(&ArtifactRef, &'a Value)>,
    ) -> Result<VerifiedJson<'a>> {
        if artifact.media_type != "application/json" {
            return Err(Error::domain("invalid_artifact", "expected JSON"));
        }
        let bytes = self.read(artifact, grants)?;
        if let Some((reference, value)) = seed.filter(|(reference, _)| *reference == artifact) {
            if value["schema_id"] == artifact.schema_id
                && value["schema_version"] == artifact.schema_version
                && seed_numbers_stable(value)
                && checked_canonical(value, reference).is_ok_and(|canonical| canonical == bytes)
            {
                return Ok(VerifiedJson::Borrowed(value));
            }
        }
        // A stale/malformed seed is only an optimization miss. Decode the
        // original fresh bytes without rereading or changing their first error.
        self.decode_verified_json(artifact, &bytes)
            .map(VerifiedJson::Shared)
    }
    /// The references a JSON artifact names, after the checks `json` makes: a
    /// JSON reference, its grant, its length and digest, its schema envelope
    /// and canonical bytes. They come in the order a walk of the decoded value
    /// meets them, each read as an `ArtifactRef` (or the error that reading
    /// gives), and an object that names a reference is not looked into.
    ///
    /// Canonical bytes are read where they lie: no `Value` of the artifact is
    /// built, and only one artifact's bytes are held at a time. Bytes the scan
    /// does not read (not canonical, or nested very deep) are decoded as by
    /// `json`, with its errors.
    pub(crate) fn json_refs(
        &self,
        artifact: &ArtifactRef,
        grants: &[ArtifactRef],
    ) -> Result<Vec<serde_json::Result<ArtifactRef>>> {
        if artifact.media_type != "application/json" {
            return Err(Error::domain("invalid_artifact", "expected JSON"));
        }
        let bytes = self.read(artifact, grants)?;
        if let Some(decoded::Hit::Decoded(value)) = decoded::get(artifact) {
            return Ok(refs_in(&value));
        }
        #[cfg(test)]
        SCAN_COUNTS.with(|counts| *counts.borrow_mut().entry(artifact.clone()).or_default() += 1);
        if let Some(scan) = canonical_refs::scan(&bytes) {
            if !scan.names(artifact) {
                return Err(Error::domain(
                    "artifact_integrity",
                    "JSON identity/canonicalization mismatch",
                ));
            }
            decoded::prove(artifact.clone());
            return Ok(scan.refs);
        }
        Ok(refs_in(&*self.decode_verified_json(artifact, &bytes)?))
    }
    fn decode_verified_json(
        &self,
        artifact: &ArtifactRef,
        bytes: &[u8],
    ) -> Result<std::sync::Arc<Value>> {
        verified_json(artifact, bytes)
    }
    pub fn write_json(&self, value: &Value) -> Result<ArtifactRef> {
        let artifact = reference(value)?;
        self.write(&artifact, &canonical(value)?)?;
        Ok(artifact)
    }
    /// Internal canonical JSON producer for large accepted projections. The
    /// producer streams already canonical object members; no complete DOM or
    /// byte vector is required solely to publish its content address.
    pub(crate) fn write_json_stream(
        &self,
        schema_id: &str,
        produce: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<ArtifactRef> {
        use sha2::Digest;
        struct HashWriter<'a> {
            file: &'a mut fs::File,
            hash: sha2::Sha256,
            length: u64,
        }
        impl Write for HashWriter<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let count = self.file.write(bytes)?;
                self.hash.update(&bytes[..count]);
                self.length += count as u64;
                Ok(count)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.file.flush()
            }
        }
        let objects = self.root.join("objects");
        ensure_objects_dir(&objects)?;
        let temp = TempFile(temp_object_path(&objects, "stream"));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp.0)?;
        let mut writer = HashWriter {
            file: &mut file,
            hash: sha2::Sha256::new(),
            length: 0,
        };
        produce(&mut writer)?;
        let reference = ArtifactRef {
            schema_id: schema_id.into(),
            schema_version: 1,
            sha256: format!("{:x}", writer.hash.finalize()),
            media_type: "application/json".into(),
            byte_length: writer.length,
        };
        reference.validate()?;
        file.sync_all()?;
        let path = objects.join(&reference.sha256);
        match publish_no_clobber(&temp.0, &path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                verify_existing_object_digest(
                    &objects,
                    &path,
                    reference.byte_length,
                    &reference.sha256,
                    "existing projection bytes differ",
                )?;
            }
            Err(e) => return Err(e.into()),
        }
        drop(temp);
        sync_objects_dir(&objects)?;
        Ok(reference)
    }
    pub fn write(&self, artifact: &ArtifactRef, bytes: &[u8]) -> Result<()> {
        artifact.validate()?;
        if digest(bytes) != artifact.sha256 || bytes.len() as u64 != artifact.byte_length {
            return Err(Error::domain(
                "artifact_integrity",
                "output bytes disagree with reference",
            ));
        }
        let objects = self.root.join("objects");
        ensure_objects_dir(&objects)?;
        let path = objects.join(&artifact.sha256);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                verify_existing_object_bytes(&objects, &path, bytes)?;
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let temp = TempFile(temp_object_path(&objects, &artifact.sha256));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp.0)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        // Linking is atomic and never overwrites an existing digest.
        match publish_no_clobber(&temp.0, &path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                verify_existing_object_bytes(&objects, &path, bytes)?;
            }
            Err(e) => return Err(e.into()),
        }
        drop(temp);
        sync_objects_dir(&objects)?;
        Ok(())
    }
    /// Verify every nested ArtifactRef against explicit grants and existing bytes.
    /// A digest traversal guard permits shared dependencies and detects cycles.
    pub fn verify_closure(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        self.verify_value(value, grants, &mut seen)
    }
    /// Verify the references written in `value` itself (a request payload)
    /// against explicit grants and existing bytes, without opening nested
    /// references: those are the dereferenced set of an operation that reads
    /// only its payload (docs/payloads.md#dereferenced-references).
    pub fn verify_refs(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        for r in crate::grants::payload_refs(value)? {
            if r.media_type == "application/json" {
                self.json(&r, grants)?;
            } else {
                self.verify_bytes(&r, grants)?;
            }
        }
        Ok(())
    }
    /// `verify_refs`, and every reference nested below those that `grants` also
    /// names, to any depth and each once. A nested reference without a grant is
    /// not opened. With the full closure granted this is `verify_closure`, in
    /// the same order; with the payload references alone it is `verify_refs`.
    pub fn verify_granted_closure(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        self.verify_granted(value, grants, &mut seen, false)
    }
    fn verify_granted(
        &self,
        value: &Value,
        grants: &[ArtifactRef],
        seen: &mut std::collections::BTreeSet<ArtifactRef>,
        nested: bool,
    ) -> Result<()> {
        for r in refs_in(value) {
            self.verify_granted_ref(r?, grants, seen, nested)?;
        }
        Ok(())
    }
    fn verify_granted_ref(
        &self,
        r: ArtifactRef,
        grants: &[ArtifactRef],
        seen: &mut std::collections::BTreeSet<ArtifactRef>,
        nested: bool,
    ) -> Result<()> {
        if nested && !grants.contains(&r) {
            return Ok(());
        }
        if seen.insert(r.clone()) {
            if r.media_type == "application/json" {
                for child in self.json_refs(&r, grants)? {
                    self.verify_granted_ref(child?, grants, seen, true)?;
                }
            } else {
                self.verify_bytes(&r, grants)?;
            }
        }
        Ok(())
    }
    /// The transitive reference closure of `roots`, roots first, each once. This
    /// is the explicit grant list a processor request needs for those inputs.
    pub fn closure(&self, roots: &[ArtifactRef]) -> Result<Vec<ArtifactRef>> {
        let mut out: Vec<ArtifactRef> = vec![];
        let mut seen: std::collections::BTreeSet<ArtifactRef> = std::collections::BTreeSet::new();
        let mut queue: std::collections::VecDeque<ArtifactRef> = roots.iter().cloned().collect();
        while let Some(r) = queue.pop_front() {
            if !seen.insert(r.clone()) {
                continue;
            }
            if r.media_type == "application/json" {
                for nested in self.json_refs(&r, std::slice::from_ref(&r))? {
                    queue.push_back(nested?);
                }
            }
            out.push(r);
        }
        Ok(out)
    }
    fn verify_value(
        &self,
        value: &Value,
        grants: &[ArtifactRef],
        seen: &mut std::collections::BTreeSet<ArtifactRef>,
    ) -> Result<()> {
        for r in refs_in(value) {
            self.verify_ref(r?, grants, seen)?;
        }
        Ok(())
    }
    fn verify_ref(
        &self,
        r: ArtifactRef,
        grants: &[ArtifactRef],
        seen: &mut std::collections::BTreeSet<ArtifactRef>,
    ) -> Result<()> {
        if seen.insert(r.clone()) {
            if r.media_type == "application/json" {
                for child in self.json_refs(&r, grants)? {
                    self.verify_ref(child?, grants, seen)?;
                }
            } else {
                self.verify_bytes(&r, grants)?;
            }
        }
        Ok(())
    }
}

/// The references a walk of `value` meets, in order, each read as an
/// `ArtifactRef`; an object that names a reference is not looked into.
pub(crate) fn refs_in(value: &Value) -> Vec<serde_json::Result<ArtifactRef>> {
    fn walk(value: &Value, out: &mut Vec<serde_json::Result<ArtifactRef>>) {
        match value {
            Value::Object(map) if map.contains_key("sha256") && map.contains_key("schema_id") => {
                out.push(serde_json::from_value(value.clone()));
            }
            Value::Object(map) => map.values().for_each(|v| walk(v, out)),
            Value::Array(list) => list.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    walk(value, &mut out);
    out
}

fn checked_canonical(value: &Value, artifact: &ArtifactRef) -> Result<Vec<u8>> {
    #[cfg(not(test))]
    let _ = artifact;
    #[cfg(test)]
    CANONICAL_COUNTS.with(|counts| *counts.borrow_mut().entry(artifact.clone()).or_default() += 1);
    canonical(value)
}

fn seed_numbers_stable(value: &Value) -> bool {
    // JCS can normalize Float(0.0) to integer 0, or round large integers.
    // Typed range consumers distinguish these serde representations. Reject
    // only seed reuse for such numbers; the original bytes still decode normally.
    const SAFE: i64 = 9_007_199_254_740_991;
    match value {
        Value::Number(number) => number.as_i64().is_some_and(|n| (-SAFE..=SAFE).contains(&n)),
        Value::Array(values) => values.iter().all(seed_numbers_stable),
        Value::Object(values) => values.values().all(seed_numbers_stable),
        _ => true,
    }
}

pub(crate) fn owned_value_bytes(value: &Value) -> usize {
    let inline = std::mem::size_of::<Value>();
    inline.saturating_add(match value {
        Value::String(text) => text.capacity(),
        Value::Array(values) => values
            .iter()
            .fold(values.capacity().saturating_mul(inline), |size, value| {
                size.saturating_add(owned_value_bytes(value))
            }),
        Value::Object(map) => map.iter().fold(1024usize, |size, (key, value)| {
            size.saturating_add(256)
                .saturating_add(key.capacity())
                .saturating_add(owned_value_bytes(value))
        }),
        _ => 0,
    })
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn temp_object_path(objects: &Path, prefix: &str) -> PathBuf {
    let seq = SERIAL.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    objects.join(format!(
        ".{prefix}-{}-{nanos}-{seq}.tmp",
        std::process::id()
    ))
}

#[cfg(unix)]
fn open_objects_dir_unix(objects: &Path) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(objects)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                Error::domain(
                    "artifact_integrity",
                    "objects directory must not be a symlink",
                )
            } else {
                Error::Io(e)
            }
        })?;
    if !dir.metadata()?.file_type().is_dir() {
        return Err(Error::Io(std::io::Error::from_raw_os_error(libc::ENOTDIR)));
    }
    Ok(dir)
}

fn verify_objects_dir(objects: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(objects)?;
    if meta.file_type().is_symlink() {
        return Err(Error::domain(
            "artifact_integrity",
            "objects directory must not be a symlink",
        ));
    }
    #[cfg(unix)]
    {
        let _ = open_objects_dir_unix(objects)?;
    }
    #[cfg(not(unix))]
    {
        if !meta.file_type().is_dir() {
            return Err(Error::Io(std::io::Error::other(
                "objects path is not a directory",
            )));
        }
    }
    Ok(())
}

fn ensure_objects_dir(objects: &Path) -> Result<()> {
    match fs::symlink_metadata(objects) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(Error::domain(
                    "artifact_integrity",
                    "objects directory must not be a symlink",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(objects)?;
        }
        Err(e) => return Err(e.into()),
    }
    verify_objects_dir(objects)
}

fn sync_objects_dir(objects: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        open_objects_dir_unix(objects)?.sync_all()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        verify_objects_dir(objects)?;
        fs::File::open(objects)?.sync_all()?;
        Ok(())
    }
}

fn open_regular_object(objects: &Path, path: &Path) -> Result<fs::File> {
    verify_objects_dir(objects)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(Error::domain(
            "artifact_integrity",
            "artifact object must be a regular file",
        ));
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(|e| {
        #[cfg(unix)]
        if e.raw_os_error() == Some(libc::ELOOP) {
            return Error::domain(
                "artifact_integrity",
                "artifact object must not be a symlink",
            );
        }
        Error::Io(e)
    })?;
    if !file.metadata()?.file_type().is_file() {
        return Err(Error::domain(
            "artifact_integrity",
            "artifact object must be a regular file",
        ));
    }
    Ok(file)
}

fn verify_existing_object_bytes(objects: &Path, path: &Path, expected: &[u8]) -> Result<()> {
    let mut file = open_regular_object(objects, path)?;
    let mut buf = [0u8; 64 * 1024];
    let mut offset = 0usize;
    let limit = (expected.len() as u64).saturating_add(1);
    let mut limited = (&mut file).take(limit);
    loop {
        let n = match limited.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e)),
        };
        let end = offset.saturating_add(n);
        if end > expected.len() || buf[..n] != expected[offset..end] {
            return Err(Error::domain("digest_collision", "existing object differs"));
        }
        offset = end;
    }
    if offset != expected.len() {
        return Err(Error::domain("digest_collision", "existing object differs"));
    }
    Ok(())
}

fn verify_existing_object_digest(
    objects: &Path,
    path: &Path,
    expected_len: u64,
    expected_sha256: &str,
    collision_message: &str,
) -> Result<()> {
    let mut file = open_regular_object(objects, path)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 64 * 1024];
    let limit = expected_len.saturating_add(1);
    let mut limited = (&mut file).take(limit);
    loop {
        let n = match limited.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e)),
        };
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    if total != expected_len || format!("{:x}", hasher.finalize()) != expected_sha256 {
        return Err(Error::domain("digest_collision", collision_message));
    }
    Ok(())
}

#[cfg(not(target_os = "android"))]
fn publish_no_clobber(temp: &Path, path: &Path) -> std::io::Result<()> {
    fs::hard_link(temp, path)
}
#[cfg(target_os = "android")]
fn publish_no_clobber(temp: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let old = std::ffi::CString::new(temp.as_os_str().as_bytes())
        .map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let new = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::ErrorKind::InvalidInput)?;
    // Android app-data SELinux forbids hard links. Kernel renameat2 preserves
    // the same atomic no-replace property without a non-atomic existence check.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod closure_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closure_preserves_transitive_grants_full_refs_canonical_envelope_and_binary_checks() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let child = store
            .write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1}))
            .unwrap();
        let parent =
            json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":child});
        store
            .verify_closure(&parent, std::slice::from_ref(&child))
            .unwrap();
        assert_eq!(
            store.verify_closure(&parent, &[]).unwrap_err().code(),
            "artifact_not_granted"
        );
        let mut alias = child.clone();
        alias.schema_id = "whisperbook.raw_book".into();
        assert_eq!(
            store
                .verify_closure(&json!([child, alias]), &[child.clone(), alias])
                .unwrap_err()
                .code(),
            "artifact_integrity"
        );
        let noncanonical = br#"{ "schema_id":"whisperbook.source_snapshot", "schema_version":1 }"#;
        let noncanonical_ref = ArtifactRef {
            schema_id: "whisperbook.source_snapshot".into(),
            schema_version: 1,
            sha256: digest(noncanonical),
            media_type: "application/json".into(),
            byte_length: noncanonical.len() as u64,
        };
        store.write(&noncanonical_ref, noncanonical).unwrap();
        assert_eq!(
            store
                .verify_closure(
                    &json!({"child":noncanonical_ref}),
                    std::slice::from_ref(&noncanonical_ref)
                )
                .unwrap_err()
                .code(),
            "artifact_integrity"
        );
        let binary = b"authored binary";
        let binary_ref = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(binary),
            media_type: "application/octet-stream".into(),
            byte_length: binary.len() as u64,
        };
        store.write(&binary_ref, binary).unwrap();
        let binary_parent = json!({"child":binary_ref});
        store
            .verify_closure(&binary_parent, std::slice::from_ref(&binary_ref))
            .unwrap();
        std::fs::write(
            store.root().join("objects").join(&binary_ref.sha256),
            b"corrupt!binary!",
        )
        .unwrap();
        assert_eq!(
            store
                .verify_closure(&binary_parent, std::slice::from_ref(&binary_ref))
                .unwrap_err()
                .code(),
            "artifact_integrity"
        );
        std::fs::write(store.root().join("objects").join(&child.sha256), b"corrupt").unwrap();
        assert_eq!(
            store
                .verify_closure(&parent, std::slice::from_ref(&child))
                .unwrap_err()
                .code(),
            "artifact_integrity"
        );
    }
}

#[cfg(test)]
mod granted_closure_tests {
    use super::*;
    use serde_json::json;

    /// conductor.plan: the full-closure checks for what a request grants, and
    /// no grant needed for a reference nested below the payload.
    #[test]
    fn granted_nested_references_are_verified_and_ungranted_ones_are_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let bytes = b"authored source";
        let source = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(bytes),
            media_type: "text/plain".into(),
            byte_length: bytes.len() as u64,
        };
        store.write(&source, bytes).unwrap();
        let raw = store
            .write_json(
                &json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_text":source}),
            )
            .unwrap();
        let reading = store
            .write_json(
                &json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw}),
            )
            .unwrap();
        let payload = json!({"reading_book":reading});
        let full = [reading.clone(), raw.clone(), source.clone()];
        let without_source = [reading.clone(), raw.clone()];
        let payload_only = [reading.clone()];

        take_read_counts();
        store.verify_closure(&payload, &full).unwrap();
        let closure = take_read_counts();
        store.verify_granted_closure(&payload, &full).unwrap();
        assert_eq!(take_read_counts(), closure);
        assert_eq!(closure.len(), 3);
        store
            .verify_granted_closure(&payload, &without_source)
            .unwrap();
        assert_eq!(take_read_counts().len(), 2);
        store
            .verify_granted_closure(&payload, &payload_only)
            .unwrap();
        assert_eq!(
            take_read_counts().into_keys().collect::<Vec<_>>(),
            payload_only
        );
        // A payload reference always needs its grant.
        assert_eq!(
            store
                .verify_granted_closure(&payload, &[raw.clone(), source.clone()])
                .unwrap_err()
                .code(),
            "artifact_not_granted"
        );

        // A granted nested object is checked as the full closure checks it;
        // the same object without a grant is not opened.
        let object = |r: &ArtifactRef| store.root().join("objects").join(&r.sha256);
        std::fs::write(object(&source), b"corrupt source!").unwrap();
        assert_eq!(
            store.verify_closure(&payload, &full).unwrap_err().code(),
            "artifact_integrity"
        );
        assert_eq!(
            store
                .verify_granted_closure(&payload, &full)
                .unwrap_err()
                .code(),
            "artifact_integrity"
        );
        store
            .verify_granted_closure(&payload, &without_source)
            .unwrap();
        std::fs::remove_file(object(&raw)).unwrap();
        assert_eq!(
            store
                .verify_granted_closure(&payload, &without_source)
                .unwrap_err()
                .code(),
            store.verify_closure(&payload, &full).unwrap_err().code()
        );
        store
            .verify_granted_closure(&payload, &payload_only)
            .unwrap();
    }
}

#[cfg(test)]
thread_local! {
    static READ_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    static DECODE_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    static CANONICAL_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    static SCAN_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}
/// Test only: how often this process read each artifact's bytes from a store,
/// by store root and digest. Unlike the thread's counts above, it tells apart
/// the stores of tests that run side by side.
#[cfg(test)]
static STORE_READS: std::sync::Mutex<std::collections::BTreeMap<(PathBuf, String), usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
#[cfg(test)]
fn count_store_read(root: &Path, sha256: &str) {
    *STORE_READS
        .lock()
        .unwrap()
        .entry((root.to_path_buf(), sha256.to_owned()))
        .or_default() += 1;
}
#[cfg(test)]
pub(crate) fn store_reads(root: &Path, sha256: &str) -> usize {
    STORE_READS
        .lock()
        .unwrap()
        .get(&(root.to_path_buf(), sha256.to_owned()))
        .copied()
        .unwrap_or(0)
}
#[cfg(test)]
pub(crate) fn take_scan_counts() -> std::collections::BTreeMap<ArtifactRef, usize> {
    SCAN_COUNTS.with(|counts| std::mem::take(&mut *counts.borrow_mut()))
}
#[cfg(test)]
pub(crate) fn take_canonical_counts() -> std::collections::BTreeMap<ArtifactRef, usize> {
    CANONICAL_COUNTS.with(|counts| std::mem::take(&mut *counts.borrow_mut()))
}
#[cfg(test)]
pub(crate) fn take_decode_counts() -> std::collections::BTreeMap<ArtifactRef, usize> {
    DECODE_COUNTS.with(|counts| std::mem::take(&mut *counts.borrow_mut()))
}
#[cfg(test)]
pub(crate) fn take_read_counts() -> std::collections::BTreeMap<ArtifactRef, usize> {
    READ_COUNTS.with(|counts| std::mem::take(&mut *counts.borrow_mut()))
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bounded_read_rejects_oversized_on_disk_and_exceeding_max_artifact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let data = b"small payload";
        let r = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(data),
            media_type: "application/octet-stream".into(),
            byte_length: data.len() as u64,
        };
        store.write(&r, data).unwrap();
        assert_eq!(store.read(&r, std::slice::from_ref(&r)).unwrap(), data);

        // Overwrite object with a much larger payload than byte_length.
        let bloated = vec![b'x'; 256 * 1024];
        fs::write(store.root().join("objects").join(&r.sha256), &bloated).unwrap();
        assert_eq!(
            store.read(&r, std::slice::from_ref(&r)).unwrap_err().code(),
            "artifact_integrity"
        );

        // Claimed byte_length above MAX_ARTIFACT_BYTES is rejected before reading.
        let huge = ArtifactRef {
            schema_id: "whisperbook.model_asset".into(),
            schema_version: 1,
            sha256: "a".repeat(64),
            media_type: "application/octet-stream".into(),
            byte_length: MAX_ARTIFACT_BYTES + 1,
        };
        assert_eq!(
            store
                .read(&huge, std::slice::from_ref(&huge))
                .unwrap_err()
                .code(),
            "resource_exhausted"
        );
    }

    #[test]
    fn write_json_stream_verifies_existing_object_via_streaming_digest() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let payload = br#"{"schema_id":"whisperbook.source_snapshot","schema_version":1}"#;
        let first = store
            .write_json_stream("whisperbook.source_snapshot", |w| {
                w.write_all(payload)?;
                Ok(())
            })
            .unwrap();
        // Writing identical bytes again succeeds via streaming collision check.
        let second = store
            .write_json_stream("whisperbook.source_snapshot", |w| {
                w.write_all(payload)?;
                Ok(())
            })
            .unwrap();
        assert_eq!(first, second);

        // Corrupt existing object (same length, then larger) -> digest_collision, no .tmp left.
        let object_path = store.root().join("objects").join(&first.sha256);
        fs::write(&object_path, vec![b'z'; payload.len()]).unwrap();
        let err = store
            .write_json_stream("whisperbook.source_snapshot", |w| {
                w.write_all(payload)?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.code(), "digest_collision");

        fs::write(&object_path, vec![b'z'; payload.len() + 1024]).unwrap();
        let err = store
            .write_json_stream("whisperbook.source_snapshot", |w| {
                w.write_all(payload)?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.code(), "digest_collision");

        let leftover_tmp = fs::read_dir(store.root().join("objects"))
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!leftover_tmp, "temporary files must be cleaned up");
    }

    #[test]
    fn closure_deduplicates_diamond_dependencies_in_bfs_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let leaf = store
            .write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1}))
            .unwrap();
        let left = store
            .write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"a":leaf}))
            .unwrap();
        let right = store
            .write_json(
                &json!({"schema_id":"whisperbook.reading_book","schema_version":1,"b":leaf}),
            )
            .unwrap();
        let root = store
            .write_json(
                &json!({"schema_id":"whisperbook.script","schema_version":1,"l":left,"r":right}),
            )
            .unwrap();
        let closed = store.closure(&[root.clone(), root.clone()]).unwrap();
        assert_eq!(closed, vec![root, left, right, leaf]);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_objects_dir_symlink_object_and_non_regular_object() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let data = b"legit bytes";
        let r = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(data),
            media_type: "application/octet-stream".into(),
            byte_length: data.len() as u64,
        };
        store.write(&r, data).unwrap();

        // Replace object file with symlink pointing to an external file with identical bytes.
        let external = dir.path().join("external");
        fs::write(&external, data).unwrap();
        let object_path = store.root().join("objects").join(&r.sha256);
        fs::remove_file(&object_path).unwrap();
        symlink(&external, &object_path).unwrap();

        assert_eq!(
            store.read(&r, std::slice::from_ref(&r)).unwrap_err().code(),
            "artifact_integrity"
        );
        assert_eq!(
            store.write(&r, data).unwrap_err().code(),
            "artifact_integrity"
        );

        // Replace object with a directory (non-regular file).
        fs::remove_file(&object_path).unwrap();
        fs::create_dir(&object_path).unwrap();
        assert_eq!(
            store.read(&r, std::slice::from_ref(&r)).unwrap_err().code(),
            "artifact_integrity"
        );
        fs::remove_dir(&object_path).unwrap();

        // Replace objects/ itself with a symlink to another directory.
        let real_objects = dir.path().join("real_objects");
        fs::create_dir(&real_objects).unwrap();
        fs::write(real_objects.join(&r.sha256), data).unwrap();
        fs::remove_dir_all(store.root().join("objects")).unwrap();
        symlink(&real_objects, store.root().join("objects")).unwrap();

        assert_eq!(
            store.read(&r, std::slice::from_ref(&r)).unwrap_err().code(),
            "artifact_integrity"
        );
        assert_eq!(
            store.write(&r, data).unwrap_err().code(),
            "artifact_integrity"
        );
        assert_eq!(
            store
                .write_json_stream("whisperbook.source_snapshot", |w| {
                    w.write_all(
                        br#"{"schema_id":"whisperbook.source_snapshot","schema_version":1}"#,
                    )?;
                    Ok(())
                })
                .unwrap_err()
                .code(),
            "artifact_integrity"
        );
    }
}

#[cfg(test)]
#[path = "seeded_json_tests.rs"]
mod seeded_tests;
