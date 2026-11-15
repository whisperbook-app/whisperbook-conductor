//! Verified immutable metadata and derived bindings owned by one apply call.
use super::*;
use std::{collections::VecDeque, sync::Arc};

const DOC_BYTES: usize = 127 * 1024 * 1024;
const BINDING_BYTES: usize = 1024 * 1024;
struct Document {
    value: Arc<Value>,
    bytes: usize,
}
struct Binding {
    value: Value,
    bytes: usize,
}
pub(super) struct VoiceInputs {
    documents: BTreeMap<ArtifactRef, Document>,
    document_order: VecDeque<ArtifactRef>,
    document_bytes: usize,
    bindings: BTreeMap<(ArtifactRef, String), Binding>,
    binding_order: VecDeque<(ArtifactRef, String)>,
    binding_bytes: usize,
    document_limit: usize,
    binding_limit: usize,
}
impl VoiceInputs {
    pub(super) fn new() -> Self {
        Self {
            documents: BTreeMap::new(),
            document_order: VecDeque::new(),
            document_bytes: 0,
            bindings: BTreeMap::new(),
            binding_order: VecDeque::new(),
            binding_bytes: 0,
            document_limit: DOC_BYTES,
            binding_limit: BINDING_BYTES,
        }
    }
    fn json(&mut self, r: &ArtifactRef, schema: &str, store: &Store) -> Result<Arc<Value>> {
        crate::validation::reference(r, schema, "application/json")?;
        if let Some(doc) = self.documents.get(r) {
            return Ok(doc.value.clone());
        }
        let value = store.json_shared(r, std::slice::from_ref(r))?;
        if self.document_limit == 0 {
            return Ok(value);
        }
        let bytes = crate::artifact::owned_value_bytes(&value).saturating_add(ref_bytes(r));
        if bytes <= self.document_limit {
            while self.document_bytes.saturating_add(bytes) > self.document_limit {
                let Some(old) = self.document_order.pop_front() else {
                    break;
                };
                if let Some(doc) = self.documents.remove(&old) {
                    self.document_bytes -= doc.bytes;
                }
            }
            self.document_bytes += bytes;
            self.document_order.push_back(r.clone());
            self.documents.insert(
                r.clone(),
                Document {
                    value: value.clone(),
                    bytes,
                },
            );
        }
        Ok(value)
    }
    pub(super) fn assignment(&mut self, r: &ArtifactRef, store: &Store) -> Result<Arc<Value>> {
        self.json(r, "whisperbook.voice_assignment", store)
    }
    pub(super) fn binding(
        &mut self,
        script: &Value,
        voice_id: &str,
        store: &Store,
    ) -> Result<Value> {
        let assignment_ref: ArtifactRef = decode(&script["voice_assignment"])?;
        crate::validation::reference(
            &assignment_ref,
            "whisperbook.voice_assignment",
            "application/json",
        )?;
        let key = (assignment_ref.clone(), voice_id.to_owned());
        if let Some(binding) = self.bindings.get(&key) {
            return Ok(binding.value.clone());
        }
        let assignment = self.assignment(&assignment_ref, store)?;
        let library_ref: ArtifactRef = decode(&assignment["voice_library"])?;
        let library = self.json(&library_ref, "whisperbook.voice_library", store)?;
        let matches = arr(&library, "voices")?
            .iter()
            .filter(|v| v["voice_id"] == voice_id)
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(Error::domain(
                "unknown_voice",
                "voice ID must select one immutable library entry",
            ));
        }
        let voice = matches[0];
        for field in ["engine_id", "preset_id", "language"] {
            field_str(voice, field)?;
        }
        arr(voice, "model_assets")?;
        let value = json!({"engine_id":voice["engine_id"],"preset_id":voice["preset_id"],"language":voice["language"],"model_assets":voice["model_assets"]});
        if self.binding_limit == 0 {
            return Ok(value);
        }
        let bytes = crate::artifact::owned_value_bytes(&value)
            .saturating_add(ref_bytes(&assignment_ref))
            .saturating_add(2 * key.1.capacity());
        if bytes <= self.binding_limit {
            while self.binding_bytes.saturating_add(bytes) > self.binding_limit {
                let Some(old) = self.binding_order.pop_front() else {
                    break;
                };
                if let Some(binding) = self.bindings.remove(&old) {
                    self.binding_bytes -= binding.bytes;
                }
            }
            self.binding_bytes += bytes;
            self.binding_order.push_back(key.clone());
            self.bindings.insert(
                key,
                Binding {
                    value: value.clone(),
                    bytes,
                },
            );
        }
        Ok(value)
    }
}
#[cfg(test)]
#[path = "voice_inputs_tests.rs"]
mod tests;
fn ref_bytes(r: &ArtifactRef) -> usize {
    2 * (std::mem::size_of::<ArtifactRef>()
        + r.schema_id.capacity()
        + r.sha256.capacity()
        + r.media_type.capacity())
        + 1024
}
