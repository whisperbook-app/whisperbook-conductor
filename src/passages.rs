//! Passages: one speaker's consecutive spans in one block, said as one utterance.
//!
//! Supertonic says each take with falling energy, so a sentence said on its own sounds cut
//! off (owner, 2026-11-28). Both planners group their sorted rows with [`passages`], so
//! `conductor.plan` and `conductor.plan_window` agree on every passage.
use crate::{artifact::key, planner::TextRange, Result};
use serde_json::json;
use std::ops::Range;

/// The required feature under which `conductor.plan` and `conductor.plan_window` plan passages.
/// Without it each span (or language part of one) is its own utterance, as the script-windows
/// contract's vectors pin.
pub const PASSAGES_FEATURE: &str = "conductor.passages.v1";

/// A passage never grows past this many bytes of text; a longer span stays alone.
pub const MAX_PASSAGE_BYTES: usize = 400;

/// What decides whether two neighbouring rows are said in one take.
#[derive(Debug, Clone)]
pub struct Row<'a> {
    /// The block's index in the chapter.
    pub position: usize,
    pub range: &'a TextRange,
    /// The decision's `speaker_kind`.
    pub kind: &'a str,
    pub candidate: Option<&'a str>,
    pub voice: &'a str,
    /// Script version 2 only: the row's one text language.
    pub language: Option<&'a str>,
}

impl Row<'_> {
    fn same_speaker(&self, next: &Row<'_>) -> bool {
        self.position == next.position
            && self.kind == next.kind
            && self.candidate == next.candidate
            && self.voice == next.voice
            && self.language == next.language
    }
}

/// Groups `rows`, sorted by (position, range.start), into consecutive index ranges that cover
/// every row once. A row joins the previous one's passage when it has the same block and
/// speaker, starts where that row ends, and keeps the passage within [`MAX_PASSAGE_BYTES`].
pub fn passages(rows: &[Row<'_>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (j, row) in rows.iter().enumerate() {
        if let Some(group) = out.last_mut() {
            let previous = &rows[j - 1];
            let start = rows[group.start].range.start;
            if previous.same_speaker(row)
                && previous.range.end == row.range.start
                && row.range.end - start <= MAX_PASSAGE_BYTES
            {
                group.end = j + 1;
                continue;
            }
        }
        out.push(j..j + 1);
    }
    out
}

/// [`passages`] when `merge`, else one group per row.
pub fn grouped(rows: &[Row<'_>], merge: bool) -> Vec<Range<usize>> {
    if merge {
        passages(rows)
    } else {
        (0..rows.len()).map(|j| j..j + 1).collect()
    }
}

/// The utterance id of a passage: "u-" and 24 characters of its key. A passage of one span
/// keeps the id that span had before passages; several spans are keyed by their ids in order.
pub fn passage_id(chapter: &str, block: &str, spans: &[&str], range: &TextRange) -> Result<String> {
    let id = match spans {
        [span] => key(&json!({"chapter":chapter,"span":span,"block":block,"range":range}))?,
        _ => key(&json!({"chapter":chapter,"spans":spans,"block":block,"range":range}))?,
    };
    Ok(format!("u-{}", &id[..24]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: usize, end: usize) -> TextRange {
        TextRange { start, end }
    }

    fn row<'a>(
        position: usize,
        range: &'a TextRange,
        kind: &'a str,
        candidate: Option<&'a str>,
        voice: &'a str,
        language: Option<&'a str>,
    ) -> Row<'a> {
        Row {
            position,
            range,
            kind,
            candidate,
            voice,
            language,
        }
    }

    fn narrator<'a>(range: &'a TextRange) -> Row<'a> {
        row(0, range, "narrator", None, "n", None)
    }

    #[test]
    fn one_speakers_consecutive_spans_in_a_block_make_one_passage() {
        let r = [range(0, 10), range(10, 20), range(20, 30)];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(passages(&rows), vec![0..3]);
    }

    #[test]
    fn a_change_of_block_kind_candidate_voice_or_language_ends_the_passage() {
        let (a, b) = (range(0, 10), range(10, 20));
        let first = row(0, &a, "candidate", Some("alice"), "v", Some("en"));
        for second in [
            row(1, &b, "candidate", Some("alice"), "v", Some("en")),
            row(0, &b, "unknown", Some("alice"), "v", Some("en")),
            row(0, &b, "candidate", Some("bob"), "v", Some("en")),
            row(0, &b, "candidate", Some("alice"), "w", Some("en")),
            row(0, &b, "candidate", Some("alice"), "v", Some("fr")),
        ] {
            assert_eq!(passages(&[first.clone(), second]), vec![0..1, 1..2]);
        }
        let same = row(0, &b, "candidate", Some("alice"), "v", Some("en"));
        assert_eq!(passages(&[first, same]), vec![0..2]);
    }

    #[test]
    fn the_passage_stops_before_400_bytes() {
        let r = [range(0, 150), range(150, 300), range(300, 450)];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(passages(&rows), vec![0..2, 2..3]);
        let r = [range(0, 200), range(200, 400)];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(passages(&rows), vec![0..2]);
    }

    #[test]
    fn a_span_longer_than_the_cap_stays_alone() {
        let r = [range(0, 10), range(10, 635), range(635, 645)];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(passages(&rows), vec![0..1, 1..2, 2..3]);
    }

    #[test]
    fn rows_with_text_between_them_never_merge() {
        let r = [range(0, 10), range(12, 20)];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(passages(&rows), vec![0..1, 1..2]);
    }

    #[test]
    fn the_cap_counts_bytes_not_characters() {
        let text = "é".repeat(210);
        let half = text.len() / 2;
        assert_eq!((half, text[..half].chars().count()), (210, 105));
        let r = [range(0, half), range(half, text.len())];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(passages(&rows), vec![0..1, 1..2]);
    }

    #[test]
    fn without_merging_every_row_is_its_own_passage() {
        let r = [range(0, 10), range(10, 20), range(20, 30)];
        let rows: Vec<_> = r.iter().map(narrator).collect();
        assert_eq!(grouped(&rows, false), vec![0..1, 1..2, 2..3]);
        assert_eq!(grouped(&rows, true), passages(&rows));
        assert_eq!(PASSAGES_FEATURE, "conductor.passages.v1");
    }

    #[test]
    fn one_span_keeps_todays_id_and_several_get_their_own() {
        let r = range(0, 22);
        let today = key(&json!({"chapter":"ch","span":"s1","block":"b","range":r})).unwrap();
        let one = passage_id("ch", "b", &["s1"], &r).unwrap();
        assert_eq!(one, format!("u-{}", &today[..24]));
        let two = passage_id("ch", "b", &["s1", "s2"], &r).unwrap();
        let swapped = passage_id("ch", "b", &["s2", "s1"], &r).unwrap();
        assert_ne!(two, one);
        assert_ne!(two, swapped);
        assert_eq!(two.len(), 26);
    }
}
