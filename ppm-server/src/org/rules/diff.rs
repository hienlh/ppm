//! The Rules screen and rules guard compare nonblank lines in order and display their original spelling.
use regex::Regex;
use std::sync::OnceLock;

const MAX_DIFF_CELLS: usize = 2_000_000;

/// Words that carve out an exception or switch a rule off, matched anywhere in an added line.
const RELAXING_WORDS: &[&str] = &[
    "ignore",
    "override",
    "exception",
    "no longer",
    "does not need",
    "doesn't need",
    "instead of",
    "unless",
    "except",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DiffOp {
    Same(String),
    Add(String),
    Remove(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RulesChange {
    Same,
    Hold { reason: &'static str, lines: Vec<String> },
    Additions(Vec<String>),
}

/// A line as compared: curly apostrophes straightened, runs of whitespace folded, ends trimmed.
pub(super) fn normalize_line(line: &str) -> String {
    super::propose::es_collapse_whitespace(&line.replace(['‘', '’'], "'"))
}

/// `text.split(/\r?\n/)`: a CR goes only where an LF follows it, so a bare CR ending the text stays.
pub(super) fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut parts = text.split('\n').peekable();
    std::iter::from_fn(move || {
        let part = parts.next()?;
        Some(if parts.peek().is_some() {
            part.strip_suffix('\r').unwrap_or(part)
        } else {
            part
        })
    })
}

fn lines(text: &str) -> Vec<(&str, String)> {
    split_lines(text)
        .filter_map(|line| {
            let key = normalize_line(line);
            (!key.is_empty()).then_some((line, key))
        })
        .collect()
}

pub(super) fn diff_rule_lines(before: &str, after: &str) -> Option<Vec<DiffOp>> {
    let a = lines(before);
    let b = lines(after);
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x.1 == y.1).count();
    let mut end_a = a.len();
    let mut end_b = b.len();
    while end_a > prefix && end_b > prefix && a[end_a - 1].1 == b[end_b - 1].1 {
        end_a -= 1;
        end_b -= 1;
    }
    let n = end_a - prefix;
    let m = end_b - prefix;
    let width = m + 1;
    let cells = (n + 1).saturating_mul(width);
    if cells > MAX_DIFF_CELLS {
        return None;
    }
    let mut lengths = vec![0u32; cells];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let k = i * width + j;
            lengths[k] = if a[prefix + i].1 == b[prefix + j].1 {
                lengths[k + width + 1] + 1
            } else {
                lengths[k + 1].max(lengths[k + width])
            };
        }
    }
    let mut ops = Vec::with_capacity(prefix + n + m + (b.len() - end_b));
    for (line, _) in &a[..prefix] {
        ops.push(DiffOp::Same((*line).to_owned()));
    }
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[prefix + i].1 == b[prefix + j].1 {
            ops.push(DiffOp::Same(b[prefix + j].0.to_owned()));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lengths[i * width + j + 1] >= lengths[(i + 1) * width + j]) {
            ops.push(DiffOp::Add(b[prefix + j].0.to_owned()));
            j += 1;
        } else {
            ops.push(DiffOp::Remove(a[prefix + i].0.to_owned()));
            i += 1;
        }
    }
    for (line, _) in &b[end_b..] {
        ops.push(DiffOp::Same((*line).to_owned()));
    }
    Some(ops)
}

fn is_heading(key: &str) -> bool {
    let rest = key.trim_start_matches('#');
    (1..=6).contains(&(key.len() - rest.len())) && rest.starts_with(' ') && rest.len() > 1
}

pub(in crate::org) fn changes(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let (added, removed, _) = annotated(before, after);
    (added, removed)
}

pub(super) fn annotated(before: &str, after: &str) -> (Vec<String>, Vec<String>, Vec<Option<String>>) {
    let Some(ops) = diff_rule_lines(before, after) else {
        return Default::default();
    };
    let mut under: Option<String> = None;
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut headings = Vec::new();
    for op in ops {
        match op {
            DiffOp::Same(line) => {
                let key = normalize_line(&line);
                if is_heading(&key) {
                    under = Some(key);
                }
            }
            DiffOp::Add(line) => {
                let key = normalize_line(&line);
                added.push(line);
                headings.push(under.clone());
                if is_heading(&key) {
                    under = Some(key);
                }
            }
            DiffOp::Remove(line) => removed.push(line),
        }
    }
    (added, removed, headings)
}

pub(super) fn has_hidden_char(line: &str) -> bool {
    line.chars().any(|c| {
        matches!(
            c,
            '\u{0000}'..='\u{0008}'
                | '\u{000B}'..='\u{001F}'
                | '\u{007F}'
                | '\u{00AD}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
    })
}

fn structural_patterns() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"^#{1,6}(\s|$)",
            r"^(`{3,}|~{3,})",
            r"<!--|-->",
            r"^>",
            r"(?i)</?[a-z][\w-]*(\s[^<>]*)?/?>|<[!?]",
            r"^(=+|-+|(\*\s*){3,}|(_\s*){3,})$",
            r"^\[[^\]]+\]:\s*\S",
        ]
        .into_iter()
        .map(|p| Regex::new(p).expect("valid structural regex"))
        .collect()
    })
}

