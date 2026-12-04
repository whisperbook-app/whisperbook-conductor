//! Pure dereferenced grant sets for Contracts v2.0 operations.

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
        "cast.segment" | "cast.mentions" | "conductor.plan" | "conductor.plan_window" => {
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
            let script = required(payload, "script")?;
            out = direct;
            let takes: Vec<ArtifactRef> = serde_json::from_value(payload["takes"].clone())?;
            for take in takes {
                let doc = load(&take)?;
                push(
                    &mut out,
                    [required(&doc, "audio")?, required(&doc, "render_request")?],
                );
            }
            push(&mut out, prepare_set(&script, load)?);
        }
        _ => out = closure(&direct)?,
    }
    Ok(out)
}
