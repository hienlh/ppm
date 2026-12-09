//! Every log PPM keeps, read as one list (`log-store.ts`): `ppm.log` and its rotated copies, `cloudflared.log`, and the browsers'
//! console lines from the session trace. `query` filters and pages it for the Logs window.
use super::{
    browser,
    index::{index_for, read_first_gen, Entry, FileIndex, Format, FLAG_RESTART, LV_ERROR, LV_WARN, SOURCES, SRC_BROWSER},
    jsutil::js_slice,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const MAX_PAGE: f64 = 5000.0;
pub const MAX_REACH: usize = 15_000;
pub const REACH_CONTEXT: usize = 20;
pub const LOG_GENERATIONS: u32 = 3;
pub const MAX_LOG_BYTES: u64 = 20 * 1024 * 1024;

pub fn ppm_log_path(home: &Path) -> PathBuf {
    home.join("ppm.log")
}

pub fn cloudflared_log_path(home: &Path) -> PathBuf {
    home.join("cloudflared.log")
}

/// The review address's connector log (`supervisor/share_host.rs`): ppm-rs's own, read beside `cloudflared.log`.
pub fn share_connector_log_path(home: &Path) -> PathBuf {
    home.join("cloudflared-share.log")
}

/// `~/…` when under the home folder: what the person would recognise.
pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && text.starts_with(&format!("{home}/")) => format!("~{}", &text[home.len()..]),
        _ => text,
    }
}

/// Oldest first: `ppm.log.3` … `ppm.log.1`, then `ppm.log`. A rotated file that starts with the same record as a newer one is a copy
/// of it (rotation's copy succeeded and the truncate failed), so it is left out.
pub fn ppm_log_files(home: &Path) -> Vec<PathBuf> {
    let base = ppm_log_path(home);
    let mut out: Vec<PathBuf> = vec![];
    let mut gens: HashSet<String> = HashSet::new();
    for g in 0..=LOG_GENERATIONS {
        let path = if g == 0 { base.clone() } else { PathBuf::from(format!("{}.{g}", base.display())) };
        if let Some(gen) = read_first_gen(&path, Format::Ppm) {
            if !gens.insert(gen) {
                continue;
            }
        }
        out.insert(0, path);
    }
    out
}

pub enum Stream {
    File { ix: Arc<FileIndex>, base: usize, chain: bool },
    List(Vec<Entry>),
}

impl Stream {
    fn count(&self) -> usize {
        match self {
            Stream::File { ix, base, .. } => ix.count() - base,
            Stream::List(l) => l.len(),
        }
    }
    fn chain(&self) -> bool {
        matches!(self, Stream::File { chain: true, .. })
    }
    fn ts(&self, i: usize) -> f64 {
        match self {
            Stream::File { ix, base, .. } => ix.recs[base + i].ts,
            Stream::List(l) => l[i].ts,
        }
    }
    /// The time the merge places record `i` by.
    fn key(&self, i: usize) -> f64 {
        match self {
            Stream::File { ix, base, .. } => ix.recs[base + i].order,
            Stream::List(l) => l[i].ts,
        }
    }
    fn lv(&self, i: usize) -> u8 {
        match self {
            Stream::File { ix, base, .. } => ix.recs[base + i].lv,
            Stream::List(l) => l[i].lv,
        }
    }
    fn src(&self, i: usize) -> u8 {
        match self {
            Stream::File { ix, base, .. } => ix.recs[base + i].src,
            Stream::List(l) => l[i].src,
        }
    }
    fn tag(&self, i: usize) -> &str {
        match self {
            Stream::File { ix, base, .. } => &ix.recs[base + i].tag,
            Stream::List(l) => &l[i].tag,
        }
    }
    fn sid(&self, i: usize) -> Option<&str> {
        match self {
            Stream::File { ix, base, .. } => ix.recs[base + i].sid.as_deref(),
            Stream::List(l) => l[i].sid.as_deref(),
        }
    }
    fn flags(&self, i: usize) -> u8 {
        match self {
            Stream::File { ix, base, .. } => ix.recs[base + i].flags,
            Stream::List(_) => 0,
        }
    }
    /// The entries at `indices`; `None` where the record could not be read.
    fn entries(&self, indices: &[usize]) -> Vec<Option<Entry>> {
        match self {
            Stream::File { ix, base, .. } => {
                let Ok(mut file) = std::fs::File::open(&ix.path) else { return vec![None; indices.len()] };
                let size = file.metadata().map(|m| m.len()).unwrap_or(0);
                indices.iter().map(|&i| ix.read_text(&mut file, size, base + i).map(|t| ix.entry_from_text(base + i, &t))).collect()
            }
            Stream::List(l) => indices.iter().map(|&i| Some(l[i].clone())).collect(),
        }
    }
    fn index_of_id(&self, id: &str) -> Option<usize> {
        match self {
            Stream::File { ix, base, .. } => ix.index_of_id(id).and_then(|j| j.checked_sub(*base)),
            Stream::List(l) => l.iter().position(|e| e.id == id),
        }
    }
}

