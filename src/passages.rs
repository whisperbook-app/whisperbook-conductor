//! Pure passage merging and oversized-span splitting for Contracts v2.0 (ADR 0025, ADR 0026).
//!
//! Rules:
//! 1. Any span exceeding `MAX_SPAN_BYTES` (4,096 UTF-8 bytes) is deterministically split at the
//!    best sentence, clause, whitespace, or UTF-8 character boundary so TTS never stalls.
//! 2. Utterance 0 of every chapter is kept unmerged for fast <5s time-to-first-audio (TTFA).
//! 3. Subsequent adjacent spans in the same block with the same speaker and language merge up to
//!    `MAX_PASSAGE_BYTES` (400 UTF-8 bytes) when only ASCII whitespace/separators lie between them.

use crate::planner::TextRange;

/// Maximum UTF-8 byte length of a merged passage.
pub const MAX_PASSAGE_BYTES: usize = 400;

/// Maximum UTF-8 byte length of any single emitted span before auto-splitting (ADR 0026).
pub const MAX_SPAN_BYTES: usize = 4096;

/// Split a single span deterministically if it exceeds `MAX_SPAN_BYTES`.
/// Every returned range is non-empty, lies on UTF-8 char boundaries, and is `<= MAX_SPAN_BYTES`.
pub fn split_oversized_range(block_text: &str, range: &TextRange) -> Vec<TextRange> {
    let total = range.end.saturating_sub(range.start);
    if total <= MAX_SPAN_BYTES {
        return vec![range.clone()];
    }

    let mut parts = Vec::new();
    let mut cursor = range.start;
    while cursor < range.end {
        let remaining = range.end - cursor;
        if remaining <= MAX_SPAN_BYTES {
            parts.push(TextRange {
                start: cursor,
                end: range.end,
            });
            break;
        }
        let mut cap = cursor + MAX_SPAN_BYTES;
        while cap > cursor && !block_text.is_char_boundary(cap) {
            cap -= 1;
        }
        let min_search = cursor + (MAX_SPAN_BYTES / 2);
        let split_at = find_split_point(block_text, cursor, min_search, cap);
        let next = if split_at > cursor && split_at <= cap {
            split_at
        } else {
            cap
        };
        parts.push(TextRange {
            start: cursor,
            end: next,
        });
        cursor = next;
        // Trim leading ASCII whitespace only if doing so keeps a non-empty remainder;
        // Wait: preserve exact byte continuity if desired, or keep leading whitespace on the chunk
        // so concatenated ranges cover the original span cleanly. Keeping exact continuity ensures
        // zero dropped bytes for provenance/source maps!
    }
    parts
}

fn find_split_point(text: &str, start: usize, min_pos: usize, cap: usize) -> usize {
    let window = &text[start..cap];
    let min_rel = min_pos.saturating_sub(start);

    // 1. Sentence boundary followed by whitespace (including curly/straight closing quotes,
    //    French guillemets, and ellipsis)
    if let Some(pos) = rfind_boundary(
        window,
        min_rel,
        &[
            ". ", "! ", "? ", ".\n", "!\n", "?\n", "… ", "» ", ".” ", "!” ", "?” ", ".”\n", "!”\n",
            "?”\n", ".\" ", "!\" ", "?\" ", ".\"", "!\"", "?\"",
        ],
    ) {
        return start + pos;
    }

    // 2. Clause boundary
    if let Some(pos) = rfind_boundary(window, min_rel, &["; ", ": ", ", ", " — ", " – ", " - "])
    {
        return start + pos;
    }

    // 3. Any whitespace boundary in the upper half (or anywhere after start)
    for (idx, ch) in window.char_indices().rev() {
        if ch.is_whitespace() {
            let end = idx + ch.len_utf8();
            if end >= min_rel && end < window.len() {
                return start + end;
            }
        }
    }
    for (idx, ch) in window.char_indices().rev() {
        if ch.is_whitespace() {
            let end = idx + ch.len_utf8();
            if end > 0 && end < window.len() {
                return start + end;
            }
        }
    }

    // 4. Exact UTF-8 char boundary cap
    cap
}

fn rfind_boundary(window: &str, min_rel: usize, patterns: &[&str]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for pat in patterns {
        if let Some(idx) = window.rfind(pat) {
            let end = idx + pat.len();
            if end >= min_rel && end < window.len() {
                best = Some(best.map_or(end, |prev| prev.max(end)));
            }
        }
    }
    best
}

/// One span candidate entering passage merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanPiece {
    pub block_id: String,
    pub block_role: String,
    pub range: TextRange,
    pub speaker_kind: String,
    pub candidate_id: Option<String>,
    pub voice_id: String,
    pub language: String,
}

/// One merged (or unmerged) utterance ready for script emission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPassage {
    pub block_id: String,
    pub block_role: String,
    pub range: TextRange,
    pub text: String,
    pub speaker_kind: String,
    pub candidate_id: Option<String>,
    pub voice_id: String,
    pub language: String,
}

