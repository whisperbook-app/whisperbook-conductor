//! Pure grant sets (docs/payloads.md#dereferenced-references): the references
//! an operation dereferences, which is what a request must grant when the
//! processor advertises `grants.dereferenced.v1`. Reading is injected, so the
//! decision stays free of any store.
use crate::{artifact::ArtifactRef, Error, Result};
use serde_json::Value;

type Load<'a> = &'a dyn Fn(&ArtifactRef) -> Result<Value>;
type Closure<'a> = &'a dyn Fn(&[ArtifactRef]) -> Result<Vec<ArtifactRef>>;

/// Every reference written in a payload (or any JSON value), in document order,
/// each once. Nested artifacts are not opened.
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
/// `script`, `script.reading_book`, `script.voice_assignment`,
/// `script.pronunciations` when present, `voice_assignment.voice_library`.
fn prepare_set(script: &ArtifactRef, load: Load<'_>) -> Result<Vec<ArtifactRef>> {
    let doc = load(script)?;
    let assignment = required(&doc, "voice_assignment")?;
    let mut out = vec![script.clone(), required(&doc, "reading_book")?];
    push(&mut out, [assignment.clone()]);
    push(&mut out, field(&doc, "pronunciations")?);
    push(&mut out, [required(&load(&assignment)?, "voice_library")?]);
    Ok(out)
}

/// The dereferenced set of one request: payload references plus what the
/// operation reads through them, or the transitive closure where the table says so.
pub fn dereferenced_set(
    operation_id: &str,
    payload: &Value,
    load: Load<'_>,
    closure: Closure<'_>,
) -> Result<Vec<ArtifactRef>> {
    let direct = payload_refs(payload)?;
    let slice_mode = payload.get("chapter_slice").is_some();
    let mut out = vec![];
    match operation_id {
        "cast.segment" | "cast.mentions" if slice_mode => out = direct,
        "cast.attribute" if slice_mode => {
            let candidates = required(payload, "cast_candidates")?;
            let sets: Vec<ArtifactRef> =
                serde_json::from_value(load(&candidates)?["mention_sets"].clone())?;
            out = direct;
            push(&mut out, sets);
        }
        "conductor.plan" => out = direct,
        "voice.prepare" => out = prepare_set(&required(payload, "script")?, load)?,
        "voice.synthesize" => {
            let render = required(payload, "render_request")?;
            let script = required(&load(&render)?, "script")?;
            out.push(render);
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