fn file_stream(ix: Arc<FileIndex>, from: f64, chain: bool) -> Stream {
    let base = ix.lower_bound(from);
    Stream::File { ix, base, chain }
}

/// The time PPM last started, from the supervisor's own line; 0 when none is kept.
fn last_restart(home: &Path) -> f64 {
    for path in ppm_log_files(home).into_iter().rev() {
        let Some(f) = index_for(&path, Format::Ppm) else { continue };
        if let Some(r) = f.recs.iter().rev().find(|r| r.flags & FLAG_RESTART != 0) {
            return r.ts;
        }
    }
    0.0
}

/// Streams covering `[from, now]`, oldest file first.
fn open_streams(home: &Path, from: f64) -> Vec<Stream> {
    let mut streams = vec![];
    let live = ppm_log_path(home);
    for path in ppm_log_files(home) {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        // A rotated file last written before the range starts holds nothing in it.
        if path != live && from > 0.0 {
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
            if mtime < from {
                continue;
            }
        }
        let Some(ix) = index_for(&path, Format::Ppm) else { continue };
        if ix.count() == 0 {
            continue;
        }
        streams.push(file_stream(ix, from, true));
    }
    for (path, format) in [(cloudflared_log_path(home), Format::Cloudflared), (share_connector_log_path(home), Format::CloudflaredShare)] {
        if let Some(ix) = index_for(&path, format) {
            if ix.count() > 0 {
                streams.push(file_stream(ix, from, false));
            }
        }
    }
    if let Ok(rows) = browser::read_rows(home, from, None, 50_000) {
        if !rows.is_empty() {
            streams.push(Stream::List(browser::entries(home, &rows)));
        }
    }
    streams
}

struct Merged {
    s: Vec<u32>,
    i: Vec<u32>,
}

impl Merged {
    fn n(&self) -> usize {
        self.s.len()
    }
}

/// All streams' records in one order. No stream's own order is changed: `ppm.log` and its rotated copies are one log written in
/// sequence and are taken file by file; only separate logs are interleaved, by `key`.
fn merge(streams: &[Stream]) -> Merged {
    let n: usize = streams.iter().map(Stream::count).sum();
    let mut out = Merged { s: Vec::with_capacity(n), i: Vec::with_capacity(n) };
    let mut pos = vec![0usize; streams.len()];
    let before: Vec<Vec<usize>> = streams
        .iter()
        .enumerate()
        .map(|(j, st)| if st.chain() { (0..j).filter(|k| streams[*k].chain()).collect() } else { vec![] })
        .collect();
    for _ in 0..n {
        let mut best: Option<usize> = None;
        let mut best_key = f64::INFINITY;
        for j in 0..streams.len() {
            if pos[j] >= streams[j].count() {
                continue;
            }
            if before[j].iter().any(|&e| pos[e] < streams[e].count()) {
                continue;
            }
            let t = streams[j].key(pos[j]);
            if best.is_none() || t < best_key {
                best = Some(j);
                best_key = t;
            }
        }
        let b = best.expect("a stream with records left");
        out.s.push(b as u32);
        out.i.push(pos[b] as u32);
        pos[b] += 1;
    }
    out
}

/// Where records `ids` sit in the merged order: the first and the last of them.
fn positions_of(streams: &[Stream], all: &Merged, ids: &[String]) -> (Option<usize>, Option<usize>) {
    let mut want: HashSet<(u32, u32)> = HashSet::new();
    for id in ids {
        for (j, st) in streams.iter().enumerate() {
            if let Some(i) = st.index_of_id(id) {
                want.insert((j as u32, i as u32));
                break;
            }
        }
    }
    let (mut first, mut last) = (None, None);
    if want.is_empty() {
        return (first, last);
    }
    for k in 0..all.n() {
        if want.contains(&(all.s[k], all.i[k])) {
            if first.is_none() {
                first = Some(k);
            }
            last = Some(k);
        }
    }
    (first, last)
}

