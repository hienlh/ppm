//! New log records, pushed to a Logs view that is open (`log-live.ts`): a view subscribes over `/ws/global` and, once a second while it
//! is subscribed, gets what was appended to `ppm.log`, `cloudflared.log` and the browser rows since the last look as a `logs:lines`
//! event. Polling rather than a file watch: the log is appended to many times a second, and one read a second is cheaper and enough
//! for a person watching.
//!
//! The reference keeps one cursor shared by every subscriber; here each socket keeps its own, so a view that subscribes gets what
//! comes after its own subscription and nothing before it.
use super::{
    browser,
    index::{index_for, Entry, Format},
    store::{cloudflared_log_path, ppm_log_path},
};
use crate::{api::db, Server};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

/// A burst past this is cut to its newest lines; the window can page back for the rest.
const MAX_PUSH: usize = 2000;

#[derive(Default, Clone)]
struct Cursor {
    live_gen: String,
    live_count: usize,
    cf_gen: String,
    cf_count: usize,
    browser_rowid: i64,
}

#[derive(Default)]
pub struct Tail {
    cursor: Option<Cursor>,
}

/// What was appended to each source since `cursor`. The first call only takes the current ends.
fn read_new(home: &Path, cursor: Option<Cursor>) -> (Cursor, Vec<Entry>) {
    let live = index_for(&ppm_log_path(home), Format::Ppm);
    let cf = index_for(&cloudflared_log_path(home), Format::Cloudflared);
    let mut next = Cursor {
        live_gen: live.as_ref().map(|l| l.gen.clone()).unwrap_or_default(),
        live_count: live.as_ref().map(|l| l.count()).unwrap_or(0),
        cf_gen: cf.as_ref().map(|c| c.gen.clone()).unwrap_or_default(),
        cf_count: cf.as_ref().map(|c| c.count()).unwrap_or(0),
        browser_rowid: cursor.as_ref().map(|c| c.browser_rowid).unwrap_or(0),
    };
    let Some(cursor) = cursor else {
        next.browser_rowid = browser::last_rowid(home);
        return (next, vec![]);
    };
    let mut entries: Vec<Entry> = vec![];
    for (index, last_gen, last_count) in [(&live, &cursor.live_gen, cursor.live_count), (&cf, &cursor.cf_gen, cursor.cf_count)] {
        if let Some(ix) = index {
            let from = if &ix.gen == last_gen { last_count } else { 0 };
            if ix.count() > from {
                entries.extend(ix.read_entries(&(from..ix.count()).collect::<Vec<_>>()));
            }
        }
    }
    if let Ok(rows) = browser::read_rows(home, 0.0, Some(cursor.browser_rowid), 2000) {
        if let Some(last) = rows.last() {
            next.browser_rowid = last.rowid;
            entries.extend(browser::entries(home, &rows));
        }
    }
    entries.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
    (next, entries)
}

impl Tail {
    pub fn new() -> Self {
        Tail { cursor: None }
    }

    /// One look. The first only takes the current ends; later ones answer the `logs:lines` event to send, if there is one.
    pub async fn poll(&mut self, s: &Server) -> Option<String> {
        let home = (*s.home).clone();
        let before = self.cursor.take();
        let fresh = before.is_some();
        let (cursor, entries) = tokio::task::spawn_blocking(move || read_new(&home, before)).await.ok()?;
        self.cursor = Some(cursor);
        if !fresh || entries.is_empty() {
            return None;
        }
        let entries: Vec<Entry> = entries[entries.len().saturating_sub(MAX_PUSH)..].to_vec();
        let mut sids: Vec<String> = vec![];
        for e in &entries {
            if let Some(sid) = &e.sid {
                if !sids.contains(sid) {
                    sids.push(sid.clone());
                }
            }
        }
        let titles: HashMap<String, String> = if sids.is_empty() { HashMap::new() } else { db(s.clone(), move |c| Ok(super::session_titles(c, &sids))).await.unwrap_or_default() };
        let event: Value = json!({"type": "logs:lines", "entries": entries.iter().map(Entry::json).collect::<Vec<_>>(), "titles": titles});
        Some(event.to_string())
    }
}
