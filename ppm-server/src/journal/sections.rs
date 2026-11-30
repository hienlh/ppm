use std::ops::Range;

/// Only headings outside fenced examples delimit a journal section.
fn span(lines: &[&str], heading: &str) -> Option<Range<usize>> {
    let mut start = None;
    let mut fence = None;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if line.len() - trimmed.len() <= 3
            && (trimmed.starts_with("```") || trimmed.starts_with("~~~"))
        {
            let marker = trimmed.as_bytes()[0];
            if fence == Some(marker) {
                fence = None;
            } else if fence.is_none() {
                fence = Some(marker);
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        if let Some(start) = start {
            if line
                .strip_prefix("##")
                .or_else(|| line.strip_prefix('#'))
                .is_some_and(|s| s.starts_with(char::is_whitespace))
            {
                return Some(start..i);
            }
        } else if line.trim_end() == heading {
            start = Some(i);
        }
    }
    start.map(|i| i..lines.len())
}

fn block(lines: &[&str]) -> String {
    let Some(first) = lines.iter().position(|line| !line.trim().is_empty()) else {
        return String::new();
    };
    let last = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .unwrap();
    lines[first..=last].join("\n")
}

pub(super) fn summary_section(body: &str, summary: Option<&str>) -> String {
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.split('\n').collect();
    let range = span(&lines, "## Summary").unwrap_or(0..0);
    let mut blocks = vec![block(&lines[..range.start])];
    if let Some(summary) = summary {
        blocks.push(format!("## Summary\n\n{}", summary.trim()));
    }
    blocks.push(block(&lines[range.end..]));
    let result = blocks
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if summary.is_some() {
        format!("{result}\n")
    } else {
        result.trim().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_fenced_headings_and_concurrent_notes() {
        let source =
            "User note\n\n~~~txt\n## Summary\n~~~\n\n## Summary\n\nold\n\n## Log\n\nnew note\n";
        let updated = summary_section(source, Some("new summary"));
        assert_eq!(updated, source.replace("old", "new summary"));
        assert_eq!(
            summary_section(&updated, None),
            "User note\n\n~~~txt\n## Summary\n~~~\n\n## Log\n\nnew note"
        );
    }
}