pub struct LogQuery {
    /// `None` is every source.
    pub src: Option<u8>,
    /// debug, info, warn, error
    pub levels: [bool; 4],
    pub tags_off: Vec<String>,
    pub q: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub chat: Option<String>,
    /// "15m" | "1h" | "restart" | "today" | "all"
    pub range: String,
    pub from: f64,
    pub before: Option<String>,
    pub reach: Option<String>,
    pub limit: f64,
}

enum Search {
    /// No search text.
    Off,
    /// A regular expression that does not compile.
    Bad,
    On(regress::Regex),
}

fn escape_js_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn compile_search(p: &LogQuery) -> Search {
    if p.q.is_empty() {
        return Search::Off;
    }
    let source = if p.regex { p.q.clone() } else { escape_js_regex(&p.q) };
    let flags = regress::Flags {
        icase: !p.case_sensitive,
        ..Default::default()
    };
    match regress::Regex::with_flags(&source, flags) {
        Ok(re) => Search::On(re),
        Err(_) => Search::Bad,
    }
}

fn search_text(e: &Entry, titles: &HashMap<String, String>) -> String {
    let title = e.sid.as_ref().and_then(|s| titles.get(s)).filter(|t| !t.is_empty()).map(|t| format!(" {t}")).unwrap_or_default();
    let more = match &e.more {
        Some(m) if !m.is_empty() => format!("\n{}", m.join("\n")),
        _ => String::new(),
    };
    format!("{} {}{}{}", e.tag, e.msg, title, more)
}

struct Tags {
    order: Vec<(String, u32)>,
    at: HashMap<String, usize>,
}

impl Tags {
    fn new() -> Self {
        Tags { order: vec![], at: HashMap::new() }
    }
    fn add(&mut self, tag: &str) {
        match self.at.get(tag) {
            Some(&i) => self.order[i].1 += 1,
            None => {
                self.at.insert(tag.to_string(), self.order.len());
                self.order.push((tag.to_string(), 1));
            }
        }
    }
}

fn files_info(home: &Path, devices: usize, retention: &Value) -> Value {
    let live = ppm_log_path(home);
    let ppm_bytes = std::fs::metadata(&live).map(|m| m.len()).unwrap_or(0);
    let rotated = ppm_log_files(home).iter().filter(|p| **p != live && std::fs::metadata(p).is_ok()).count();
    let cf = cloudflared_log_path(home);
    let (cf_bytes, cf_path) = match std::fs::metadata(&cf) {
        Ok(m) => (m.len(), json!(display_path(&cf))),
        Err(_) => (0, Value::Null),
    };
    json!({
        "ppmLogPath": display_path(&live), "ppmLogBytes": ppm_bytes, "capBytes": MAX_LOG_BYTES, "generations": LOG_GENERATIONS,
        "rotatedFiles": rotated, "cloudflaredPath": cf_path, "cloudflaredBytes": cf_bytes, "browserDevices": devices,
        "browserRetentionDays": retention,
    })
}

