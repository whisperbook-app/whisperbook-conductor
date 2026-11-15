//! Local artifact adapter. Paths never enter portable artifact identities.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
#[path = "artifact_verification.rs"]
mod verification;
pub(crate) use verification::VerificationSession;
#[path = "decoded_json.rs"]
mod decoded;
#[cfg(test)]
pub(crate) use decoded::TestScope as DecodeCacheScope;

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
        if self.schema_version != 1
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
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}
impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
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
        #[cfg(test)]
        READ_COUNTS.with(|counts| *counts.borrow_mut().entry(artifact.clone()).or_default() += 1);
        let bytes = fs::read(self.root.join("objects").join(&artifact.sha256))?;
        if bytes.len() as u64 != artifact.byte_length || digest(&bytes) != artifact.sha256 {
            return Err(Error::domain("artifact_integrity", artifact.sha256.clone()));
        }
        Ok(bytes)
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
    fn decode_verified_json(
        &self,
        artifact: &ArtifactRef,
        bytes: &[u8],
    ) -> Result<std::sync::Arc<Value>> {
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
        fs::create_dir_all(&objects)?;
        let temp = objects.join(format!(
            ".stream-{}-{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let outcome = (|| {
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp)?;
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
            match publish_no_clobber(&temp, &path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let existing = fs::read(&path)?;
                    if existing.len() as u64 != reference.byte_length
                        || digest(&existing) != reference.sha256
                    {
                        return Err(Error::domain(
                            "digest_collision",
                            "existing projection bytes differ",
                        ));
                    }
                }
                Err(e) => return Err(e.into()),
            }
            fs::File::open(&objects)?.sync_all()?;
            Ok(reference)
        })();
        let _ = fs::remove_file(temp);
        outcome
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
        fs::create_dir_all(&objects)?;
        let path = objects.join(&artifact.sha256);
        if path.exists() {
            if fs::read(path)? != bytes {
                return Err(Error::domain("digest_collision", "existing object differs"));
            }
            return Ok(());
        }
        let temp = objects.join(format!(
            ".{}-{}-{}.tmp",
            artifact.sha256,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        // Linking is atomic and never overwrites an existing digest.
        match publish_no_clobber(&temp, &path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::read(&path)? != bytes {
                    let _ = fs::remove_file(&temp);
                    return Err(Error::domain("digest_collision", "existing object differs"));
                }
            }
            Err(e) => {
                let _ = fs::remove_file(&temp);
                return Err(e.into());
            }
        }
        if temp.exists() {
            fs::remove_file(temp)?;
        }
        fs::File::open(objects)?.sync_all()?;
        Ok(())
    }
    /// Verify every nested ArtifactRef against explicit grants and existing bytes.
    /// A digest traversal guard permits shared dependencies and detects cycles.
    pub fn verify_closure(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        self.verify_value(value, grants, &mut seen)
    }
    fn verify_value(
        &self,
        value: &Value,
        grants: &[ArtifactRef],
        seen: &mut std::collections::BTreeSet<ArtifactRef>,
    ) -> Result<()> {
        match value {
            Value::Object(map) if map.contains_key("sha256") && map.contains_key("schema_id") => {
                let r: ArtifactRef = serde_json::from_value(value.clone())?;
                if seen.insert(r.clone()) {
                    if r.media_type == "application/json" {
                        let doc = self.json(&r, grants)?;
                        self.verify_value(&doc, grants, seen)?;
                    } else {
                        self.read(&r, grants)?;
                    }
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    self.verify_value(v, grants, seen)?;
                }
            }
            Value::Array(list) => {
                for v in list {
                    self.verify_value(v, grants, seen)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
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
thread_local! {
    static READ_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    static DECODE_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    static CANONICAL_COUNTS: std::cell::RefCell<std::collections::BTreeMap<ArtifactRef, usize>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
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
#[path = "seeded_json_tests.rs"]
mod seeded_tests;
