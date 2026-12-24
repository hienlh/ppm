//! What a reader needs of one scan, whichever provider wrote the transcript (`TurnView` of `session-turn-types.ts` of the pinned
//! reference): the visible turns in order, the byte ranges that hold each, and what the index saw begin at an offset, so a range read
//! can be checked against it.
use crate::basic::turns::{self, Scan, Stamp};
use std::collections::{HashMap, HashSet};

pub(crate) struct ViewTurn {
    pub id: String,
    pub started_at: String,
    pub prompt: String,
    /// What the turn holds, as the index counts it (`messageCount`).
    pub messages: usize,
    pub closed: bool,
    /// `(from, to)` byte ranges; an absent `to` means "to where the index has read".
    pub ranges: Vec<(u64, Option<u64>)>,
}

/// What the index saw begin at an offset: a turn's first line (its anchor, and its label), or a Codex rollback record.
pub(crate) enum Boundary<'a> {
    Turn { anchor: &'a str, prompt: Option<&'a str> },
    Rollback,
}

pub(crate) struct View {
    pub provider: &'static str,
    pub turns: Vec<ViewTurn>,
    /// Codex: turns a rollback removed from the thread.
    pub rolled_back: HashSet<String>,
    /// Where the scan stopped; a newest turn's range ends here.
    pub indexed_to: u64,
    pub file: Stamp,
    /// Start offset → the anchor and label the turn there was indexed under.
    pub starts: HashMap<u64, (String, Option<String>)>,
    /// Compaction summaries of a Claude transcript.
    pub summaries: HashSet<String>,
}

impl View {
    pub(crate) fn from_claude(scan: Scan) -> View {
        let turns: Vec<ViewTurn> = scan
            .turns
            .iter()
            .map(|t| ViewTurn {
                id: t.id.clone(),
                started_at: t.started_at.clone(),
                prompt: t.prompt.clone(),
                messages: t.messages,
                closed: false,
                ranges: vec![(t.start, t.end)],
            })
            .collect();
        let starts = scan.turns.iter().map(|t| (t.start, (t.anchor.clone(), Some(t.prompt.clone())))).collect();
        View { provider: "claude", turns, rolled_back: HashSet::new(), indexed_to: scan.indexed_to, file: scan.file, starts, summaries: scan.summaries }
    }

    /// What begins at `offset`, when it is a turn start or (Codex) the rollback record that ended a range.
    pub(crate) fn boundary_at(&self, offset: u64) -> Option<Boundary<'_>> {
        match self.starts.get(&offset) {
            Some((anchor, prompt)) => Some(Boundary::Turn { anchor, prompt: prompt.as_deref() }),
            None if self.provider == "codex" => Some(Boundary::Rollback), // provider-lint: allow(TS session-turn-index.service.ts:96 the turn index has two readers, Claude's and Codex's; a chat on another provider is refused before it gets here)
            None => None,
        }
    }

    /// Whether the transcript is still the one the scan read: unchanged, or only appended to.
    pub(crate) fn unchanged(&self, path: &std::path::Path) -> bool {
        turns::unchanged(path, &self.file, self.indexed_to)
    }
}

/// One range as it is read: `end_recorded` when `to` is where the index saw the next record begin, so the line there can be checked.
pub(crate) struct ReadRange {
    pub from: u64,
    pub to: u64,
    pub end_recorded: bool,
}

/// Bounded ranges: an open end becomes where the index stopped; the total is capped (`boundRanges`).
pub(crate) fn bound_ranges(ranges: &[(u64, Option<u64>)], indexed_to: u64, cap: u64) -> Vec<ReadRange> {
    let mut out = vec![];
    let mut budget = cap;
    for &(from, end) in ranges {
        let to = end.unwrap_or(indexed_to).min(from.saturating_add(budget));
        if to <= from {
            continue;
        }
        out.push(ReadRange { from, to, end_recorded: end == Some(to) });
        budget -= to - from;
        if budget == 0 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_share_one_budget_and_an_open_end_stops_where_the_index_did() {
        let r = bound_ranges(&[(0, Some(100)), (200, None)], 250, 1000);
        assert_eq!(r.iter().map(|r| (r.from, r.to, r.end_recorded)).collect::<Vec<_>>(), vec![(0, 100, true), (200, 250, false)]);
        let cut = bound_ranges(&[(0, Some(100)), (200, Some(300))], 400, 150);
        assert_eq!(cut.iter().map(|r| (r.from, r.to, r.end_recorded)).collect::<Vec<_>>(), vec![(0, 100, true), (200, 250, false)]);
        assert!(bound_ranges(&[(0, Some(100)), (200, Some(300))], 400, 100).len() == 1);
    }
}
