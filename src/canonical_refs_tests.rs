use super::*;
use crate::artifact::{canonical, refs_in};
use serde_json::json;

type Refs = Vec<std::result::Result<ArtifactRef, String>>;
fn errors_without_position(refs: Vec<serde_json::Result<ArtifactRef>>) -> Refs {
    refs.into_iter()
        .map(|r| r.map_err(|e| e.to_string().split(" at line").next().unwrap().to_owned()))
        .collect()
}
/// The decoding path's answer for these bytes: `None` when they are not JSON
/// or not canonical, else the references a walk of the decoded value meets.
fn decoded(bytes: &[u8]) -> Option<Refs> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    (canonical(&value).ok()? == bytes).then(|| errors_without_position(refs_in(&value)))
}
fn scanned(bytes: &[u8]) -> Option<Refs> {
    scan(bytes).map(|s| errors_without_position(s.refs))
}
/// Whatever the scan reads, it reads exactly as the decoding path does; what
/// it leaves (`None`) the decoding path decides.
fn agrees(bytes: &[u8]) {
    if let Some(refs) = scanned(bytes) {
        assert_eq!(
            Some(refs),
            decoded(bytes),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}
fn reference(n: u64) -> Value {
    json!({"schema_id":"whisperbook.segmentation","schema_version":1,"sha256":format!("{n:064x}"),"media_type":"application/json","byte_length":n})
}

#[test]
fn canonical_documents_give_the_decoded_walks_references_in_its_order() {
    let documents = [
        json!({"schema_id":"whisperbook.reading_book","schema_version":1}),
        json!({"schema_id":"whisperbook.attribution","schema_version":2,"reading_book":reference(1),"segmentation":reference(2),"decisions":[{"span":"s1","cast":reference(3)},[],{},[reference(4),[reference(5)]]]}),
        // The decoded walk visits "a" before "a b"; the bytes hold "a b" first.
        json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"a":reference(1),"a b":reference(2),"a\u{0}":reference(3),"a\"":reference(4),"é":reference(5),"\u{1F600}":reference(6),"\u{FFFD}":reference(7)}),
        json!({"schema_id":"whisperbook.mentions","schema_version":1,"nested":{"x":{"y":{"z":[reference(9),{"q":reference(8)}]}}}}),
        // A reference object is not looked into; a malformed one is an error item.
        json!({"schema_id":"whisperbook.mentions","schema_version":1,"bad":{"sha256":"x","schema_id":"y","inner":reference(1)},"good":reference(2)}),
        json!({"schema_id":"whisperbook.mentions","schema_version":1,"numbers":[0,-1,7,123456789012345678u64,1234567890123456789u64,18446744073709551615u64,-9223372036854775808i64,0.5,-0.25,1e21,1.5e-7,123.456,1e300],"text":"line\nbreak\ttab \u{1} \u{7F} \\ / \" é 😀","literals":[true,false,null]}),
        json!({"schema_id":"whisperbook.raw_book","schema_version":1,"sha256":format!("{:064x}",1),"media_type":"application/json","byte_length":3}),
        json!({"schema_id":7,"schema_version":"1"}),
        json!({}),
    ];
    for document in documents {
        let bytes = canonical(&document).unwrap();
        assert!(
            scan(&bytes).is_some(),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        agrees(&bytes);
    }
}

#[test]
fn bytes_that_are_not_canonical_or_not_json_are_left_to_the_decoding_path() {
    let whole =
        canonical(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"a":reference(1)}))
            .unwrap();
    let mut cases: Vec<Vec<u8>> = [
        &b" {}"[..],
        b"{} ",
        b"{ }",
        // Canonical, but not an artifact envelope: the decoding path decides.
        b"[]",
        b"\"text\"",
        b"{\"b\":1,\"a\":2}",
        b"{\"a\":1,\"a\":2}",
        b"{\"a\":01}",
        b"{\"a\":-0}",
        b"{\"a\":1.0}",
        b"{\"a\":1E5}",
        b"{\"a\":100000000000000000000000}",
        b"{\"a\":1e400}",
        b"{\"a\":\"\\u0041\"}",
        b"{\"a\":\"\\/\"}",
        b"{\"a\":\"\\u001F\"}",
        b"{\"a\":\"\\ud800\"}",
        b"{\"a\":\"\x01\"}",
        b"{\"a\":\"\xff\"}",
        b"{\"a\":tru}",
        b"{\"a\":[1,]}",
        b"{\"a\":[1 ]}",
        b"{\"a\"}",
        b"{\"a\":1",
        b"",
    ]
    .iter()
    .map(|case| case.to_vec())
    .collect();
    let mut deep = String::from("{\"a\":");
    deep.push_str(&"[".repeat(120));
    deep.push_str(&"]".repeat(120));
    deep.push('}');
    cases.push(deep.into_bytes());
    for cut in 0..whole.len() {
        cases.push(whole[..cut].to_vec());
    }
    for case in cases {
        assert!(scan(&case).is_none(), "{}", String::from_utf8_lossy(&case));
        agrees(&case);
    }
}

fn build(next: &mut dyn FnMut() -> u64, depth: u32) -> Value {
    let keys = [
        "a",
        "a b",
        "b",
        "sha256",
        "schema_id",
        "é",
        "\"q",
        "a\u{0}",
        "Z",
        "10",
        "1",
    ];
    match next() % if depth > 4 { 5 } else { 8 } {
        0 => json!(next() % 1000),
        1 => json!(-((next() % 1000) as i64)),
        2 => json!((next() % 10_000) as f64 / 64.0),
        3 => json!(["x", "y\n", "😀", "\\"][(next() % 4) as usize]),
        4 => [json!(true), json!(null), reference(next() % 50)][(next() % 3) as usize].clone(),
        5 => Value::Array((0..next() % 4).map(|_| build(next, depth + 1)).collect()),
        _ => Value::Object(
            (0..next() % 5)
                .map(|_| {
                    let key = keys[(next() % keys.len() as u64) as usize].to_owned();
                    (key, build(next, depth + 1))
                })
                .collect(),
        ),
    }
}

#[test]
fn scan_matches_decoding_on_generated_and_mutated_documents() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..3000 {
        let mut document = serde_json::Map::new();
        document.insert("schema_id".into(), json!("whisperbook.mentions"));
        document.insert("schema_version".into(), json!(1));
        document.insert("body".into(), build(&mut next, 0));
        document.insert("more".into(), build(&mut next, 0));
        let bytes = canonical(&Value::Object(document)).unwrap();
        assert!(
            scan(&bytes).is_some(),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        agrees(&bytes);
        let mut mutated = bytes.clone();
        let at = (next() % mutated.len() as u64) as usize;
        mutated[at] = b" \",:{}[]0-.eE\\a"[(next() % 15) as usize];
        agrees(&mutated);
    }
}

#[test]
fn envelope_is_the_decoding_paths_top_level_check() {
    let r = |id: &str, version: u32| ArtifactRef {
        schema_id: id.into(),
        schema_version: version,
        sha256: "0".repeat(64),
        media_type: "application/json".into(),
        byte_length: 0,
    };
    let bytes = canonical(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"x":{"schema_id":"whisperbook.other","schema_version":2}})).unwrap();
    let found = scan(&bytes).unwrap();
    assert!(found.names(&r("whisperbook.mentions", 1)));
    assert!(!found.names(&r("whisperbook.mentions", 2)));
    assert!(!found.names(&r("whisperbook.other", 2)));
    let missing = scan(&canonical(&json!({"schema_version":1})).unwrap()).unwrap();
    assert!(!missing.names(&r("whisperbook.mentions", 1)));
}
