//! Content-addressed artifact store facade backed by `whisperbook-wire` (ADR 0023).
//! Paths never enter portable artifact identities.

use crate::{Error, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

pub use whisperbook_wire::{ArtifactRef, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION, WIRE_VERSION};

/// Maximum single-artifact byte length `Store::read` will buffer in memory.
pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;

/// RFC 8785 canonical JSON bytes.
pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    whisperbook_wire::canonical_bytes(value, MAX_ARTIFACT_BYTES as usize).map_err(Error::from)
}

/// Lowercase hex SHA-256 of raw bytes.
pub fn digest(bytes: &[u8]) -> String {
    whisperbook_wire::sha256_hex(bytes)
}

/// Lowercase hex SHA-256 of RFC 8785 canonical JSON bytes.
pub fn key(value: &Value) -> Result<String> {
    whisperbook_wire::canonical_sha256(value, MAX_ARTIFACT_BYTES as usize)
        .map(|(_, sha)| sha)
        .map_err(Error::from)
}

/// Compute the v2 `ArtifactRef` of a JSON artifact value.
pub fn reference(value: &Value) -> Result<ArtifactRef> {
    let schema_id = value["schema_id"]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_artifact", "missing schema_id"))?;
    let schema_version = value["schema_version"]
        .as_u64()
        .ok_or_else(|| Error::domain("invalid_artifact", "missing schema_version"))?
        as u32;
    if schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(Error::domain(
            "unsupported_version",
            format!("expected schema_version {ARTIFACT_SCHEMA_VERSION}, got {schema_version}"),
        ));
    }
    let bytes = canonical(value)?;
    let r = ArtifactRef {
        schema_id: schema_id.to_owned(),
        schema_version,
        sha256: digest(&bytes),
        media_type: "application/json".into(),
        byte_length: bytes.len() as u64,
    };
    validate_ref(&r)?;
    Ok(r)
}

/// Validate that an `ArtifactRef` conforms to Contracts v2.0 (`schema_version == 2`).
pub fn validate_ref(artifact: &ArtifactRef) -> Result<()> {
    artifact
        .validate_format()
        .map_err(|e| Error::domain("invalid_artifact_ref", e.to_string()))?;
    if artifact.schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(Error::domain(
            "invalid_artifact_ref",
            format!(
                "expected schema_version {ARTIFACT_SCHEMA_VERSION}, got {}",
                artifact.schema_version
            ),
        ));
    }
    Ok(())
}

/// Parse and verify canonical JSON bytes against an `ArtifactRef` using strict JSON parsing
/// (rejecting duplicate keys and unsafe integers) and RFC 8785 canonical byte equality.
pub(crate) fn verified_json(artifact: &ArtifactRef, bytes: &[u8]) -> Result<Arc<Value>> {
    validate_ref(artifact)?;
    if artifact.media_type != "application/json" {
        return Err(Error::domain("invalid_artifact", "expected JSON"));
    }
    if bytes.len() as u64 != artifact.byte_length || digest(bytes) != artifact.sha256 {
        return Err(Error::domain("artifact_integrity", artifact.sha256.clone()));
    }
    let value = whisperbook_wire::verify_canonical_json(bytes)
        .map_err(|e| Error::domain("artifact_integrity", e.to_string()))?;
    if value["schema_id"] != artifact.schema_id
        || value["schema_version"] != artifact.schema_version
    {
        return Err(Error::domain(
            "artifact_integrity",
            "JSON schema_id/schema_version envelope mismatch",
        ));
    }
    Ok(Arc::new(value))
}