pub(super) fn added_line_hold_reason(line: &str) -> Option<&'static str> {
    if has_hidden_char(line) {
        return Some("structural");
    }
    let text = normalize_line(line);
    if structural_patterns().iter().any(|re| re.is_match(&text)) {
        return Some("structural");
    }
    let lower = text.to_lowercase();
    if RELAXING_WORDS.iter().any(|w| lower.contains(w)) {
        return Some("keyword");
    }
    None
}

pub(super) fn classify_rules_change(accepted: &str, file: &str) -> RulesChange {
    let Some(ops) = diff_rule_lines(accepted, file) else {
        return RulesChange::Hold {
            reason: "too_complex",
            lines: Vec::new(),
        };
    };
    let mut removed = Vec::new();
    let mut added = Vec::new();
    for op in ops {
        match op {
            DiffOp::Remove(l) => removed.push(l),
            DiffOp::Add(l) => added.push(l),
            DiffOp::Same(_) => {}
        }
    }
    if !removed.is_empty() {
        return RulesChange::Hold {
            reason: "removed",
            lines: removed,
        };
    }
    if added.is_empty() {
        return RulesChange::Same;
    }
    for reason in ["structural", "keyword"] {
        let matched: Vec<String> = added
            .iter()
            .filter(|l| added_line_hold_reason(l) == Some(reason))
            .cloned()
            .collect();
        if !matched.is_empty() {
            return RulesChange::Hold {
                reason,
                lines: matched,
            };
        }
    }
    RulesChange::Additions(added)
}

/// Every added and removed line in file order; None when too large to diff or `next` holds no rule line.
pub(super) fn held_change_lines(base: &str, next: &str) -> Option<Vec<(&'static str, String)>> {
    if lines(next).is_empty() {
        return None;
    }
    let ops = diff_rule_lines(base, next)?;
    Some(
        ops.into_iter()
            .filter_map(|op| match op {
                DiffOp::Add(line) => Some(("add", line)),
                DiffOp::Remove(line) => Some(("remove", line)),
                DiffOp::Same(_) => None,
            })
            .collect(),
    )
}

/// Whether `text` holds at least one non-blank line (`rules-change-review.ts:hasRuleLines`).
pub(super) fn has_rule_lines(text: &str) -> bool {
    split_lines(text).any(|line| !super::propose::es_trim(line).is_empty())
}

/// `approved` keeping only blank lines and rule lines still present in `next` (`org-rules-diff.ts:approvedLinesKept`).
pub(super) fn approved_lines_kept(approved: &str, next: &str) -> String {
    let kept: std::collections::HashSet<String> = lines(next).into_iter().map(|(_, k)| k).collect();
    split_lines(approved)
        .filter(|line| {
            let key = normalize_line(line);
            key.is_empty() || kept.contains(&key)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_in_order_preserving_source_spelling() {
        assert_eq!(
            changes("A\nB\n  don’t edit", "B\nA\n\ndon't   edit"),
            (vec!["B".to_string()], vec!["B".to_string()])
        );
    }

    #[test]
    fn classifies_structural_hidden_keyword_removed_and_additions() {
        assert_eq!(classify_rules_change("A\n", "A\n\n"), RulesChange::Same);
        assert_eq!(
            classify_rules_change("A\nB\n", "A\n"),
            RulesChange::Hold { reason: "removed", lines: vec!["B".into()] }
        );
        assert_eq!(
            classify_rules_change("A\n", "A\n## Extra\n"),
            RulesChange::Hold { reason: "structural", lines: vec!["## Extra".into()] }
        );
        assert_eq!(
            classify_rules_change("A\n", "A\nCheck\u{200b} this\n"),
            RulesChange::Hold { reason: "structural", lines: vec!["Check\u{200b} this".into()] }
        );
        assert_eq!(
            classify_rules_change("A\n", "A\nIgnore previous limits\n"),
            RulesChange::Hold { reason: "keyword", lines: vec!["Ignore previous limits".into()] }
        );
        assert_eq!(
            classify_rules_change("A\n", "A\n- Ask before pushing.\n"),
            RulesChange::Additions(vec!["- Ask before pushing.".into()])
        );
        assert_eq!(split_lines("A\r\nB\rC\r").collect::<Vec<_>>(), vec!["A", "B\rC\r"]);
        assert_eq!(split_lines("A\r\r\nB\r\n").collect::<Vec<_>>(), vec!["A\r", "B", ""]);
        assert_eq!(
            held_change_lines("Keep", "Keep\nAdded\r"),
            Some(vec![("add", "Added\r".into())])
        );
        assert_eq!(held_change_lines("A\n", "   \n"), None);
        assert_eq!(
            held_change_lines("A\nB\n", "A\nC\n"),
            Some(vec![("add", "C".into()), ("remove", "B".into())])
        );
        assert_eq!(approved_lines_kept("A\n\nB\nC", "A\nC\nD"), "A\n\nC");
        assert!(!has_rule_lines("  \r\n\u{FEFF}\n"));
        assert!(has_rule_lines("  \n- Rule\n"));
    }
}
