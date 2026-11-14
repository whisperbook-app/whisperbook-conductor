//! Pure reading of a processor `describe` document (capabilities.schema.json):
//! structural validation, profile-entry identity, per-entry languages and
//! features, and exact language-tag matching. No store, clock or database.
use crate::{artifact::ArtifactRef, Error, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Capability-only token: the operation accepts grants of its dereferenced set.
pub const GRANTS_DEREFERENCED_FEATURE: &str = "grants.dereferenced.v1";

const OPERATIONS: [&str; 15] = [
    "document.capture",
    "document.extract",
    "document.prepare",
    "document.reconcile",
    "cast.segment",
    "cast.mentions",
    "cast.reconcile",
    "cast.attribute",
    "cast.describe",
    "voice.suggest",
    "conductor.plan",
    "voice.prepare",
    "voice.synthesize",
    "voice.timing",
    "voice.export",
];

fn invalid(message: impl Into<String>) -> Error {
    Error::domain("invalid_capabilities", message)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub wire_version: String,
    pub adapter_id: String,
    pub adapter_version: String,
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
    pub settings: Map<String, Value>,
    #[serde(default)]
    pub languages: Option<Vec<String>>,
    #[serde(default)]
    pub features: Option<Vec<String>>,
}

/// What a profile entry claims about one feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Honours {
    Yes,
    No,
    /// The entry lists no `features`: it makes no per-entry claim.
    NotInferable,
}

/// Exact language-tag equality, ASCII case-insensitive, with no prefix or region fallback.
pub fn language_matches(requested: &str, advertised: &[String]) -> bool {
    advertised.iter().any(|a| a.eq_ignore_ascii_case(requested))
}

fn unique(list: &[String]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    list.iter().all(|item| seen.insert(item))
}

impl Capabilities {
    /// Structural validation against capabilities.schema.json.
    pub fn parse(value: &Value) -> Result<Self> {
        let caps: Self =
            serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))?;
        let version_ok = caps
            .wire_version
            .strip_prefix("1.")
            .and_then(|rest| rest.split_once('.'))
            .is_some_and(|(minor, patch)| {
                [minor, patch]
                    .iter()
                    .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            });
        if !version_ok {
            return Err(invalid("wire_version must be 1.MINOR.PATCH"));
        }
        if caps.adapter_id.is_empty() || caps.adapter_version.is_empty() {
            return Err(invalid("adapter_id and adapter_version must be nonempty"));
        }
        for op in &caps.operations {
            if !OPERATIONS.contains(&op.operation_id.as_str()) {
                return Err(invalid(format!("unknown operation {}", op.operation_id)));
            }
            let versions_ok = |list: &[u64]| !list.is_empty() && list.iter().all(|v| *v >= 1);
            if !versions_ok(&op.operation_versions)
                || op
                    .input_schema_versions
                    .iter()
                    .chain(&op.output_schema_versions)
                    .any(|s| s.schema_id.is_empty() || !versions_ok(&s.versions))
                || op
                    .features
                    .iter()
                    .chain(&op.languages)
                    .chain(&op.media_types)
                    .any(String::is_empty)
                || op.profiles.is_empty()
            {
                return Err(invalid(format!(
                    "{} has an invalid version, string or empty profile list",
                    op.operation_id
                )));
            }
            for entry in &op.profiles {
                let languages_ok = entry
                    .languages
                    .as_ref()
                    .is_none_or(|l| !l.is_empty() && unique(l) && l.iter().all(|t| !t.is_empty()));
                let features_ok = entry
                    .features
                    .as_ref()
                    .is_none_or(|f| unique(f) && f.iter().all(|t| !t.is_empty()));
                if entry.profile_id.is_empty()
                    || entry.adapter_id.is_empty()
                    || entry.adapter_version.is_empty()
                    || !languages_ok
                    || !features_ok
                    || entry.model_assets.iter().any(|a| {
                        a.sha256.len() != 64
                            || !a
                                .sha256
                                .bytes()
                                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                            || !a.schema_id.starts_with("whisperbook.")
                            || a.schema_version == 0
                            || a.media_type.is_empty()
                    })
                {
                    return Err(invalid(format!(
                        "{} has an invalid profile entry",
                        op.operation_id
                    )));
                }
            }
        }
        Ok(caps)
    }
    /// The advertised operation at operation_version 1.
    pub fn operation(&self, operation_id: &str) -> Option<&Operation> {
        self.operations
            .iter()
            .find(|o| o.operation_id == operation_id && o.operation_versions.contains(&1))
    }
}

