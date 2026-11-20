//! The references a canonical JSON artifact names, read from its bytes without
//! decoding the artifact into a `serde_json::Value`.
//!
//! `scan` accepts only bytes that `canonical(serde_json::from_slice(bytes))`
//! reproduces exactly: no whitespace, members ordered by their serialized key
//! bytes as `serde_jcs` orders them, and every string and number already in the
//! form `serde_jcs` writes. A string with an escape and a number outside the
//! small-integer form are decided by `serde_json` and `serde_jcs` themselves,
//! one token at a time. Anything else returns `None`, and the caller decodes the
//! artifact as before, so its result and its errors are the decoding path's.
use super::ArtifactRef;
use serde_json::Value;
use std::borrow::Cow;

/// Deeper nesting is left to the decoding path; `serde_json` stops at 128.
const MAX_DEPTH: usize = 100;

pub(super) struct Scan {
    /// The top-level `schema_id` and `schema_version` members, decoded.
    schema_id: Value,
    schema_version: Value,
    /// Every object that has both a `sha256` and a `schema_id` member, read as
    /// an `ArtifactRef`, in the order a walk of the decoded value meets them.
    /// Such an object is not looked into, as the decoded walk does not.
    pub(super) refs: Vec<serde_json::Result<ArtifactRef>>,
}
impl Scan {
    /// The decoding path's envelope check: `value["schema_id"]` and
    /// `value["schema_version"]` against the reference.
    pub(super) fn names(&self, artifact: &ArtifactRef) -> bool {
        self.schema_id == artifact.schema_id && self.schema_version == artifact.schema_version
    }
}