/// One page of records for the Logs window: the newest `limit` that pass the filter (before `before`, when paging back), plus the
/// per-source counts the sidebar shows and the chats in range for the chat menu.
pub fn query(home: &Path, p: &LogQuery, titles_of: &dyn Fn(&[String]) -> HashMap<String, String>, retention: &Value) -> Value {
    let from_ts = match p.range.as_str() {
        "restart" => last_restart(home),
        "all" => 0.0,
        _ => p.from.max(0.0),
    };
    let streams = open_streams(home, from_ts);
    let all = merge(&streams);
    let limit = p.limit.min(MAX_PAGE).max(1.0);

    // Sidebar counts, chats and restarts: over the whole range, before any filter.
    let mut totals = [(0u64, 0u64, 0u64); 8];
    let mut tag_counts: Vec<Tags> = (0..8).map(|_| Tags::new()).collect();
    let mut chat_order: Vec<(String, u64, f64)> = vec![];
    let mut chat_at: HashMap<String, usize> = HashMap::new();
    let mut restarts: Vec<f64> = vec![];
    let mut devices: HashSet<String> = HashSet::new();
    for k in 0..all.n() {
        let st = &streams[all.s[k] as usize];
        let i = all.i[k] as usize;
        let src = st.src(i) as usize;
        totals[src].0 += 1;
        let lv = st.lv(i);
        if lv >= LV_ERROR {
            totals[src].1 += 1;
        } else if lv == LV_WARN {
            totals[src].2 += 1;
        }
        tag_counts[src].add(st.tag(i));
        if src == SRC_BROWSER as usize {
            devices.insert(st.tag(i).to_string());
        }
        if let Some(sid) = st.sid(i) {
            match chat_at.get(sid) {
                Some(&c) => {
                    chat_order[c].1 += 1;
                    chat_order[c].2 = st.ts(i);
                }
                None => {
                    chat_at.insert(sid.to_string(), chat_order.len());
                    chat_order.push((sid.to_string(), 1, st.ts(i)));
                }
            }
        }
        if st.flags(i) & FLAG_RESTART != 0 {
            restarts.push(st.ts(i));
        }
    }
    let mut stats = Map::new();
    for (n, name) in SOURCES.iter().enumerate() {
        let mut tags = tag_counts[n].order.clone();
        tags.sort_by(|a, b| b.1.cmp(&a.1));
        stats.insert(name.to_string(), json!({"total": totals[n].0, "err": totals[n].1, "warn": totals[n].2, "tags": tags.iter().map(|(t, c)| json!([t, c])).collect::<Vec<_>>()}));
    }
    chat_order.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    chat_order.truncate(40);
    let mut chats: Vec<(String, u64, f64, Option<String>)> = chat_order.into_iter().map(|(s, c, l)| (s, c, l, None)).collect();

    // Cheap filters first, on the columns.
    let level_on = [p.levels[0], p.levels[1], p.levels[2], p.levels[3], p.levels[3]];
    let tags_off: HashSet<&str> = p.tags_off.iter().map(String::as_str).collect();
    let mut before_pos = all.n();
    if let Some(b) = &p.before {
        if let (Some(k), _) = positions_of(&streams, &all, std::slice::from_ref(b)) {
            before_pos = k;
        }
    }
    let mut candidates: Vec<usize> = vec![];
    let mut in_range = 0u64;
    for k in 0..all.n() {
        let st = &streams[all.s[k] as usize];
        let i = all.i[k] as usize;
        let src = st.src(i);
        if let Some(want) = p.src {
            if src != want {
                continue;
            }
        }
        in_range += 1;
        if !level_on[st.lv(i) as usize] {
            continue;
        }
        if !tags_off.is_empty() && tags_off.contains(format!("{}:{}", SOURCES[src as usize], st.tag(i)).as_str()) {
            continue;
        }
        if let Some(chat) = &p.chat {
            if st.sid(i) != Some(chat.as_str()) {
                continue;
            }
        }
        candidates.push(k);
    }

    let search = compile_search(p);
    let chat_sids: Vec<String> = chats.iter().map(|c| c.0.clone()).collect();
    let mut titles = titles_of(&chat_sids);

    let matched_positions: Vec<usize>;
    let mut searched: Option<Vec<(usize, Entry)>> = None;
    match &search {
        Search::Bad => matched_positions = vec![],
        Search::Off => matched_positions = candidates.clone(),
        Search::On(re) => {
            let mut per_stream: Vec<(u32, Vec<usize>)> = vec![];
            for &k in &candidates {
                match per_stream.iter_mut().find(|(s, _)| *s == all.s[k]) {
                    Some((_, ks)) => ks.push(k),
                    None => per_stream.push((all.s[k], vec![k])),
                }
            }
            let mut keep: Vec<(usize, Entry)> = vec![];
            for (s, ks) in per_stream {
                let st = &streams[s as usize];
                let entries = st.entries(&ks.iter().map(|k| all.i[*k] as usize).collect::<Vec<_>>());
                for (k, e) in ks.into_iter().zip(entries) {
                    let Some(e) = e else { continue };
                    if re.find(&search_text(&e, &titles)).is_some() {
                        keep.push((k, e));
                    }
                }
            }
            keep.sort_by_key(|(k, _)| *k);
            matched_positions = keep.iter().map(|(k, _)| *k).collect();
            searched = Some(keep);
        }
    }

    let before_matches: Vec<usize> = matched_positions.iter().copied().filter(|k| *k < before_pos).collect();
    let mut page_size = limit.trunc() as usize;
    let mut reach_missed: Option<&str> = None;
    if let Some(reach) = &p.reach {
        match positions_of(&streams, &all, std::slice::from_ref(reach)).0 {
            None => reach_missed = Some("gone"),
            Some(kr) => {
                let need = before_matches.iter().rev().take_while(|k| **k >= kr).count();
                page_size = page_size.max(need + REACH_CONTEXT);
                if page_size > MAX_REACH {
                    page_size = MAX_REACH;
                    reach_missed = Some("far");
                }
            }
        }
    }
    let skip = before_matches.len().saturating_sub(page_size);
    let page_positions: Vec<usize> = before_matches[skip..].to_vec();
    let page_entries: Vec<Entry> = match searched {
        Some(keep) => {
            let kept: Vec<Entry> = keep.into_iter().filter(|(k, _)| *k < before_pos).map(|(_, e)| e).collect();
            let skip = kept.len().saturating_sub(page_size);
            kept[skip..].to_vec()
        }
        None => {
            let mut by_pos: HashMap<usize, Entry> = HashMap::new();
            let mut per_stream: Vec<(u32, Vec<usize>)> = vec![];
            for &k in &page_positions {
                match per_stream.iter_mut().find(|(s, _)| *s == all.s[k]) {
                    Some((_, ks)) => ks.push(k),
                    None => per_stream.push((all.s[k], vec![k])),
                }
            }
            for (s, ks) in per_stream {
                let st = &streams[s as usize];
                let entries = st.entries(&ks.iter().map(|k| all.i[*k] as usize).collect::<Vec<_>>());
                for (k, e) in ks.into_iter().zip(entries) {
                    if let Some(e) = e {
                        by_pos.insert(k, e);
                    }
                }
            }
            page_positions.iter().filter_map(|k| by_pos.remove(k)).collect()
        }
    };

    let mut missing: Vec<String> = vec![];
    for e in &page_entries {
        if let Some(sid) = &e.sid {
            if !titles.contains_key(sid) && !missing.contains(sid) {
                missing.push(sid.clone());
            }
        }
    }
    if !missing.is_empty() {
        titles.extend(titles_of(&missing));
    }
    for c in chats.iter_mut() {
        c.3 = titles.get(&c.0).cloned();
    }

    let mut out = json!({
        "entries": page_entries.iter().map(Entry::json).collect::<Vec<_>>(),
        "matched": matched_positions.len(),
        "inRange": in_range,
        "hasMore": before_matches.len() > page_positions.len(),
        "stats": Value::Object(stats),
        "chats": chats.iter().map(|(sid, count, last, title)| json!({"sid": sid, "title": title, "count": count, "last": super::index::ts_json(*last)})).collect::<Vec<_>>(),
        "titles": titles,
        "restarts": restarts.iter().map(|t| super::index::ts_json(*t)).collect::<Vec<_>>(),
        "fromTs": super::index::ts_json(from_ts),
        "files": files_info(home, devices.len(), retention),
    });
    if matches!(search, Search::Bad) {
        out["badRegex"] = json!(true);
    }
    if let Some(r) = reach_missed {
        out["reachMissed"] = json!(r);
    }
    out
}