/// Merge ordered chapter span pieces according to Contracts v2.0 rules:
/// - Utterance 0 is NEVER merged (fast TTFA).
/// - Subsequent adjacent spans in the same block with matching speaker/voice/language
///   and only whitespace between them merge up to `MAX_PASSAGE_BYTES`.
pub fn merge_pieces<'a>(
    pieces: Vec<SpanPiece>,
    block_text: impl Fn(&str) -> Option<&'a str>,
) -> Vec<MergedPassage> {
    let mut out: Vec<MergedPassage> = Vec::new();
    for piece in pieces {
        let Some(full_text) = block_text(&piece.block_id) else {
            continue;
        };
        let Some(slice) = full_text.get(piece.range.start..piece.range.end) else {
            continue;
        };
        if slice.trim().is_empty() {
            continue;
        }

        // Utterance 0 is kept unmerged for <5s TTFA (only merge into utterances at index >= 1).
        let can_merge = out.len() >= 2
            && out.last().is_some_and(|prev| {
                prev.block_id == piece.block_id
                    && prev.speaker_kind == piece.speaker_kind
                    && prev.candidate_id == piece.candidate_id
                    && prev.voice_id == piece.voice_id
                    && prev.language == piece.language
                    && prev.range.end <= piece.range.start
                    && full_text
                        .get(prev.range.end..piece.range.start)
                        .is_some_and(|gap| gap.chars().all(char::is_whitespace))
                    && piece.range.end.saturating_sub(prev.range.start) <= MAX_PASSAGE_BYTES
            });

        if can_merge {
            let prev = out.last_mut().expect("checked non-empty");
            prev.range.end = piece.range.end;
            prev.text = full_text[prev.range.start..prev.range.end].to_owned();
        } else {
            out.push(MergedPassage {
                block_id: piece.block_id,
                block_role: piece.block_role,
                range: piece.range,
                text: slice.to_owned(),
                speaker_kind: piece.speaker_kind,
                candidate_id: piece.candidate_id,
                voice_id: piece.voice_id,
                language: piece.language,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utterance_zero_is_never_merged_for_fast_ttfa() {
        let text = "First sentence. Second sentence. Third sentence.";
        let pieces = vec![
            SpanPiece {
                block_id: "b1".into(),
                block_role: "narration".into(),
                range: TextRange { start: 0, end: 15 },
                speaker_kind: "narrator".into(),
                candidate_id: None,
                voice_id: "v0".into(),
                language: "en".into(),
            },
            SpanPiece {
                block_id: "b1".into(),
                block_role: "narration".into(),
                range: TextRange { start: 16, end: 32 },
                speaker_kind: "narrator".into(),
                candidate_id: None,
                voice_id: "v0".into(),
                language: "en".into(),
            },
            SpanPiece {
                block_id: "b1".into(),
                block_role: "narration".into(),
                range: TextRange { start: 33, end: 48 },
                speaker_kind: "narrator".into(),
                candidate_id: None,
                voice_id: "v0".into(),
                language: "en".into(),
            },
        ];
        let merged = merge_pieces(pieces, |_| Some(text));
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].text, "First sentence.");
        assert_eq!(merged[1].text, "Second sentence. Third sentence.");
    }

    #[test]
    fn oversized_span_splits_deterministically_on_sentence_boundary() {
        let mut long = String::new();
        for i in 0..200 {
            long.push_str(&format!(
                "Sentence number {i:03} has plenty of words to push past four kilobytes cleanly. "
            ));
        }
        assert!(long.len() > MAX_SPAN_BYTES * 2);
        let ranges = split_oversized_range(
            &long,
            &TextRange {
                start: 0,
                end: long.len(),
            },
        );
        assert!(ranges.len() >= 3);
        let mut rebuilt = String::new();
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        for r in &ranges {
            assert!(r.end > r.start);
            assert!(r.end - r.start <= MAX_SPAN_BYTES);
            rebuilt.push_str(&long[r.start..r.end]);
        }
        assert_eq!(rebuilt, long);
        assert!(long[ranges[0].start..ranges[0].end].ends_with(". "));
    }

    #[test]
    fn oversized_dialogue_splits_after_curly_closing_quote_not_mid_quote() {
        let mut long = String::new();
        for i in 0..90 {
            long.push_str(&format!(
                "“Watch the horizon closely, traveller number {i:02}, for shadows move fast.” "
            ));
        }
        assert!(long.len() > MAX_SPAN_BYTES);
        let ranges = split_oversized_range(
            &long,
            &TextRange {
                start: 0,
                end: long.len(),
            },
        );
        assert!(ranges.len() >= 2);
        assert!(
            long[ranges[0].start..ranges[0].end].ends_with(".” "),
            "expected split right after curly closing quote, got tail {:?}",
            &long[ranges[0].end.saturating_sub(16)..ranges[0].end]
        );
    }
}
