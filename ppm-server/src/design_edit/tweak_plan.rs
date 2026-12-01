//! Decides, per tweak, which bytes of which file change (TS `tweak-patch-plan.ts`): the declaration
//! to patch is the one that wins on screen, the last across the page's style sources.
use super::{
    css_root::{append_root_block, replace_value, scan_root_vars, Scan},
    style_sources::{head_end_offset, StyleSource},
    tweak_model::Tweak,
};
use crate::design_comments::{html_source::HtmlSource, model::{refuse, Refusal}};

pub(super) struct Planned {
    pub def: Tweak,
    /// Already validated against `def`.
    pub value: String,
}

fn refused(message: String) -> Refusal {
    refuse(422, "ETWEAKTARGET", message)
}

struct Found {
    index: usize,
    start: usize,
    end: usize,
    conditional: bool,
    at_rule: Option<String>,
    exclusive: bool,
    important: bool,
}
struct Replacement {
    index: usize,
    start: usize,
    end: usize,
    value: String,
}
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

/// The `[start, end)` byte range of a source's CSS inside its file.
fn region<'a>(text: &'a str, s: &StyleSource) -> &'a str {
    &text[s.start.min(text.len())..s.end.min(text.len())]
}
fn key(s: &StyleSource) -> (String, usize) {
    (s.file.clone(), s.start)
}

/// New text of every file that changes, in the order the edits were first made. `texts` holds each
/// source file's current text.
pub(super) fn plan_tweak_patches(
    entry: &str,
    sources: &[StyleSource],
    texts: &[(String, String)],
    tweaks: &[Planned],
) -> Result<Vec<(String, String)>, Refusal> {
    let text_of = |file: &str| -> &str { &texts.iter().find(|(f, _)| f == file).expect("style source without text").1 };
    let scans: Vec<Scan> = sources.iter().map(|s| scan_root_vars(region(text_of(&s.file), s))).collect();
    let writable = |i: usize| !sources[i].outside && !sources[i].conditional && scans[i].ends_clean;

    let mut replacements: Vec<Replacement> = Vec::new();
    let mut appends: Vec<(usize, Vec<(String, String)>)> = Vec::new();
    let mut new_block: Vec<(String, String)> = Vec::new();

    for Planned { def, value } in tweaks {
        let mut found: Vec<Found> = Vec::new();
        for (index, s) in sources.iter().enumerate() {
            for d in &scans[index].declarations {
                if d.name != def.var {
                    continue;
                }
                found.push(Found {
                    index,
                    start: d.value_start,
                    end: d.value_end,
                    conditional: d.conditional || s.conditional,
                    at_rule: d.at_rule.clone(),
                    exclusive: d.exclusive,
                    important: d.important,
                });
            }
        }
        if let Some(f) = found.iter().find(|f| f.important) {
            return Err(refused(format!("{} is marked !important in {}, so a tweak cannot take its place. Ask the AI to drop the !important.", def.var, sources[f.index].file)));
        }
        let last = found.last();
        let last_file = last.map(|l| sources[l.index].file.as_str()).unwrap_or("");
        if let Some(l) = last {
            if sources[l.index].outside {
                return Err(refused(format!("{} is set last in {last_file}, which every design in the project shares. Ask the AI to declare it in this design's own :root instead.", def.var)));
            }
            if l.conditional {
                let place = l.at_rule.as_ref().map_or("a stylesheet limited by its media attribute".to_owned(), |r| format!("an {r} block"));
                return Err(refused(format!("{} is set last inside {place} in {last_file}, so a new value would only apply some of the time. Ask the AI to move it into an unconditional :root block.", def.var)));
            }
            if l.exclusive {
                replacements.push(Replacement { index: l.index, start: l.start, end: l.end, value: value.clone() });
                continue;
            }
        }
        // Append. After a shared-selector declaration, the block must come at or after its source.
        let from = last.map_or(0, |l| l.index);
        let mut candidates: Vec<usize> = (0..sources.len()).filter(|&i| i >= from && writable(i)).collect();
        let preferred = def.file.as_ref().and_then(|f| candidates.iter().copied().filter(|&i| sources[i].file == *f).last());
        let target = preferred.or_else(|| candidates.pop());
        if let Some(t) = target {
            match appends.iter_mut().find(|(i, _)| *i == t) {
                Some((_, list)) => list.push((def.var.clone(), value.clone())),
                None => appends.push((t, vec![(def.var.clone(), value.clone())])),
            }
        } else if last.is_some() {
            return Err(refused(format!("{last_file} does not end cleanly (an unclosed comment, string or rule), so a :root block for {} cannot be added after it safely.", def.var)));
        } else {
            new_block.push((def.var.clone(), value.clone()));
        }
    }

    // One edit per source region: its in-place replacements first, then its appended block.
    let mut edits: Vec<(String, Vec<Edit>)> = Vec::new();
    let add_edit = |edits: &mut Vec<(String, Vec<Edit>)>, file: &str, edit: Edit| match edits.iter_mut().find(|(f, _)| f == file) {
        Some((_, list)) => list.push(edit),
        None => edits.push((file.to_owned(), vec![edit])),
    };
    // The first source with the same file and start stands for the region.
    let first_of = |i: usize| sources.iter().position(|s| key(s) == key(&sources[i])).unwrap();
    let mut regions: Vec<usize> = appends.iter().map(|(i, _)| *i).collect();
    for r in &replacements {
        regions.push(first_of(r.index));
    }
    regions.sort_unstable();
    regions.dedup();
    let mut seen: Vec<(String, usize)> = Vec::new();
    for i in regions {
        let s = &sources[i];
        if seen.contains(&key(s)) {
            continue;
        }
        seen.push(key(s));
        let mut css = region(text_of(&s.file), s).to_owned();
        let mut inside: Vec<&Replacement> = replacements.iter().filter(|r| key(&sources[r.index]) == key(s)).collect();
        inside.sort_by(|a, b| b.start.cmp(&a.start));
        for r in inside {
            css = replace_value(&css, r.start, r.end, &r.value);
        }
        let extra: Vec<(String, String)> = sources
            .iter()
            .enumerate()
            .filter(|(_, o)| key(o) == key(s))
            .flat_map(|(j, _)| appends.iter().filter(move |(a, _)| *a == j).flat_map(|(_, l)| l.clone()))
            .collect();
        let Some(next) = append_root_block(&css, &extra) else {
            return Err(refused(format!("{} does not end cleanly, so a :root block cannot be added to it safely.", s.file)));
        };
        add_edit(&mut edits, &s.file, Edit { start: s.start, end: s.end, text: next });
    }
    if !new_block.is_empty() {
        let html = text_of(entry);
        let eol = if html.contains("\r\n") { "\r\n" } else { "\n" };
        let block = append_root_block("", &new_block).unwrap().replace('\n', eol);
        let parsed = parse_html(html);
        let at = head_end_offset(html, &parsed);
        add_edit(&mut edits, entry, Edit { start: at, end: at, text: format!("<style>{eol}{block}</style>{eol}") });
    }

    let mut out = Vec::new();
    for (file, mut list) in edits {
        let original = text_of(&file);
        let mut text = original.to_owned();
        list.sort_by(|a, b| b.start.cmp(&a.start));
        for e in list {
            text = format!("{}{}{}", &text[..e.start], e.text, &text[e.end..]);
        }
        if text != original {
            out.push((file, text));
        }
    }
    Ok(out)
}

fn parse_html(text: &str) -> HtmlSource {
    crate::design_comments::html_source::parse(text)
}
