//! Which lines want voice work, and in what order: a decision on plain
//! per-line facts, with no input or output of its own. `desired_work` derives
//! the facts from the book state and builds the work items in this order.

/// What the order decision knows about one utterance, in reading order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineFacts {
    /// Effectively included: its chapter is selected and no correction skips it.
    pub included: bool,
    /// Its placement agrees with the accepted reading.
    pub placement_current: bool,
    /// An adopted take matches its wanted key: nothing to do.
    pub prepared: bool,
    /// Inside the work scope the host requested (an empty scope is everything).
    pub in_scope: bool,
    /// Heard completely.
    pub heard: bool,
    /// The current line while a pinned take is sounding: it finishes as it is.
    pub sounding: bool,
}

/// One wanted line: its index in reading order and its priority (lower first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    pub index: usize,
    pub priority: u64,
}

/// The wanted lines, lowest priority first. With `n` lines and the current
/// line at `c` (the first line when there is no position): the current line is
/// 0; a later unheard line at `i` is `1 + (i - c)`; an earlier unheard line is
/// `n + i`; any heard line is `2n + i`. Every priority is distinct, so the
/// order is total. While playback waits for a chapter, `c` is the first line
/// after the wait (`n` when there is none).
pub fn voice_order(lines: &[LineFacts], current: Option<usize>) -> Vec<Wanted> {
    let n = lines.len() as u64;
    let current = current.unwrap_or(0);
    let mut wanted = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.included && l.placement_current && !l.prepared && l.in_scope)
        // Preserve the sounding take through its boundary.
        .filter(|(_, l)| !l.sounding)
        .map(|(index, l)| {
            let priority = if l.heard {
                2 * n + index as u64
            } else if index == current {
                0
            } else if index > current {
                1 + (index - current) as u64
            } else {
                n + index as u64
            };
            Wanted { index, priority }
        })
        .collect::<Vec<_>>();
    wanted.sort_by_key(|w| w.priority);
    wanted
}
