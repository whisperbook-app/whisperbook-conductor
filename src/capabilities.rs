//! Contracts v2.0 `Capabilities` parsing, profile matching, and language matching.
//! Advisory `runtime_hints` are ignored when matching profiles.

use crate::{
    artifact::{canonical, validate_ref, ArtifactRef},
    Error, Result,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

fn invalid(message: impl Into<String>) -> Error {
    Error::domain("invalid_capabilities", message)
}

fn unique_nonempty(items: &[String], name: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for item in items {
        if item.is_empty() || !seen.insert(item) {
            return Err(invalid(format!(
                "{name} must contain unique nonempty strings"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub wire_version: String,
    pub adapter_id: String,
    pub adapter_version: String,
    #[serde(default)]
    pub transport: Option<String>,
    pub operations: Vec<Operation>,
    pub diagnostic: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub operation_id: String,
    pub operation_versions: Vec<u64>,
    pub input_schema_versions: Vec<SchemaVersions>,
    pub output_schema_versions: Vec<SchemaVersions>,
    pub features: Vec<String>,
    pub languages: Vec<String>,
    pub media_types: Vec<String>,
    pub profiles: Vec<ProfileEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaVersions {
    pub schema_id: String,
    pub versions: Vec<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileEntry {
    pub profile_id: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub model_assets: Vec<ArtifactRef>,
    pub semantic_settings: Map<String, Value>,
    #[serde(default)]
    pub default_runtime_hints: Option<Value>,
    #[serde(default)]
    pub languages: Option<Vec<String>>,
    #[serde(default)]
    pub features: Option<Vec<String>>,
    #[serde(default)]
    pub pack: Option<Value>,
    #[serde(default)]
    pub option_values: Option<Value>,
    #[serde(default)]
    pub licences: Option<Vec<Value>>,
}

const KNOWN_OPERATIONS: [&str; 18] = [
    "document.capture",
    "document.extract",
    "document.prepare",
    "document.reconcile",
    "cast.segment",
    "cast.mentions",
    "cast.reconcile",
    "cast.attribute",
    "cast.describe",
    "conductor.plan",
    "conductor.plan_window",
    "voice.suggest",
    "voice.prepare",
    "voice.synthesize",
    "voice.timing",
    "voice.render",
    "voice.preview",
    "voice.export",
];

fn valid_v2_wire_version(version: &str) -> bool {
    let mut parts = version.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("2"), Some(minor), Some(patch), None) => {
            !minor.is_empty()
                && minor.bytes().all(|b| b.is_ascii_digit())
                && !patch.is_empty()
                && patch.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

impl Capabilities {
    pub fn parse(value: &Value) -> Result<Self> {
        let caps: Self =
            serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))?;
        if !valid_v2_wire_version(&caps.wire_version)
            || caps.adapter_id.is_empty()
            || caps.adapter_version.is_empty()
        {
            return Err(invalid(
                "capabilities must declare wire_version 2.x.y and adapter identity",
            ));
        }
        if let Some(transport) = &caps.transport {
            if !matches!(
                transport.as_str(),
                "in_process" | "plugin_binder" | "companion_https"
            ) {
                return Err(invalid("unknown capabilities transport"));
            }
        }
        for op in &caps.operations {
            if !KNOWN_OPERATIONS.contains(&op.operation_id.as_str()) {
                return Err(invalid(format!("unknown operation {}", op.operation_id)));
            }
            if op.operation_versions.is_empty()
                || op.operation_versions.contains(&0)
                || op.operation_versions.iter().collect::<BTreeSet<_>>().len()
                    != op.operation_versions.len()
            {
                return Err(invalid(
                    "operation_versions must be unique positive integers",
                ));
            }
            for list in [&op.input_schema_versions, &op.output_schema_versions] {
                for entry in list {
                    if entry.schema_id.is_empty()
                        || entry.versions.is_empty()
                        || entry.versions.contains(&0)
                    {
                        return Err(invalid(
                            "schema version entry must be nonempty and positive",
                        ));
                    }
                }
            }
            unique_nonempty(&op.features, "features")?;
            unique_nonempty(&op.languages, "languages")?;
            unique_nonempty(&op.media_types, "media_types")?;
            if op.profiles.is_empty() {
                return Err(invalid("operation must advertise at least one profile"));
            }
            for entry in &op.profiles {
                if entry.profile_id.is_empty()
                    || entry.adapter_id.is_empty()
                    || entry.adapter_version.is_empty()
                {
                    return Err(invalid("profile entry fields must be nonempty"));
                }
                for asset in &entry.model_assets {
                    validate_ref(asset)?;
                }
                if let Some(languages) = &entry.languages {
                    if languages.is_empty() {
                        return Err(invalid(
                            "profile entry languages must be nonempty when present",
                        ));
                    }
                    unique_nonempty(languages, "profile languages")?;
                }
                if let Some(features) = &entry.features {
                    unique_nonempty(features, "profile features")?;
                }
            }
        }
        Ok(caps)
    }

    pub fn operation(&self, id: &str) -> Option<&Operation> {
        self.operations.iter().find(|op| op.operation_id == id)
    }
}

impl Operation {
    pub fn accepts(&self, schema_id: &str, version: u64) -> bool {
        self.input_schema_versions
            .iter()
            .any(|s| s.schema_id == schema_id && s.versions.contains(&version))
    }

    pub fn emits(&self, schema_id: &str, version: u64) -> bool {
        self.output_schema_versions
            .iter()
            .any(|s| s.schema_id == schema_id && s.versions.contains(&version))
    }

    /// Match a pinned `ExecutionProfile` against advertised profile entries by semantic identity
    /// (`profile_id`, `adapter_id`, `adapter_version`, `model_assets`, `semantic_settings`),
    /// ignoring `runtime_hints`.
    pub fn entry(&self, profile: &Value) -> Option<&ProfileEntry> {
        let id = profile["profile_id"].as_str()?;
        let adapter = profile["adapter_id"].as_str()?;
        let version = profile["adapter_version"].as_str()?;
        let assets: Vec<ArtifactRef> =
            serde_json::from_value(profile["model_assets"].clone()).ok()?;
        let sem = profile["semantic_settings"].as_object()?;
        let mut sem_clean = sem.clone();
        sem_clean.remove("timing_granularity");
        let sem_bytes = canonical(&Value::Object(sem_clean)).ok()?;

        self.profiles.iter().find(|e| {
            let mut e_sem = e.semantic_settings.clone();
            e_sem.remove("timing_granularity");
            e.profile_id == id
                && e.adapter_id == adapter
                && e.adapter_version == version
                && e.model_assets == assets
                && canonical(&Value::Object(e_sem)).ok().as_deref() == Some(sem_bytes.as_slice())
        })
    }

    pub fn entry_languages<'a>(&'a self, entry: &'a ProfileEntry) -> &'a [String] {
        entry.languages.as_deref().unwrap_or(&self.languages)
    }

    pub fn supports(&self, entry: Option<&ProfileEntry>, feature: &str) -> bool {
        let list = entry
            .and_then(|e| e.features.as_deref())
            .unwrap_or(&self.features);
        list.iter().any(|f| f == feature)
    }
}

/// BCP-47 language tag matching (case-insensitive exact or primary-subtag match).
pub fn language_matches(text_language: &str, advertised: &[String]) -> bool {
    let text = text_language.to_ascii_lowercase();
    let primary = text.split('-').next().unwrap_or(&text);
    advertised.iter().any(|tag| {
        let lower = tag.to_ascii_lowercase();
        lower == text || lower == primary
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_semantic_profile_ignoring_runtime_hints() {
        let caps = Capabilities::parse(&json!({
            "wire_version": "2.0.0",
            "adapter_id": "whisperbook-voice",
            "adapter_version": "2.0.0",
            "transport": "in_process",
            "diagnostic": false,
            "operations": [{
                "operation_id": "voice.render",
                "operation_versions": [2],
                "input_schema_versions": [{"schema_id": "whisperbook.script", "versions": [2]}],
                "output_schema_versions": [{"schema_id": "whisperbook.take", "versions": [2]}],
                "features": [],
                "languages": ["en", "fr"],
                "media_types": ["application/json", "audio/ogg"],
                "profiles": [{
                    "profile_id": "supertonic3-v2",
                    "adapter_id": "whisperbook-voice",
                    "adapter_version": "2.0.0",
                    "model_assets": [],
                    "semantic_settings": {"encoding": "opus", "sample_rate": 44100},
                    "default_runtime_hints": {"num_threads": 2, "accelerator": "cpu"},
                    "languages": ["en", "fr"]
                }]
            }]
        }))
        .unwrap();
        let op = caps.operation("voice.render").unwrap();
        let profile = json!({
            "profile_id": "supertonic3-v2",
            "adapter_id": "whisperbook-voice",
            "adapter_version": "2.0.0",
            "model_assets": [],
            "semantic_settings": {"encoding": "opus", "sample_rate": 44100},
            "runtime_hints": {"num_threads": 8, "accelerator": "npu"}
        });
        assert!(op.entry(&profile).is_some());
        assert!(language_matches("en-US", &["en".into()]));
        assert!(!language_matches("fr", &["fr-FR".into()]));
    }
}
