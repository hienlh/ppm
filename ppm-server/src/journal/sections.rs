use std::ops::Range;

fn is_heading(line: &str) -> bool {
    line.strip_prefix("##")
        .or_else(|| line.strip_prefix('#'))
        .is_some_and(|s| s.starts_with(char::is_whitespace))
}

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
            if is_heading(line) {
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


fn trim_ends<'a>(part: &'a [&'a str]) -> &'a [&'a str] {
    let Some(first) = part.iter().position(|line| !line.trim().is_empty()) else { return &[] };
    let last = part.iter().rposition(|line| !line.trim().is_empty()).unwrap();
    &part[first..=last]
}

/// Blocks of lines, each without blank lines at its ends, one blank line between them (`joinBlocks`).
fn join_blocks(blocks: &[&[&str]]) -> String {
    let kept: Vec<String> = blocks.iter().map(|b| trim_ends(b)).filter(|b| !b.is_empty()).map(|b| b.join("\n")).collect();
    if kept.is_empty() { String::new() } else { format!("{}\n", kept.join("\n\n")) }
}

fn page_lines(body: &str) -> String {
    body.replace("\r\n", "\n").replace('\r', "\n")
}

/// The content inside a section (excluding its heading line), or `None` if absent (`sectionContent`).
pub(crate) fn section_content(body: &str, heading: &str) -> Option<String> {
    let normalized = page_lines(body);
    let lines: Vec<&str> = normalized.split('\n').collect();
    let range = span(&lines, heading)?;
    Some(block(&lines[range.start + 1..range.end]))
}

/// The page with the section's text replaced by `content`; a page without the section gets it at the top (`top`) or at the end
/// (`upsertSection`).
pub(crate) fn upsert_section(body: &str, heading: &str, content: &str, top: bool) -> String {
    let text = content.trim();
    let normalized = page_lines(body);
    let all: Vec<&str> = if body.trim().is_empty() { vec![] } else { normalized.split('\n').collect() };
    let section: Vec<&str> = if text.is_empty() { vec![heading] } else { vec![heading, "", text] };
    match span(&all, heading) {
        Some(range) => join_blocks(&[&all[..range.start], &section, &all[range.end..]]),
        None if top => join_blocks(&[&section, &all]),
        None => join_blocks(&[&all, &section]),
    }
}

/// The page with `line` added as the last line of the section, which is created at the end when missing (`appendToSection`).
pub(crate) fn append_to_section(body: &str, heading: &str, line: &str) -> String {
    let normalized = page_lines(body);
    let all: Vec<&str> = if body.trim().is_empty() { vec![] } else { normalized.split('\n').collect() };
    match span(&all, heading) {
        None => join_blocks(&[&all, &[heading, "", line]]),
        Some(range) => {
            let mut block = vec![heading, ""];
            block.extend_from_slice(trim_ends(&all[range.start + 1..range.end]));
            block.push(line);
            join_blocks(&[&all[..range.start], &block, &all[range.end..]])
        }
    }
}

/// Two pages of one day as one: `first`, with each section of `second` added under the same heading, or at the end when
/// `first` has none. Text the two share is kept once.
pub(super) fn join_pages(first: &str, second: &str) -> String {
    let text = page_lines(second);
    let lines: Vec<&str> = text.split('\n').collect();
    let next = |from: usize| (from..lines.len()).find(|&i| is_heading(lines[i]) && span(&lines[from..], lines[i].trim_end()).is_some_and(|r| r.start == i - from));
    let mut at = next(0).unwrap_or(lines.len());
    let own = page_lines(first);
    let own: Vec<&str> = own.split('\n').collect();
    // The notes above the first heading.
    let top = (0..own.len()).find(|&i| is_heading(own[i]) && span(&own, own[i].trim_end()).is_some_and(|r| r.start == i)).unwrap_or(own.len());
    let above: &[&str] = if block(&own[..top]) == block(&lines[..at]) { &[] } else { &lines[..at] };
    let mut page = join_blocks(&[&own[..top], above, &own[top..]]);
    while at < lines.len() {
        let heading = lines[at].trim_end();
        let end = at + span(&lines[at..], heading).map_or(1, |r| r.end);
        let more = block(&lines[at + 1..end]);
        let content = match section_content(&page, heading) {
            Some(have) if have == more || more.is_empty() => have,
            Some(have) if have.is_empty() => more,
            // The log is one list of lines; any other section is text.
            Some(have) => format!("{have}{}{more}", if heading == "## Log" { "\n" } else { "\n\n" }),
            None => more,
        };
        page = upsert_section(&page, heading, &content, false);
        at = end;
    }
    page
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
    #[test]
    fn a_section_is_replaced_or_added_and_a_line_is_appended_to_the_log() {
        assert_eq!(upsert_section("", "## Suggestions", "- a", false), "## Suggestions\n\n- a\n");
        assert_eq!(upsert_section("note", "## Weekly", " one ", false), "note\n\n## Weekly\n\none\n");
        assert_eq!(upsert_section("note\n\n## Weekly\n\nold\n\n## Log\n\nx", "## Weekly", "", false), "note\n\n## Weekly\n\n## Log\n\nx\n");
        assert_eq!(upsert_section("note", "## Summary", "s", true), "## Summary\n\ns\n\nnote\n");
        assert_eq!(append_to_section("", "## Log", "- 1"), "## Log\n\n- 1\n");
        assert_eq!(append_to_section("## Log\n\n- 1\n\n## Other\n\nz", "## Log", "- 2"), "## Log\n\n- 1\n- 2\n\n## Other\n\nz\n");
        // A heading inside a fence is not a section.
        assert_eq!(append_to_section("```\n## Log\n```", "## Log", "- 1"), "```\n## Log\n```\n\n## Log\n\n- 1\n");
    }
}