/// Records `ids` wherever they are kept, plus `around` records of the same source each side.
pub fn read_around(home: &Path, ids: &[String], around: f64, src: Option<u8>) -> (Vec<Entry>, Vec<Entry>) {
    if ids.is_empty() || around <= 0.0 {
        return (vec![], vec![]);
    }
    let streams = open_streams(home, 0.0);
    let all = merge(&streams);
    let (Some(first), Some(last)) = positions_of(&streams, &all, ids) else { return (vec![], vec![]) };
    let pick = |from: i64, step: i64| -> Vec<usize> {
        let mut out = vec![];
        let mut k = from;
        while k >= 0 && (k as usize) < all.n() && (out.len() as f64) < around {
            let st = &streams[all.s[k as usize] as usize];
            if src.is_none_or(|w| st.src(all.i[k as usize] as usize) == w) {
                out.push(k as usize);
            }
            k += step;
        }
        if step == -1 {
            out.reverse();
        }
        out
    };
    let read = |ks: Vec<usize>| -> Vec<Entry> {
        ks.into_iter().flat_map(|k| streams[all.s[k] as usize].entries(&[all.i[k] as usize])).flatten().collect()
    };
    (read(pick(first as i64 - 1, -1)), read(pick(last as i64 + 1, 1)))
}