/// Local CAS store adapter backed by `whisperbook_wire::Store`.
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

    fn wire_store(&self, grants: &[ArtifactRef]) -> whisperbook_wire::Store {
        let limits = whisperbook_wire::StoreLimits {
            max_input_bytes: u64::MAX,
            max_output_bytes: MAX_ARTIFACT_BYTES,
            max_object_bytes: MAX_ARTIFACT_BYTES as usize,
            max_reads: usize::MAX,
            max_stream_bytes: u64::MAX,
            max_model_bytes: u64::MAX,
        };
        whisperbook_wire::Store::granted(&self.root, grants, limits)
    }

    pub fn read(&self, artifact: &ArtifactRef, grants: &[ArtifactRef]) -> Result<Vec<u8>> {
        validate_ref(artifact)?;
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
        let bytes = self
            .wire_store(grants)
            .read_bytes(artifact)
            .map_err(Error::from)?;
        Ok(Arc::try_unwrap(bytes).unwrap_or_else(|arc| (*arc).clone()))
    }

    /// Stream-verify a non-JSON artifact's length and SHA-256 in O(1) RAM so large
    /// pinned binary `whisperbook.model_asset` weights verify without OOM.
    pub fn verify_bytes(&self, artifact: &ArtifactRef, grants: &[ArtifactRef]) -> Result<()> {
        validate_ref(artifact)?;
        if !grants.contains(artifact) {
            return Err(Error::domain(
                "artifact_not_granted",
                artifact.sha256.clone(),
            ));
        }
        let objects = self.root.join("objects");
        let path = objects.join(&artifact.sha256);
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(Error::domain(
                "artifact_integrity",
                "object must be a regular non-symlink file",
            ));
        }
        let mut file = fs::File::open(&path)?;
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

    /// Whether the object file exists on disk inside `objects/`.
    pub fn holds(&self, artifact: &ArtifactRef) -> bool {
        if validate_ref(artifact).is_err() {
            return false;
        }
        let objects = self.root.join("objects");
        match fs::symlink_metadata(&objects) {
            Ok(m) if !m.file_type().is_symlink() && m.file_type().is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            _ => return true,
        }
        !matches!(
            fs::symlink_metadata(objects.join(&artifact.sha256)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        )
    }

    /// Accept an absent `whisperbook.model_asset` on its pinned reference when
    /// granted, pinned in the book profile, and absent locally (remote execution).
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

    pub fn json(&self, artifact: &ArtifactRef, grants: &[ArtifactRef]) -> Result<Value> {
        let shared = self.json_shared(artifact, grants)?;
        Ok(Arc::try_unwrap(shared).unwrap_or_else(|arc| (*arc).clone()))
    }

    pub fn json_shared(
        &self,
        artifact: &ArtifactRef,
        grants: &[ArtifactRef],
    ) -> Result<Arc<Value>> {
        validate_ref(artifact)?;
        if artifact.media_type != "application/json" {
            return Err(Error::domain("invalid_artifact", "expected JSON"));
        }
        if !grants.contains(artifact) {
            return Err(Error::domain(
                "artifact_not_granted",
                artifact.sha256.clone(),
            ));
        }
        self.wire_store(grants)
            .read_json_value(artifact, &artifact.schema_id, &[ARTIFACT_SCHEMA_VERSION])
            .map_err(Error::from)
    }

    pub fn write_json(&self, value: &Value) -> Result<ArtifactRef> {
        let schema_id = value["schema_id"]
            .as_str()
            .ok_or_else(|| Error::domain("invalid_artifact", "missing schema_id"))?;
        let schema_version = value["schema_version"]
            .as_u64()
            .ok_or_else(|| Error::domain("invalid_artifact", "missing schema_version"))?
            as u32;
        if schema_version != ARTIFACT_SCHEMA_VERSION {
            return Err(Error::domain(
                "unsupported_version",
                format!("expected schema_version {ARTIFACT_SCHEMA_VERSION}, got {schema_version}"),
            ));
        }
        self.wire_store(&[])
            .put_json(schema_id, value)
            .map_err(Error::from)
    }

    pub fn write(&self, artifact: &ArtifactRef, bytes: &[u8]) -> Result<()> {
        validate_ref(artifact)?;
        if digest(bytes) != artifact.sha256 || bytes.len() as u64 != artifact.byte_length {
            return Err(Error::domain(
                "artifact_integrity",
                "output bytes disagree with reference",
            ));
        }
        let written = self
            .wire_store(&[])
            .put_bytes(
                &artifact.schema_id,
                artifact.schema_version,
                &artifact.media_type,
                bytes,
            )
            .map_err(Error::from)?;
        if written != *artifact {
            return Err(Error::domain(
                "artifact_integrity",
                "written reference differs from expected artifact",
            ));
        }
        Ok(())
    }

    /// Verify every nested `ArtifactRef` against explicit grants and existing bytes.
    pub fn verify_closure(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        self.verify_closure_with_pinned(value, grants, &[])
    }

    /// Verify every nested `ArtifactRef`, allowing unheld pinned `whisperbook.model_asset` files.
    pub fn verify_closure_with_pinned(
        &self,
        value: &Value,
        grants: &[ArtifactRef],
        pinned: &[ArtifactRef],
    ) -> Result<()> {
        let mut seen = HashSet::new();
        self.verify_value(value, grants, pinned, &mut seen)
    }

    /// Verify only direct payload references without traversing nested JSON references.
    pub fn verify_refs(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        for r in crate::grants::payload_refs(value)? {
            if r.media_type == "application/json" {
                self.json_shared(&r, grants)?;
            } else {
                self.verify_bytes(&r, grants)?;
            }
        }
        Ok(())
    }

    /// Verify direct references and every nested reference that is also granted.
    pub fn verify_granted_closure(&self, value: &Value, grants: &[ArtifactRef]) -> Result<()> {
        let mut seen = HashSet::new();
        self.verify_granted(value, grants, &mut seen, false)
    }

    fn verify_granted(
        &self,
        value: &Value,
        grants: &[ArtifactRef],
        seen: &mut HashSet<ArtifactRef>,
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
        seen: &mut HashSet<ArtifactRef>,
        nested: bool,
    ) -> Result<()> {
        if nested && !grants.contains(&r) {
            return Ok(());
        }
        if seen.insert(r.clone()) {
            if r.media_type == "application/json" {
                let doc = self.json_shared(&r, grants)?;
                for child in refs_in(&doc) {
                    self.verify_granted_ref(child?, grants, seen, true)?;
                }
            } else {
                self.verify_bytes(&r, grants)?;
            }
        }
        Ok(())
    }

    /// Transitive reference closure of `roots`, roots first, each once.
    pub fn closure(&self, roots: &[ArtifactRef]) -> Result<Vec<ArtifactRef>> {
        let mut out: Vec<ArtifactRef> = vec![];
        let mut seen: HashSet<ArtifactRef> = HashSet::new();
        let mut queue: VecDeque<ArtifactRef> = roots.iter().cloned().collect();
        while let Some(r) = queue.pop_front() {
            if !seen.insert(r.clone()) {
                continue;
            }
            if r.media_type == "application/json" {
                let doc = self.json_shared(&r, std::slice::from_ref(&r))?;
                for nested in refs_in(&doc) {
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
        pinned: &[ArtifactRef],
        seen: &mut HashSet<ArtifactRef>,
    ) -> Result<()> {
        for r in refs_in(value) {
            self.verify_ref(r?, grants, pinned, seen)?;
        }
        Ok(())
    }

    fn verify_ref(
        &self,
        r: ArtifactRef,
        grants: &[ArtifactRef],
        pinned: &[ArtifactRef],
        seen: &mut HashSet<ArtifactRef>,
    ) -> Result<()> {
        if !seen.insert(r.clone()) {
            return Ok(());
        }
        if r.media_type == "application/json" {
            let doc = self.json_shared(&r, grants)?;
            for child in refs_in(&doc) {
                self.verify_ref(child?, grants, pinned, seen)?;
            }
        } else if !self.unheld_pinned_model(&r, grants, pinned) {
            self.verify_bytes(&r, grants)?;
        }
        Ok(())
    }
}

/// Extract all `ArtifactRef` objects encountered in a JSON value in walk order.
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
