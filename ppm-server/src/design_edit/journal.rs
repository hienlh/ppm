//! Undo for canvas writes, exact to the bytes each one changed (TS `design-edit-undo-journal.ts`).
//! In memory, per design, the last 50 writes; offsets are UTF-16 units like the TS ones, so a
//! span is judged on the same text.
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

pub(super) const MAX_UNDO_ENTRIES: usize = 50;
const MAX_ENTRY_CHARS: usize = 2 * 1024 * 1024;
const CONTEXT_CHARS: usize = 32;

#[derive(Clone)]
pub(super) struct Span {
    pub file: String,
    pub start: usize,
    pub old_text: Vec<u16>,
    pub new_text: Vec<u16>,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub id: String,
    pub spans: Vec<Span>,
    pub gen_after: HashMap<String, String>,
}

fn journals() -> &'static Mutex<HashMap<String, Vec<Entry>>> {
    static J: OnceLock<Mutex<HashMap<String, Vec<Entry>>>> = OnceLock::new();
    J.get_or_init(Default::default)
}

pub(super) fn key(project: &str, slug: &str) -> String {
    format!("{project}::{slug}")
}

/// One span turning `before` into `after` (`None` when equal): the changed region plus up to 32
/// unchanged units on each side.
pub(super) fn changed_span(file: &str, before: &str, after: &str) -> Option<Span> {
    if before == after {
        return None;
    }
    let (b, a): (Vec<u16>, Vec<u16>) = (before.encode_utf16().collect(), after.encode_utf16().collect());
    let max = b.len().min(a.len());
    let mut start = 0;
    while start < max && b[start] == a[start] {
        start += 1;
    }
    let mut tail = 0;
    while tail < max - start && b[b.len() - 1 - tail] == a[a.len() - 1 - tail] {
        tail += 1;
    }
    start = start.saturating_sub(CONTEXT_CHARS);
    tail = tail.saturating_sub(CONTEXT_CHARS);
    Some(Span { file: file.to_owned(), start, old_text: b[start..b.len() - tail].to_vec(), new_text: a[start..a.len() - tail].to_vec() })
}

/// Journal one write; the id undoes it. `None` when there is nothing to undo or it is too big.
pub(super) fn record(project: &str, slug: &str, spans: Vec<Span>, gen_after: HashMap<String, String>) -> Option<String> {
    let size: usize = spans.iter().map(|s| s.old_text.len() + s.new_text.len()).sum();
    if spans.is_empty() || size > MAX_ENTRY_CHARS {
        return None;
    }
    let id = uuid::Uuid::new_v4().simple().to_string()[..16].to_owned();
    let mut all = journals().lock().unwrap();
    let list = all.entry(key(project, slug)).or_default();
    list.push(Entry { id: id.clone(), spans, gen_after });
    while list.len() > MAX_UNDO_ENTRIES {
        list.remove(0);
    }
    Some(id)
}

pub(super) fn find(project: &str, slug: &str, id: &str) -> Option<Entry> {
    journals().lock().unwrap().get(&key(project, slug))?.iter().find(|e| e.id == id).cloned()
}

pub(super) fn remove(project: &str, slug: &str, id: &str) {
    if let Some(list) = journals().lock().unwrap().get_mut(&key(project, slug)) {
        list.retain(|e| e.id != id);
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