/// Errors and warnings from `from` on, every source, oldest first: what the issue grouping reads.
pub fn read_problems(home: &Path, from: f64) -> Vec<Entry> {
    let streams = open_streams(home, from);
    let all = merge(&streams);
    let mut per_stream: Vec<(u32, Vec<usize>)> = vec![];
    for k in 0..all.n() {
        let st = &streams[all.s[k] as usize];
        let i = all.i[k] as usize;
        if st.lv(i) < LV_WARN {
            continue;
        }
        match per_stream.iter_mut().find(|(s, _)| *s == all.s[k]) {
            Some((_, is)) => is.push(i),
            None => per_stream.push((all.s[k], vec![i])),
        }
    }
    let mut out: Vec<Entry> = vec![];
    for (s, is) in per_stream {
        out.extend(streams[s as usize].entries(&is).into_iter().flatten());
    }
    out.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// When PPM started again since `from`, from the supervisor's own lines.
pub fn restart_times(home: &Path, from: f64) -> Vec<f64> {
    let live = ppm_log_path(home);
    let mut out = vec![];
    for path in ppm_log_files(home) {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if path != live {
            let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
            if mtime < from {
                continue;
            }
        }
        let Some(f) = index_for(&path, Format::Ppm) else { continue };
        for r in &f.recs[f.lower_bound(from)..] {
            if r.flags & FLAG_RESTART != 0 {
                out.push(r.ts);
            }
        }
    }
    out
}

/// A short helper the routes share: the first `n` UTF-16 units of the search text.
pub fn clip_query(q: &str) -> String {
    js_slice(q, 500)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query_with(q: &str, regex: bool, case_sensitive: bool) -> LogQuery {
        LogQuery {
            src: None,
            levels: [false, true, true, true],
            tags_off: vec![],
            q: q.to_string(),
            regex,
            case_sensitive,
            chat: None,
            range: "all".to_string(),
            from: 0.0,
            before: None,
            reach: None,
            limit: 500.0,
        }
    }

    #[test]
    fn the_review_address_connector_log_is_read_with_the_others_under_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ppm.log"), "[2026-12-09T04:00:00.000Z] [INFO] [server] up\n").unwrap();
        std::fs::write(dir.path().join("cloudflared.log"), "2026-12-09T04:00:01Z INF Registered tunnel connection\n").unwrap();
        std::fs::write(
            dir.path().join("cloudflared-share.log"),
            "2026-12-09T04:00:02Z ERR share connector failed token=abcdef123456\n  at retry\n",
        )
        .unwrap();
        let mut q = query_with("", false, false);
        q.levels = [true, true, true, true];
        let res = query(dir.path(), &q, &|_| HashMap::new(), &Value::Null);
        let entries = res["entries"].as_array().unwrap();
        let share: Vec<&Value> = entries.iter().filter(|e| e["tag"] == "cloudflared-share").collect();
        assert_eq!(share.len(), 1, "{entries:?}");
        assert_eq!((share[0]["src"].as_str(), share[0]["lv"].as_str()), (Some("tunnel"), Some("error")));
        let msg = share[0]["msg"].as_str().unwrap();
        assert!(msg.contains("share connector failed") && !msg.contains("abcdef123456"), "{msg}");
        // Its ids are its own: they never name a record of cloudflared.log.
        let cf = entries.iter().find(|e| e["tag"] == "cloudflared").unwrap();
        assert!(share[0]["id"].as_str().unwrap().starts_with('s') && cf["id"].as_str().unwrap().starts_with('c'));
    }

    #[test]
    fn js_regex_lookahead_and_escaping_match_ts() {
        let Search::On(re) = compile_search(&query_with("spawn(?= failed)", true, false)) else {
            panic!("expected JS lookahead regex to compile");
        };
        assert!(re.find("terminal spawn failed for /usr/bin/zsh").is_some());
        assert!(re.find("terminal spawn succeeded").is_none());

        let Search::On(neg) = compile_search(&query_with("spawn(?! failed)", true, false)) else {
            panic!("expected JS negative lookahead regex to compile");
        };
        assert!(neg.find("terminal spawn failed").is_none());
        assert!(neg.find("terminal spawn ok").is_some());

        assert!(matches!(compile_search(&query_with("(", true, false)), Search::Bad));

        let Search::On(lit) = compile_search(&query_with("a.b", false, false)) else {
            panic!("expected escaped literal to compile");
        };
        assert!(lit.find("a.b").is_some());
        assert!(lit.find("axb").is_none());
    }
}