impl ProfileEntry {
    /// The execution_profile tuple that identifies this entry.
    pub fn execution_profile(&self) -> Value {
        json!({"profile_id":self.profile_id,"adapter_id":self.adapter_id,"adapter_version":self.adapter_version,"model_assets":self.model_assets,"settings":self.settings})
    }
}

impl Operation {
    /// The one entry whose complete execution_profile tuple equals `profile`.
    pub fn entry(&self, profile: &Value) -> Option<&ProfileEntry> {
        let wanted = crate::artifact::canonical(profile).ok()?;
        self.profiles.iter().find(|entry| {
            crate::artifact::canonical(&entry.execution_profile()).ok() == Some(wanted.clone())
        })
    }
    /// The languages an entry speaks: its own list, else every operation language.
    pub fn entry_languages<'a>(&'a self, entry: &'a ProfileEntry) -> &'a [String] {
        entry.languages.as_deref().unwrap_or(&self.languages)
    }
    /// What the entry itself claims about `feature`; never inferred from another entry.
    pub fn honours(entry: &ProfileEntry, feature: &str) -> Honours {
        match &entry.features {
            Some(list) if list.iter().any(|f| f == feature) => Honours::Yes,
            Some(_) => Honours::No,
            None => Honours::NotInferable,
        }
    }
    /// Feature support for planning (docs/conductor-api.md): the operation
    /// advertises it and, when the pinned entry lists `features`, so does the entry.
    pub fn supports(&self, entry: Option<&ProfileEntry>, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
            && entry.is_none_or(|e| Self::honours(e, feature) != Honours::No)
    }
    pub fn accepts(&self, schema_id: &str, version: u64) -> bool {
        has(&self.input_schema_versions, schema_id, version)
    }
    pub fn emits(&self, schema_id: &str, version: u64) -> bool {
        has(&self.output_schema_versions, schema_id, version)
    }
}
fn has(list: &[SchemaVersions], schema_id: &str, version: u64) -> bool {
    list.iter()
        .any(|s| s.schema_id == schema_id && s.versions.contains(&version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_validation_table() {
        let op = json!({"operation_id":"voice.prepare","operation_versions":[1],"input_schema_versions":[],"output_schema_versions":[],"features":[],"languages":["fr"],"media_types":[],"profiles":[{"profile_id":"p","adapter_id":"a","adapter_version":"1","model_assets":[],"settings":{}}]});
        let doc = |edit: &dyn Fn(&mut Value)| {
            let mut v = json!({"wire_version":"1.2.0","adapter_id":"a","adapter_version":"1","diagnostic":false,"operations":[op.clone()]});
            edit(&mut v);
            v
        };
        let cases: Vec<(&str, Value, bool)> = vec![
            ("valid", doc(&|_| {}), true),
            (
                "bad wire",
                doc(&|v| v["wire_version"] = json!("2.0.0")),
                false,
            ),
            (
                "missing diagnostic",
                doc(&|v| {
                    v.as_object_mut().unwrap().remove("diagnostic");
                }),
                false,
            ),
            ("unknown field", doc(&|v| v["extra"] = json!(1)), false),
            (
                "unknown operation",
                doc(&|v| v["operations"][0]["operation_id"] = json!("x.y")),
                false,
            ),
            (
                "no profiles",
                doc(&|v| v["operations"][0]["profiles"] = json!([])),
                false,
            ),
            (
                "empty entry languages",
                doc(&|v| v["operations"][0]["profiles"][0]["languages"] = json!([])),
                false,
            ),
            (
                "duplicate entry features",
                doc(&|v| v["operations"][0]["profiles"][0]["features"] = json!(["f", "f"])),
                false,
            ),
            (
                "entry languages and features",
                doc(&|v| {
                    v["operations"][0]["profiles"][0]["languages"] = json!(["fr"]);
                    v["operations"][0]["profiles"][0]["features"] = json!([]);
                }),
                true,
            ),
            (
                "zero version",
                doc(&|v| v["operations"][0]["operation_versions"] = json!([0])),
                false,
            ),
        ];
        for (name, value, ok) in cases {
            assert_eq!(Capabilities::parse(&value).is_ok(), ok, "{name}");
        }
    }
}
