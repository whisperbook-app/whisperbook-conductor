//! Pure dereferenced grant sets for Contracts v2.1 operations.

use crate::{artifact::ArtifactRef, Error, Result};
use serde_json::Value;

type Load<'a> = &'a dyn Fn(&ArtifactRef) -> Result<Value>;
type Closure<'a> = &'a dyn Fn(&[ArtifactRef]) -> Result<Vec<ArtifactRef>>;

/// Every `ArtifactRef` written in `value`, in walk order, each once.
pub fn payload_refs(value: &Value) -> Result<Vec<ArtifactRef>> {
    let mut out = vec![];
    collect(value, &mut out)?;
    Ok(out)
}

fn collect(value: &Value, out: &mut Vec<ArtifactRef>) -> Result<()> {
    match value {
        Value::Object(map) if map.contains_key("sha256") && map.contains_key("schema_id") => {
            let r: ArtifactRef = serde_json::from_value(value.clone())?;
            if !out.contains(&r) {
                out.push(r);
            }
        }
        Value::Object(map) => map.values().try_for_each(|v| collect(v, out))?,
        Value::Array(list) => list.iter().try_for_each(|v| collect(v, out))?,
        _ => {}
    }
    Ok(())
}

fn field(doc: &Value, name: &str) -> Result<Option<ArtifactRef>> {
    match doc.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(serde_json::from_value(v.clone()).map_err(|_| {
            Error::domain("invalid_artifact", format!("{name} must be a reference"))
        })?)),
    }
}

fn required(doc: &Value, name: &str) -> Result<ArtifactRef> {
    field(doc, name)?.ok_or_else(|| Error::domain("invalid_artifact", format!("missing {name}")))
}

fn push(out: &mut Vec<ArtifactRef>, items: impl IntoIterator<Item = ArtifactRef>) {
    for r in items {
        if !out.contains(&r) {
            out.push(r);
        }
    }
}

fn prepare_set(script: &ArtifactRef, load: Load<'_>) -> Result<Vec<ArtifactRef>> {
    let doc = load(script)?;
    let assignment = required(&doc, "voice_assignment")?;
    let mut out = vec![script.clone(), required(&doc, "reading_book")?];
    push(&mut out, [assignment.clone()]);
    push(&mut out, field(&doc, "pronunciations")?);
    push(&mut out, [required(&load(&assignment)?, "voice_library")?]);
    Ok(out)
}

/// The exact dereferenced grant set of one v2 operation request.
pub fn dereferenced_set(
    operation_id: &str,
    payload: &Value,
    load: Load<'_>,
    closure: Closure<'_>,
) -> Result<Vec<ArtifactRef>> {
    let direct = payload_refs(payload)?;
    let mut out = vec![];
    match operation_id {
        "cast.segment"
        | "cast.mentions"
        | "conductor.plan"
        | "conductor.plan_window"
        | "voice.suggest"
        | "voice.preview" => {
            out = direct;
        }
        "cast.attribute" => {
            let candidates = required(payload, "cast_candidates")?;
            let sets: Vec<ArtifactRef> =
                serde_json::from_value(load(&candidates)?["mention_sets"].clone())?;
            out = direct;
            push(&mut out, sets);
        }
        "voice.prepare" | "voice.render" => {
            out = prepare_set(&required(payload, "script")?, load)?;
            push(&mut out, field(payload, "pronunciations")?);
        }
        "voice.synthesize" => {
            let render = required(payload, "render_request")?;
            let render_doc = load(&render)?;
            let script = required(&render_doc, "script")?;
            out.push(render);
            push(&mut out, field(&render_doc, "pronunciations")?);
            push(&mut out, prepare_set(&script, load)?);
        }
        "voice.timing" => {
            let take = required(payload, "take")?;
            let audio = required(&load(&take)?, "audio")?;
            push(
                &mut out,
                [take, required(payload, "render_request")?, audio],
            );
        }
        "voice.export" => {
            out = direct;
            if let Some(scripts_val) = payload.get("scripts") {
                let scripts: Vec<ArtifactRef> = serde_json::from_value(scripts_val.clone())?;
                for script in scripts {
                    push(&mut out, prepare_set(&script, load)?);
                }
            } else {
                let script = required(payload, "script")?;
                push(&mut out, prepare_set(&script, load)?);
            }
            let takes: Vec<ArtifactRef> = serde_json::from_value(payload["takes"].clone())?;
            for take in takes {
                let doc = load(&take)?;
                let rr = required(&doc, "render_request")?;
                push(&mut out, [required(&doc, "audio")?, rr.clone()]);
                if let Some(pron) = field(&load(&rr)?, "pronunciations")? {
                    push(&mut out, [pron]);
                }
            }
        }
        _ => out = closure(&direct)?,
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn mk_ref(schema_id: &str, tag: &str) -> ArtifactRef {
        ArtifactRef {
            schema_id: schema_id.into(),
            schema_version: 2,
            sha256: format!("{tag:0<64}"),
            byte_length: 128,
            media_type: "application/json".into(),
        }
    }

    #[test]
    fn voice_suggest_uses_direct_dereferenced_grants_never_closure() {
        let cast = mk_ref("whisperbook.cast_candidates", "a1");
        let lib = mk_ref("whisperbook.voice_library", "b2");
        let payload = json!({
            "cast_candidates": cast,
            "voice_library": lib,
        });
        let got = dereferenced_set(
            "voice.suggest",
            &payload,
            &|_| panic!("voice.suggest should not dereference mention_sets"),
            &|_| panic!("voice.suggest must not fall back to closure"),
        )
        .unwrap();
        assert_eq!(got, vec![cast, lib]);
    }

    #[test]
    fn voice_export_handles_v2_plural_scripts_array_and_take_dependencies() {
        let s1 = mk_ref("whisperbook.script", "11");
        let s2 = mk_ref("whisperbook.script", "12");
        let rb = mk_ref("whisperbook.reading_book", "21");
        let va = mk_ref("whisperbook.voice_assignment", "31");
        let lib = mk_ref("whisperbook.voice_library", "41");
        let pron = mk_ref("whisperbook.pronunciation_intents", "51");
        let rr = mk_ref("whisperbook.render_request", "61");
        let take = mk_ref("whisperbook.take", "71");
        let audio = ArtifactRef {
            schema_id: "whisperbook.audio_bytes".into(),
            schema_version: 2,
            sha256: format!("{:0<64}", "81"),
            byte_length: 4096,
            media_type: "audio/ogg".into(),
        };

        let mut docs: HashMap<String, Value> = HashMap::new();
        docs.insert(
            s1.sha256.clone(),
            json!({"reading_book": rb, "voice_assignment": va}),
        );
        docs.insert(
            s2.sha256.clone(),
            json!({"reading_book": rb, "voice_assignment": va}),
        );
        docs.insert(va.sha256.clone(), json!({"voice_library": lib}));
        docs.insert(
            take.sha256.clone(),
            json!({"audio": audio, "render_request": rr}),
        );
        docs.insert(rr.sha256.clone(), json!({"pronunciations": pron}));

        let payload = json!({
            "scripts": [s1, s2],
            "takes": [take],
            "format": "m4b"
        });
        let got = dereferenced_set(
            "voice.export",
            &payload,
            &|r| Ok(docs[&r.sha256].clone()),
            &|_| panic!("voice.export must not fall back to closure"),
        )
        .unwrap();
        for expected in [&s1, &s2, &rb, &va, &lib, &take, &rr, &audio, &pron] {
            assert!(got.contains(expected), "missing {}", expected.schema_id);
        }
    }
}