pub(super) fn scan(bytes: &[u8]) -> Option<Scan> {
    let mut parser = Parser {
        bytes,
        pos: 0,
        refs: vec![],
        schema_id: None,
        schema_version: None,
    };
    if bytes.first() != Some(&b'{') {
        return None;
    }
    parser.object(1)?;
    if parser.pos != bytes.len() {
        return None;
    }
    let decode = |range: Option<(usize, usize)>| match range {
        Some((start, end)) => serde_json::from_slice::<Value>(&bytes[start..end]).ok(),
        None => Some(Value::Null),
    };
    Some(Scan {
        schema_id: decode(parser.schema_id)?,
        schema_version: decode(parser.schema_version)?,
        refs: parser.refs,
    })
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    refs: Vec<serde_json::Result<ArtifactRef>>,
    schema_id: Option<(usize, usize)>,
    schema_version: Option<(usize, usize)>,
}
impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn eat(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.pos += 1)
    }
    fn value(&mut self, depth: usize) -> Option<()> {
        match self.peek()? {
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(|_| ()),
            b't' => self.literal(b"true"),
            b'f' => self.literal(b"false"),
            b'n' => self.literal(b"null"),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }
    fn literal(&mut self, text: &[u8]) -> Option<()> {
        self.bytes[self.pos..]
            .starts_with(text)
            .then(|| self.pos += text.len())
    }
    /// A string token, quotes included, that `serde_jcs` writes exactly so.
    /// Returns its range and whether it holds an escape.
    fn string(&mut self) -> Option<(usize, usize, bool)> {
        let start = self.pos;
        self.eat(b'"')?;
        let mut escaped = false;
        loop {
            match *self.bytes.get(self.pos)? {
                b'"' => break,
                b'\\' => {
                    escaped = true;
                    self.pos += 2;
                }
                byte if byte < 0x20 => return None,
                _ => self.pos += 1,
            }
        }
        self.pos += 1;
        let token = &self.bytes[start..self.pos];
        if escaped {
            let text: String = serde_json::from_slice(token).ok()?;
            if serde_jcs::to_vec(&text).ok()? != token {
                return None;
            }
        } else {
            // Without an escape or a control byte the token is canonical
            // exactly when it is UTF-8, as serde_json requires.
            std::str::from_utf8(&token[1..token.len() - 1]).ok()?;
        }
        Some((start, self.pos, escaped))
    }
    fn number(&mut self) -> Option<()> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.pos += 1;
        }
        let token = &self.bytes[start..self.pos];
        let digits = token.strip_prefix(b"-").unwrap_or(token);
        // Zero, or an integer of at most 18 digits without a leading zero:
        // serde_json reads it as an i64 or u64 and writes it back unchanged.
        let small_integer = token == b"0"
            || (!digits.is_empty()
                && digits.len() <= 18
                && digits[0] != b'0'
                && digits.iter().all(u8::is_ascii_digit));
        if small_integer {
            return Some(());
        }
        let value: Value = serde_json::from_slice(token).ok()?;
        (value.is_number() && serde_jcs::to_vec(&value).ok()? == token).then_some(())
    }
    fn array(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.eat(b'[')?;
        if self.eat(b']').is_some() {
            return Some(());
        }
        loop {
            self.value(depth)?;
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
    fn object(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let start = self.pos;
        let first_ref = self.refs.len();
        self.eat(b'{')?;
        // Members whose value named references: key token, escaped, first index.
        let mut members: Vec<(usize, usize, bool, usize)> = vec![];
        let (mut sha256, mut schema_id) = (false, false);
        let mut previous: Option<(usize, usize)> = None;
        if self.eat(b'}').is_none() {
            loop {
                let (key_start, key_end, escaped) = self.string()?;
                let key = &self.bytes[key_start..key_end];
                // serde_jcs orders members by their serialized key bytes; a
                // repeated key is decoded once and so is never canonical.
                if previous.is_some_and(|(s, e)| self.bytes[s..e] >= *key) {
                    return None;
                }
                previous = Some((key_start, key_end));
                sha256 |= key == b"\"sha256\"";
                schema_id |= key == b"\"schema_id\"";
                self.eat(b':')?;
                let value_start = self.pos;
                let before = self.refs.len();
                self.value(depth)?;
                if depth == 1 {
                    let range = Some((value_start, self.pos));
                    if key == b"\"schema_id\"" {
                        self.schema_id = range;
                    } else if key == b"\"schema_version\"" {
                        self.schema_version = range;
                    }
                }
                if self.refs.len() > before {
                    members.push((key_start, key_end, escaped, before));
                }
                match self.peek()? {
                    b',' => self.pos += 1,
                    b'}' => {
                        self.pos += 1;
                        break;
                    }
                    _ => return None,
                }
            }
        }
        if sha256 && schema_id {
            // Read as the decoded walk reads it, through a `Value` of this
            // small object, so that even its errors are the same.
            self.refs.truncate(first_ref);
            let object: Value = serde_json::from_slice(&self.bytes[start..self.pos]).ok()?;
            self.refs.push(serde_json::from_value(object));
        } else {
            self.walk_order(first_ref, &members);
        }
        Some(())
    }
    /// The decoded walk visits an object's members in the order of their
    /// decoded keys (`serde_json::Map` is a `BTreeMap<String, Value>`), which
    /// can differ from the serialized-key order of the bytes, e.g. for `"a"`
    /// and `"a b"`. Reorder this object's references to match it.
    fn walk_order(&mut self, first_ref: usize, members: &[(usize, usize, bool, usize)]) {
        if members.len() < 2 {
            return;
        }
        let decoded: Vec<Cow<[u8]>> = members
            .iter()
            .map(|&(start, end, escaped, _)| {
                let token = &self.bytes[start..end];
                if escaped {
                    let text: String =
                        serde_json::from_slice(token).expect("a scanned key decodes");
                    Cow::Owned(text.into_bytes())
                } else {
                    Cow::Borrowed(&token[1..token.len() - 1])
                }
            })
            .collect();
        if decoded.windows(2).all(|pair| pair[0] < pair[1]) {
            return;
        }
        let mut order: Vec<usize> = (0..members.len()).collect();
        order.sort_by(|&a, &b| decoded[a].cmp(&decoded[b]));
        let ends: Vec<usize> = members
            .iter()
            .skip(1)
            .map(|m| m.3)
            .chain([self.refs.len()])
            .collect();
        let mut tail: Vec<_> = self.refs.drain(first_ref..).map(Some).collect();
        for index in order {
            for item in &mut tail[members[index].3 - first_ref..ends[index] - first_ref] {
                self.refs
                    .push(item.take().expect("each reference moves once"));
            }
        }
    }
}

#[cfg(test)]
#[path = "canonical_refs_tests.rs"]
mod tests;
