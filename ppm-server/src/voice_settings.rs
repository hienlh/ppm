//! `GET`/`PUT /api/speech/voice-settings`: the `voice_message` settings row and the word lists beside it, as the
//! reference's `voice-settings.ts`, `voice-learned-fade.ts`, `voice-vocabulary.ts` and `voice-auto-vocabulary*.ts` keep them.
//! Everything read from the row goes through [`normalize`], because the row is user data that a CLI, an older build or a
//! hand edit may have left in any shape. The recording and learning routes (`/voice-message`, `/voice-learn`) are not here.
use crate::{
    api::{self, Failure},
    notifications, Server,
};
use axum::{
    body::Bytes,
    extract::{RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
};

const ASSISTANT_PROJECT: &str = "__assistant__";
const SURFACES: [&str; 2] = ["composer", "telegram"];
const MAX_LIST_ITEMS: usize = 1_000;
const WHISPER_PROMPT_MAX_CHARS: usize = 600;
const WHISPER_PROMPT_MAX_TOKENS: usize = 200;
pub(crate) const FADE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const GLOBAL_WORDS: usize = 300;
const PROJECT_WORDS: usize = 300;
const LEARNED: usize = 200;
const CANDIDATES: usize = 300;
const BLOCKED: usize = 200;
const WORD_CHARS: usize = 60;
const CANDIDATE_CHATS: usize = 5;
const CHAT_ID_CHARS: usize = 200;
const PROJECT_KEY_CHARS: usize = 200;
const PROJECTS: usize = 1_000;
const MAX_HITS: u64 = 9_999;

pub fn routes() -> Router<Server> {
    // Any other method is a path the reference's router has no handler for: fall through to static/404.
    Router::new().route("/api/speech/voice-settings", get(read).put(write).fallback(crate::static_files::unmatched_req))
}

// ---- what JavaScript calls whitespace, length and a date ------------------------------------------------------------

fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}
fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// Days from 1970-01-01 to a civil date (month and day may overflow their month: February 30 is March 2).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `Date.parse` for the ISO-8601 spellings a stored timestamp has (`toISOString()` and its shorter forms): the epoch
/// milliseconds, or `None` where JavaScript would answer NaN. Legacy spellings ("Jan 1 2025", "1/2/2025") are not read.
pub(crate) fn date_ms(text: &str) -> Option<i64> {
    let t: Vec<char> = text.trim_matches(is_space).chars().collect();
    let mut i = 0;
    let digits = |i: &mut usize, min: usize, max: usize| -> Option<i64> {
        let start = *i;
        while *i < t.len() && *i - start < max && t[*i].is_ascii_digit() {
            *i += 1;
        }
        (*i - start >= min).then(|| t[start..*i].iter().collect::<String>().parse().ok()).flatten()
    };
    let sign = match t.first() {
        Some('+') => Some(1),
        Some('-') => Some(-1),
        _ => None,
    };
    let year = if let Some(s) = sign {
        i = 1;
        let y = digits(&mut i, 6, 6)?;
        if s == -1 && y == 0 {
            return None;
        }
        s * y
    } else {
        digits(&mut i, 4, 4)?
    };
    let (mut month, mut day) = (1, 1);
    if t.get(i) == Some(&'-') {
        i += 1;
        month = digits(&mut i, 1, 2)?;
        if t.get(i) == Some(&'-') {
            i += 1;
            day = digits(&mut i, 1, 2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (mut hour, mut minute, mut second, mut milli) = (0, 0, 0, 0);
    let mut offset = 0;
    if matches!(t.get(i), Some('T' | 't' | ' ')) && i + 1 < t.len() {
        i += 1;
        hour = digits(&mut i, 2, 2)?;
        if t.get(i) != Some(&':') {
            return None;
        }
        i += 1;
        minute = digits(&mut i, 2, 2)?;
        if t.get(i) == Some(&':') {
            i += 1;
            second = digits(&mut i, 2, 2)?;
            if t.get(i) == Some(&'.') {
                i += 1;
                let start = i;
                while i < t.len() && t[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                let text: String = t[start..i].iter().take(3).collect();
                milli = format!("{text:0<3}").parse().ok()?;
            }
        }
        if hour > 24 || minute > 59 || second > 59 || (hour == 24 && (minute, second, milli) != (0, 0, 0)) {
            return None;
        }
    }
    match t.get(i) {
        Some('Z' | 'z') => i += 1,
        Some(c @ ('+' | '-')) => {
            let s = if *c == '-' { -1 } else { 1 };
            i += 1;
            let h = digits(&mut i, 2, 2)?;
            if t.get(i) == Some(&':') {
                i += 1;
            }
            let m = digits(&mut i, 2, 2)?;
            if h > 23 || m > 59 {
                return None;
            }
            offset = s * (h * 60 + m) * 60_000;
        }
        _ => {}
    }
    if i != t.len() {
        return None;
    }
    let ms = days_from_civil(year, month, day) * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1_000 + milli - offset;
    (ms.abs() <= 8_640_000_000_000_000).then_some(ms)
}
fn iso_or_null(v: &Value) -> Option<String> {
    v.as_str().filter(|s| date_ms(s).is_some()).map(str::to_owned)
}

// ---- cleaning the row ---------------------------------------------------------------------------------------------

fn is_obj(v: &Value) -> bool {
    v.is_object()
}
fn hits_of(v: &Value) -> Option<u64> {
    v.as_f64().filter(|n| n.fract() == 0.0 && *n >= 1.0).map(|n| (n.min(MAX_HITS as f64)) as u64)
}

/// One word as stored: whitespace collapsed and trimmed, 1–60 characters.
fn clean_word(raw: &Value) -> Option<String> {
    let s = raw.as_str()?;
    let mut collapsed = String::new();
    let mut in_space = false;
    for c in s.chars() {
        if is_space(c) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(c);
            in_space = false;
        }
    }
    let word = collapsed.trim_matches(is_space).to_owned();
    (1..=WORD_CHARS).contains(&units(&word)).then_some(word)
}

fn clean_word_list(raw: &Value, max: usize) -> Vec<String> {
    let Some(items) = raw.as_array() else { return vec![] };
    let mut seen = HashSet::new();
    let mut out = vec![];
    for item in items {
        let Some(word) = clean_word(item) else { continue };
        if !seen.insert(lower(&word)) {
            continue;
        }
        out.push(word);
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Insertion-ordered map where a repeated key moves to the end, as `delete` then `set` does on a JS `Map`.
struct Ordered<T> {
    keys: Vec<String>,
    items: HashMap<String, T>,
}
impl<T> Ordered<T> {
    fn new() -> Self {
        Self { keys: vec![], items: HashMap::new() }
    }
    fn put(&mut self, key: String, item: T) {
        if self.items.remove(&key).is_some() {
            self.keys.retain(|k| *k != key);
        }
        self.keys.push(key.clone());
        self.items.insert(key, item);
    }
    fn into_values(mut self) -> Vec<T> {
        self.keys.into_iter().filter_map(|k| self.items.remove(&k)).collect()
    }
}

fn last<T>(mut v: Vec<T>, n: usize) -> Vec<T> {
    let cut = v.len().saturating_sub(n);
    v.drain(..cut);
    v
}

fn source_of(item: &Value) -> Option<&'static str> {
    match item["source"].as_str() {
        Some("edit") => Some("edit"),
        Some("cleanup") => Some("cleanup"),
        Some("chat") => Some("chat"),
        _ => None,
    }
}
fn kind_of(item: &Value) -> Option<&'static str> {
    match item["kind"].as_str() {
        Some("term") => Some("term"),
        Some("phrase") => Some("phrase"),
        _ => None,
    }
}

pub(crate) fn clean_learned(raw: &Value) -> Vec<Value> {
    let Some(items) = raw.as_array() else { return vec![] };
    let mut by_word = Ordered::new();
    for item in items.iter().filter(|i| is_obj(i)) {
        let (Some(word), Some(from), Some(at)) = (clean_word(&item["word"]), clean_word(&item["from"]), iso_or_null(&item["at"])) else { continue };
        let mut entry = Map::new();
        entry.insert("word".into(), json!(word));
        entry.insert("from".into(), json!(from));
        entry.insert("at".into(), json!(at));
        if let Some(s) = source_of(item) {
            entry.insert("source".into(), json!(s));
        }
        if let Some(h) = hits_of(&item["hits"]) {
            entry.insert("hits".into(), json!(h));
        }
        if let Some(k) = kind_of(item) {
            entry.insert("kind".into(), json!(k));
        }
        if let Some(l) = iso_or_null(&item["lastUsedAt"]) {
            entry.insert("lastUsedAt".into(), json!(l));
        }
        by_word.put(lower(&word), Value::Object(entry));
    }
    last(by_word.into_values(), LEARNED)
}

pub(crate) fn candidate_key(from: &str, to: &str, chat: bool) -> String {
    format!("{}{}\u{0}{}", if chat { "chat\u{0}" } else { "" }, lower(from), lower(to))
}

pub(crate) fn clean_candidates(raw: &Value) -> Vec<Value> {
    let Some(items) = raw.as_array() else { return vec![] };
    let mut by_pair = Ordered::new();
    for item in items.iter().filter(|i| is_obj(i)) {
        let (Some(from), Some(to), Some(hits), Some(at)) = (clean_word(&item["from"]), clean_word(&item["to"]), hits_of(&item["hits"]), iso_or_null(&item["at"])) else { continue };
        if lower(&from) == lower(&to) {
            continue;
        }
        let chat = item["source"] == "chat";
        let mut entry = Map::new();
        entry.insert("from".into(), json!(from));
        entry.insert("to".into(), json!(to));
        entry.insert("hits".into(), json!(hits));
        entry.insert("at".into(), json!(at));
        if chat {
            entry.insert("source".into(), json!("chat"));
            let mut seen = HashSet::new();
            let chats: Vec<String> = item["chats"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).filter(|c| !c.is_empty() && units(c) <= CHAT_ID_CHARS).map(str::to_owned).filter(|c| seen.insert(c.clone())).collect())
                .unwrap_or_default();
            entry.insert("chats".into(), json!(last(chats, CANDIDATE_CHATS)));
        }
        by_pair.put(candidate_key(&from, &to, chat), Value::Object(entry));
    }
    let mut all = by_pair.into_values();
    all.sort_by(|a, b| a["at"].as_str().cmp(&b["at"].as_str()));
    last(all, CANDIDATES)
}

fn clean_blocked(raw: &Value) -> Vec<Value> {
    let Some(items) = raw.as_array() else { return vec![] };
    let mut by_word = Ordered::new();
    for item in items.iter().filter(|i| is_obj(i)) {
        let Some(word) = clean_word(&item["word"]) else { continue };
        let Some(from) = clean_word(&item["from"]).or_else(|| Some(word.clone())) else { continue };
        let Some(at) = iso_or_null(&item["at"]) else { continue };
        let mut entry = Map::new();
        entry.insert("word".into(), json!(word));
        entry.insert("from".into(), json!(from));
        entry.insert("at".into(), json!(at));
        if let Some(s) = source_of(item) {
            entry.insert("source".into(), json!(s));
        }
        if let Some(h) = hits_of(&item["hits"]) {
            entry.insert("hits".into(), json!(h));
        }
        if let Some(k) = kind_of(item) {
            entry.insert("kind".into(), json!(k));
        }
        let learning = clean_candidates(&item["learning"]);
        if !learning.is_empty() {
            entry.insert("learning".into(), json!(learning));
        }
        by_word.put(lower(&word), Value::Object(entry));
    }
    last(by_word.into_values(), BLOCKED)
}

fn clean_project(value: &Value) -> Value {
    let mut out = Map::new();
    out.insert("words".into(), json!(clean_word_list(&value["words"], PROJECT_WORDS)));
    out.insert("learned".into(), json!(clean_learned(&value["learned"])));
    let candidates = clean_candidates(&value["candidates"]);
    if !candidates.is_empty() {
        out.insert("candidates".into(), json!(candidates));
    }
    let blocked = clean_blocked(&value["blocked"]);
    if !blocked.is_empty() {
        out.insert("blocked".into(), json!(blocked));
    }
    Value::Object(out)
}

fn clean_projects(raw: &Value) -> Value {
    let mut out = Map::new();
    let Some(map) = raw.as_object() else { return Value::Object(out) };
    let mut count = 0;
    for (name, value) in map {
        if name.trim_matches(is_space).is_empty() || name == "__proto__" || units(name) > PROJECT_KEY_CHARS || !is_obj(value) {
            continue;
        }
        out.insert(name.clone(), clean_project(value));
        count += 1;
        if count >= PROJECTS {
            break;
        }
    }
    Value::Object(out)
}

fn clean_fix(raw: &Value) -> Value {
    let mut out = Map::new();
    for surface in SURFACES {
        let v = &raw[surface];
        out.insert(surface.into(), if v == "haiku" { json!("haiku") } else { json!("hints") });
    }
    Value::Object(out)
}

/// A Whisper language setting: `auto` or a two-letter code (TS `isVoiceLanguage`).
pub(crate) fn is_voice_language(v: &str) -> bool {
    v == "auto" || (v.len() == 2 && v.bytes().all(|b| b.is_ascii_lowercase()))
}

/// The stored row in a shape every reader can trust; anything missing takes its default.
pub(crate) fn normalize(raw: &Value) -> Value {
    let empty = Value::Object(Map::new());
    let v = if is_obj(raw) { raw } else { &empty };
    let mut c = Map::new();
    c.insert("review_before_send".into(), json!(v["review_before_send"] != false));
    c.insert("transcript_fix".into(), clean_fix(&v["transcript_fix"]));
    for key in ["learn_auto_vocabulary", "learn_from_cleanup", "learn_from_chat", "weekly_summary", "vietnamese_fixes"] {
        c.insert(key.into(), json!(v[key] != false));
    }
    c.insert("words".into(), json!(clean_word_list(&v["words"], GLOBAL_WORDS)));
    c.insert("projects".into(), clean_projects(&v["projects"]));
    // What Whisper listens for. A row saved before the setting existed always sent `vi` and keeps it; with no row at
    // all (a new install, TS `DEFAULT_CONFIG`) it starts on `auto`.
    let language = match v["language"].as_str().filter(|l| is_voice_language(l)) {
        Some(l) => l,
        None if is_obj(raw) => "vi",
        None => "auto",
    };
    c.insert("language".into(), json!(language));
    if let Some(b) = v["enabled"].as_bool() {
        c.insert("enabled".into(), json!(b));
    }
    if let Some(b) = v["self_learning"].as_bool() {
        c.insert("self_learning".into(), json!(b));
    }
    Value::Object(c)
}

pub(crate) fn read_config(db: &Connection) -> Value {
    normalize(&notifications::read(db, "voice_message").unwrap_or(Value::Null))
}

pub(crate) fn project_words(config: &Value, project: &str) -> Value {
    config["projects"].as_object().and_then(|m| m.get(project)).cloned().unwrap_or_else(|| json!({"words": [], "learned": []}))
}
fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}

// ---- fading ---------------------------------------------------------------------------------------------------------

pub(crate) fn self_learning_on(config: &Value) -> bool {
    config["enabled"] == true && config["self_learning"] == true
}

/// Every word the user gave or PPM learned for `project`: its own, what it learned, then everyone's (`vocabularyOf`).
pub(crate) fn vocabulary_of(config: &Value, project: &str) -> Vec<String> {
    let own = project_words(config, project);
    let mut out = Vec::new();
    for w in list(&own, "words").iter().filter_map(Value::as_str) {
        out.push(w.to_owned());
    }
    for l in list(&own, "learned") {
        if let Some(w) = l["word"].as_str() {
            out.push(w.to_owned());
        }
    }
    for w in list(config, "words").iter().filter_map(Value::as_str) {
        out.push(w.to_owned());
    }
    out
}

pub(crate) fn self_taught(l: &Value) -> bool {
    matches!(l["source"].as_str(), Some("cleanup" | "chat"))
}
pub(crate) fn is_faded(l: &Value, now_ms: i64) -> bool {
    if !self_taught(l) {
        return false;
    }
    let at = l["lastUsedAt"].as_str().or(l["at"].as_str()).unwrap_or("");
    date_ms(at).is_some_and(|last| now_ms - last > FADE_MS)
}

// ---- the patch ----------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Patch {
    switches: Vec<(&'static str, bool)>,
    cleanup: Option<bool>,
    fix: Vec<(&'static str, &'static str)>,
    words: Option<Vec<String>>,
    language: Option<String>,
    project: Option<String>,
    project_words: Option<Vec<String>>,
    remove_learned: Option<Vec<String>>,
    restore_blocked: Option<Vec<String>>,
    skip_learning: Option<Vec<String>>,
}

fn is_string_list(v: &Value) -> Option<Vec<String>> {
    let a = v.as_array().filter(|a| a.len() <= MAX_LIST_ITEMS)?;
    a.iter().map(|x| x.as_str().map(str::to_owned)).collect()
}

pub(crate) fn project_known(db: &Connection, project: &str) -> bool {
    project == ASSISTANT_PROJECT || db.query_row("SELECT 1 FROM projects WHERE name=?1", [project], |_| Ok(())).optional().ok().flatten().is_some()
}

/// The patch a PUT body asks for, or an error message.
fn parse_patch(db: &Connection, body: &Value) -> Result<Patch, String> {
    let Some(b) = body.as_object() else { return Err("Expected a JSON object".into()) };
    let mut patch = Patch::default();
    for (key, stored) in [
        ("enabled", "enabled"),
        ("reviewBeforeSend", "review_before_send"),
        ("cleanupEnabled", ""),
        ("selfLearning", "self_learning"),
        ("learnAutoVocabulary", "learn_auto_vocabulary"),
        ("learnFromCleanup", "learn_from_cleanup"),
        ("learnFromChat", "learn_from_chat"),
        ("weeklySummary", "weekly_summary"),
        ("vietnameseFixes", "vietnamese_fixes"),
    ] {
        let Some(value) = b.get(key) else { continue };
        let Some(on) = value.as_bool() else { return Err(format!("{key} must be true or false")) };
        if key == "cleanupEnabled" {
            patch.cleanup = Some(on);
        } else {
            patch.switches.push((stored, on));
        }
    }
    if let Some(fix) = b.get("transcriptFix") {
        let Some(map) = fix.as_object() else { return Err("transcriptFix must be an object".into()) };
        for (surface, value) in map {
            let Some(s) = SURFACES.iter().find(|s| *s == surface) else { return Err(format!("Unknown surface \"{surface}\"")) };
            let choice = match value.as_str() {
                Some("haiku") => "haiku",
                Some("hints") => "hints",
                _ => return Err("transcriptFix values must be \"haiku\" or \"hints\"".into()),
            };
            patch.fix.push((s, choice));
        }
    }
    if let Some(value) = b.get("language") {
        match value.as_str().filter(|l| is_voice_language(l)) {
            Some(l) => patch.language = Some(l.to_owned()),
            None => return Err("language must be \"auto\" or a two-letter code".into()),
        }
    }
    for key in ["words", "projectWords", "removeLearned", "restoreBlocked", "skipLearning"] {
        let Some(value) = b.get(key) else { continue };
        let Some(items) = is_string_list(value) else { return Err(format!("{key} must be a list of at most {MAX_LIST_ITEMS} strings")) };
        match key {
            "words" => patch.words = Some(items),
            "projectWords" => patch.project_words = Some(items),
            "removeLearned" => patch.remove_learned = Some(items),
            "restoreBlocked" => patch.restore_blocked = Some(items),
            _ => patch.skip_learning = Some(items),
        }
    }
    if let Some(p) = b.get("project") {
        match p.as_str().filter(|p| project_known(db, p)) {
            Some(p) => patch.project = Some(p.to_owned()),
            None => return Err("Unknown project".into()),
        }
    }
    let needs = patch.project_words.is_some() || patch.remove_learned.is_some() || patch.restore_blocked.is_some() || patch.skip_learning.is_some();
    if needs && patch.project.is_none() {
        return Err("project is required with projectWords, removeLearned, restoreBlocked or skipLearning".into());
    }
    Ok(patch)
}

fn word_set(items: &Option<Vec<String>>) -> HashSet<String> {
    items.iter().flatten().map(|w| lower(w.trim_matches(is_space))).collect()
}

/// The undone entries for words the user said not to learn while they were still being counted: one per word, keeping
/// every candidate so Restore can put the count back as it was.
fn skipped_words(candidates: &[Value], skip: &HashSet<String>, at: &str) -> Vec<Value> {
    // A `Map` keeps a key where it was first set, however often it is set again.
    let mut groups: Vec<(String, Vec<Value>)> = vec![];
    for c in candidates {
        let key = lower(c["to"].as_str().unwrap_or(""));
        if skip.contains(&key) {
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, group)) => group.push(c.clone()),
                None => groups.push((key, vec![c.clone()])),
            }
        }
    }
    groups
        .into_iter()
        .map(|(_, group)| {
            let newest = group.iter().fold(&group[0], |a, b| if b["at"].as_str() > a["at"].as_str() { b } else { a });
            let hits = group.iter().filter_map(|c| c["hits"].as_u64()).max().unwrap_or(1);
            json!({"word": newest["to"], "from": newest["from"], "at": at, "source": if newest["source"] == "chat" { "chat" } else { "cleanup" }, "hits": hits, "learning": group})
        })
        .collect()
}

fn apply(config: &mut Value, patch: &Patch, now: &str) {
    for (key, on) in &patch.switches {
        config[*key] = json!(on);
    }
    if let Some(on) = patch.cleanup {
        let fix = if on { "haiku" } else { "hints" };
        config["transcript_fix"] = json!({"composer": fix, "telegram": fix});
    }
    for (surface, choice) in &patch.fix {
        config["transcript_fix"][*surface] = json!(choice);
    }
    if let Some(words) = &patch.words {
        config["words"] = json!(clean_word_list(&json!(words), GLOBAL_WORDS));
    }
    if let Some(language) = &patch.language {
        config["language"] = json!(language);
    }
    let Some(project) = &patch.project else { return };
    if patch.project_words.is_none() && patch.remove_learned.is_none() && patch.restore_blocked.is_none() && patch.skip_learning.is_none() {
        return;
    }
    let own = project_words(config, project);
    let words = match &patch.project_words {
        Some(w) => clean_word_list(&json!(w), PROJECT_WORDS),
        None => own["words"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(),
    };
    let (drop, skip, restore) = (word_set(&patch.remove_learned), word_set(&patch.skip_learning), word_set(&patch.restore_blocked));
    let word_of = |v: &Value, key: &str| lower(v[key].as_str().unwrap_or(""));
    let undone: Vec<&Value> = list(&own, "learned").iter().filter(|l| drop.contains(&word_of(l, "word"))).collect();
    let mut blocked: Vec<Value> = list(&own, "blocked").iter().filter(|b| !restore.contains(&word_of(b, "word"))).cloned().collect();
    blocked.extend(undone.iter().map(|l| {
        let mut entry = (*l).clone();
        entry["at"] = json!(now);
        entry
    }));
    blocked.extend(skipped_words(list(&own, "candidates"), &skip, now));
    let restoring: Vec<&Value> = list(&own, "blocked").iter().filter(|b| restore.contains(&word_of(b, "word"))).collect();
    let mut learned: Vec<Value> = list(&own, "learned").iter().filter(|l| !drop.contains(&word_of(l, "word"))).cloned().collect();
    learned.extend(restoring.iter().filter(|b| list(b, "learning").is_empty()).map(|b| {
        let mut entry = (*b).clone();
        entry.as_object_mut().map(|o| o.remove("learning"));
        entry["at"] = json!(now);
        entry
    }));
    let mut candidates: Vec<Value> = list(&own, "candidates").iter().filter(|c| !drop.contains(&word_of(c, "to")) && !skip.contains(&word_of(c, "to"))).cloned().collect();
    candidates.extend(restoring.iter().flat_map(|b| list(b, "learning").to_vec()));
    let mut entry = if is_obj(&own) { own.clone() } else { json!({}) };
    entry["words"] = json!(words);
    entry["learned"] = json!(learned);
    entry["candidates"] = json!(candidates);
    entry["blocked"] = json!(blocked);
    if !config["projects"].is_object() {
        config["projects"] = json!({});
    }
    config["projects"][project.as_str()] = entry;
}

// ---- the picked-up words ----------------------------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct Ranked {
    pub(crate) term: String,
    pub(crate) strong: bool,
}

const STOPWORDS: &str = "a an and are as at be but by can do does for from has have how if in into is it its
 no not of off on or our out so than that the then this to up was we what when where which who why will with
 you your all any add adds added new old one two more most less some via use used uses using make makes get gets
 set sets show shows read reads run runs keep keeps open opens fix fixes fixed only also just after before again
 still here there now each every same other others own way ways yes don't can't it's let lets per about over
 under between without while onto them they their there's what's should could would must may might need needs
 needed want wants first last next back time times day days week weeks year item items thing things work works
 done ready start started stop stopped page pages list lists text file files user users chat chats task tasks
 note notes step steps test tests check checks change changes waiting deployed release support settings
 production proposal review update updates";

static STOP: LazyLock<HashSet<&'static str>> = LazyLock::new(|| STOPWORDS.split_whitespace().collect());

fn is_vietnamese_letter(c: char) -> bool {
    ('à'..='ỹ').contains(&c) || ('À'..='Ỹ').contains(&c) || c == 'đ'
}
fn has_vietnamese(s: &str) -> bool {
    s.chars().any(is_vietnamese_letter)
}

/// `^[A-Za-z][\w.-]*\/\d+$|^[A-Z][A-Z0-9]+-\d+$`
fn is_task_code(t: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if let Some((head, tail)) = t.rsplit_once('/') {
        let mut chars = head.chars();
        if chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && chars.all(|c| word(c) || c == '.' || c == '-') && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    if let Some((head, tail)) = t.rsplit_once('-') {
        let mut chars = head.chars();
        if chars.next().is_some_and(|c| c.is_ascii_uppercase()) && head.chars().count() >= 2 && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn trim_edges(raw: &str) -> &str {
    let t = raw.trim_start_matches(|c: char| is_space(c) || "\"'`([{<*_~".contains(c));
    t.trim_end_matches(|c: char| is_space(c) || "\"'`)]}>*_~.,:;!?…".contains(c))
}

pub(crate) fn term_of(raw: &str) -> Option<Ranked> {
    let token = trim_edges(raw);
    let n = units(token);
    if !(2..=30).contains(&n) {
        return None;
    }
    if is_task_code(token) {
        return Some(Ranked { term: token.into(), strong: true });
    }
    if token.contains('/') || token.chars().any(|c| "\\@#$%^&=|<>{}()[]".contains(c)) {
        return None;
    }
    if !token.chars().any(char::is_alphabetic) || has_vietnamese(token) {
        return None;
    }
    let mut chars = token.chars();
    let first = chars.next()?;
    if !(first.is_alphanumeric()) || !chars.all(|c| c.is_alphanumeric() || ".+_'-".contains(c)) {
        return None;
    }
    if STOP.contains(lower(token).as_str()) {
        return None;
    }
    let tail: Vec<char> = token.chars().skip(1).collect();
    let inner: &[char] = if tail.is_empty() { &[] } else { &tail[..tail.len() - 1] };
    if tail.iter().any(|c| c.is_uppercase()) || token.chars().any(|c| c.is_ascii_digit()) || inner.iter().any(|c| ".+_-".contains(*c)) {
        return Some(Ranked { term: token.into(), strong: true });
    }
    (n >= 4).then(|| Ranked { term: token.into(), strong: false })
}

fn terms_in_text(text: &str) -> Vec<Ranked> {
    let vietnamese = has_vietnamese(text);
    let separators = |c: char| is_space(c) || ",;:!?…\"“”()[]{}<>|".contains(c);
    text.split(separators).filter_map(term_of).filter(|t| t.strong || !vietnamese).collect()
}

struct Sources {
    project_names: Vec<String>,
    task_codes: Vec<String>,
    task_titles: Vec<String>,
    chat_titles: Vec<String>,
    instruction_terms: Vec<String>,
    notes: Vec<String>,
}

fn instruction_terms(markdown: &str) -> Vec<String> {
    let mut out = vec![];
    let mut fenced = false;
    for line in markdown.split('\n') {
        if line.trim_start_matches(is_space).starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(|c: char| is_space(c) && c != '\n') {
            let text = line[hashes..].trim_matches(is_space).trim_end_matches('#').trim_end_matches(is_space).replace('`', "");
            if !text.is_empty() {
                out.extend(terms_in_text(&text).into_iter().map(|t| t.term));
            }
        }
        // /`([^`\n]{1,40})`/g: from each backtick, one to forty others, then the closing one.
        let chars: Vec<char> = line.chars().collect();
        let mut p = 0;
        while p < chars.len() {
            if chars[p] == '`' {
                let mut q = p + 1;
                while q < chars.len() && chars[q] != '`' && q - p - 1 < 40 {
                    q += 1;
                }
                if q > p + 1 && q < chars.len() && chars[q] == '`' {
                    let inside: String = chars[p + 1..q].iter().collect();
                    if let Some(t) = term_of(&inside) {
                        out.push(t.term);
                    }
                    p = q + 1;
                    continue;
                }
            }
            p += 1;
        }
    }
    out
}

fn rank(sources: &Sources) -> Vec<Ranked> {
    struct Entry {
        score: f64,
        order: usize,
        strong: bool,
        spellings: Vec<(String, f64)>,
    }
    let mut scores: HashMap<String, Entry> = HashMap::new();
    let mut order = 0;
    let mut add = |found: Option<Ranked>, weight: f64| {
        let Some(found) = found else { return };
        let entry = scores.entry(lower(&found.term)).or_insert_with(|| {
            order += 1;
            Entry { score: 0.0, order: order - 1, strong: false, spellings: vec![] }
        });
        let w = if found.strong { weight } else { weight * 0.5 };
        entry.score += w;
        entry.strong |= found.strong;
        match entry.spellings.iter_mut().find(|(s, _)| *s == found.term) {
            Some((_, total)) => *total += w,
            None => entry.spellings.push((found.term, w)),
        }
    };
    for name in &sources.project_names {
        let whole = name.split(is_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        if !whole.is_empty() && units(&whole) <= 30 && !has_vietnamese(&whole) {
            add(Some(Ranked { term: whole, strong: true }), 20.0);
        }
    }
    for code in sources.task_codes.iter().take(8) {
        if is_task_code(code) {
            add(Some(Ranked { term: code.clone(), strong: true }), 6.0);
        }
    }
    for title in &sources.task_titles {
        terms_in_text(title).into_iter().for_each(|t| add(Some(t), 3.0));
    }
    for title in &sources.chat_titles {
        terms_in_text(title).into_iter().for_each(|t| add(Some(t), 2.0));
    }
    for term in &sources.instruction_terms {
        add(term_of(term), 1.0);
    }
    for note in &sources.notes {
        terms_in_text(note).into_iter().for_each(|t| add(Some(t), 1.0));
    }
    let mut all: Vec<Entry> = scores.into_values().collect();
    all.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then(a.order.cmp(&b.order)));
    all.into_iter()
        .take(150)
        .map(|mut e| {
            // The spelling seen with the most weight; a tie keeps the one seen first.
            let mut best = 0;
            for (i, (_, w)) in e.spellings.iter().enumerate() {
                if *w > e.spellings[best].1 {
                    best = i;
                }
            }
            Ranked { term: e.spellings.swap_remove(best).0, strong: e.strong }
        })
        .collect()
}

const RECENT_MS: i64 = 14 * 24 * 60 * 60 * 1000;

fn read_sources(s: &Server, db: &Connection, project: &str, now: i64) -> Sources {
    let assistant = project == ASSISTANT_PROJECT;
    let mut projects: Vec<(String, String)> = db
        .prepare("SELECT name,path FROM projects ORDER BY sort_order,rowid")
        .and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .unwrap_or_default();
    projects.retain(|(name, _)| name != ASSISTANT_PROJECT && (assistant || name == project));
    let keys: Vec<(String, String)> = projects.iter().map(|(name, path)| (crate::basic::resolve(path).to_string_lossy().into_owned(), name.clone())).collect();
    let mut codes = vec![];
    let mut titles = vec![];
    if !keys.is_empty() {
        let marks = keys.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT project_key, number, title FROM tasks WHERE deleted_at IS NULL AND updated_at >= ?1 AND project_key IN ({marks}) ORDER BY updated_at DESC LIMIT 60");
        let mut params: Vec<rusqlite::types::Value> = vec![(now - RECENT_MS).into()];
        params.extend(keys.iter().map(|(k, _)| rusqlite::types::Value::from(k.clone())));
        let names: HashMap<&str, &str> = keys.iter().map(|(k, n)| (k.as_str(), n.as_str())).collect();
        let rows: Vec<(String, i64, String)> = db
            .prepare(&sql)
            .and_then(|mut q| q.query_map(rusqlite::params_from_iter(params), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect())
            .unwrap_or_default();
        for (key, number, title) in rows {
            if let Some(name) = names.get(key.as_str()) {
                if codes.len() < 15 {
                    codes.push(format!("{name}/{number}"));
                }
            }
            titles.push(title);
        }
    }
    let mut chat_titles = vec![];
    if !projects.is_empty() {
        let since = jiff::Timestamp::from_millisecond(now - RECENT_MS).map(|t| format!("{t:.3}")).unwrap_or_default();
        let marks = projects.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT t.title FROM chat_sessions c JOIN session_titles t ON t.session_id=c.id WHERE c.created >= ?1 AND c.project IN ({marks}) ORDER BY c.created DESC LIMIT 80");
        let mut params: Vec<rusqlite::types::Value> = vec![since.into()];
        params.extend(projects.iter().map(|(n, _)| rusqlite::types::Value::from(n.clone())));
        chat_titles = db
            .prepare(&sql)
            .and_then(|mut q| q.query_map(rusqlite::params_from_iter(params), |r| r.get::<_, String>(0))?.collect())
            .unwrap_or_default();
    }
    let instruction_terms = projects
        .iter()
        .flat_map(|(_, path)| {
            let mut buf = vec![];
            if let Ok(file) = std::fs::File::open(std::path::Path::new(path).join("CLAUDE.md")) {
                use std::io::Read;
                let _ = file.take(256 * 1024).read_to_end(&mut buf);
            }
            instruction_terms(&String::from_utf8_lossy(&buf))
        })
        .collect();
    let notes = if assistant {
        db.prepare("SELECT text FROM assistant_notes ORDER BY id DESC LIMIT 100")
            .and_then(|mut q| q.query_map([], |r| r.get::<_, String>(0))?.collect())
            .unwrap_or_default()
    } else {
        vec![]
    };
    let _ = s;
    Sources { project_names: projects.into_iter().map(|(n, _)| n).collect(), task_codes: codes, task_titles: titles, chat_titles, instruction_terms, notes }
}

/// Picked-up words are rebuilt at most once a day: tasks and chats change by the day, not by the minute.
static AUTO_CACHE: LazyLock<Mutex<HashMap<String, (i64, Vec<Ranked>)>>> = LazyLock::new(Mutex::default);
const AUTO_TTL_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn auto_vocabulary(s: &Server, db: &Connection, project: &str, now: i64) -> Vec<Ranked> {
    if let Some((at, words)) = AUTO_CACHE.lock().unwrap().get(project) {
        if now - at < AUTO_TTL_MS {
            return words.clone();
        }
    }
    let words = rank(&read_sources(s, db, project, now));
    AUTO_CACHE.lock().unwrap().insert(project.to_owned(), (now, words.clone()));
    words
}

fn clear_auto_cache() {
    AUTO_CACHE.lock().unwrap().clear();
}

// ---- the word list Whisper is given -----------------------------------------------------------------------------------

fn by_use(a: &&Value, b: &&Value) -> std::cmp::Ordering {
    let hits = |v: &Value| v["hits"].as_i64().unwrap_or(1);
    hits(b).cmp(&hits(a)).then_with(|| b["at"].as_str().cmp(&a["at"].as_str()))
}
fn dedupe(words: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    words.into_iter().filter(|w| seen.insert(lower(w))).collect()
}
fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

const WHISPER_MAX_CODES: usize = 10;
const MAX_CORRECTIONS: usize = 40;

pub(crate) struct ComposedWords {
    pub(crate) whisper: Vec<String>,
    pub(crate) cleanup: Vec<String>,
    pub(crate) corrections: Vec<(String, String)>,
    pub(crate) known: HashSet<String>,
}

pub(crate) fn compose_voice_words(
    config: &Value,
    project: &str,
    self_learning: bool,
    auto: &[Ranked],
    now: i64,
) -> ComposedWords {
    let own = project_words(config, project);
    let fresh: Vec<&Value> = list(&own, "learned").iter().filter(|l| !is_faded(l, now)).collect();
    let mut learned: Vec<&Value> = fresh.iter().copied().filter(|l| self_learning || !self_taught(l)).collect();
    learned.sort_by(by_use);
    let learned_terms: Vec<String> = learned
        .iter()
        .filter(|l| l["kind"] != "phrase")
        .map(|l| l["word"].as_str().unwrap_or("").to_owned())
        .collect();
    let learned_all: Vec<String> = learned
        .iter()
        .map(|l| l["word"].as_str().unwrap_or("").to_owned())
        .collect();
    let others: Vec<String> = if self_learning && project == ASSISTANT_PROJECT {
        let mut all: Vec<&Value> = config["projects"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.as_str() != project)
            .flat_map(|(_, p)| list(p, "learned"))
            .filter(|l| !is_faded(l, now))
            .collect();
        all.sort_by(by_use);
        all.iter()
            .filter(|l| l["kind"] != "phrase")
            .map(|l| l["word"].as_str().unwrap_or("").to_owned())
            .collect()
    } else {
        vec![]
    };
    let auto_active: &[Ranked] = if self_learning { auto } else { &[] };
    let mut codes = 0;
    let for_whisper: Vec<String> = auto_active
        .iter()
        .filter(|t| {
            t.strong
                && (!is_task_code(&t.term) || {
                    codes += 1;
                    codes <= WHISPER_MAX_CODES
                })
        })
        .map(|t| t.term.clone())
        .collect();
    let auto_all: Vec<String> = auto_active.iter().map(|t| t.term.clone()).collect();
    let own_words = strings(&own["words"]);
    let global_words = strings(&config["words"]);

    let whisper = dedupe([own_words.clone(), learned_terms.clone(), global_words.clone(), others.clone(), for_whisper].concat());
    let cleanup = dedupe([
        own_words.clone(),
        if self_learning { learned_terms } else { learned_all },
        global_words.clone(),
        others,
        auto_all.clone(),
    ].concat());
    let corrections = if self_learning {
        let mut newest = fresh;
        newest.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
        newest
            .into_iter()
            .take(MAX_CORRECTIONS)
            .filter_map(|l| {
                let heard = l["from"].as_str()?.to_owned();
                let meant = l["word"].as_str()?.to_owned();
                Some((heard, meant))
            })
            .collect()
    } else {
        vec![]
    };
    let known: HashSet<String> = own_words
        .iter()
        .chain(global_words.iter())
        .chain(auto_all.iter())
        .map(|w| lower(w))
        .collect();
    ComposedWords { whisper, cleanup, corrections, known }
}

pub(crate) fn whisper_words(config: &Value, project: &str, self_learning: bool, auto: &[Ranked], now: i64) -> Vec<String> {
    compose_voice_words(config, project, self_learning, auto, now).whisper
}

fn estimate_tokens(word: &str) -> usize {
    let (mut ascii, mut other) = (0usize, 0usize);
    for ch in word.chars() {
        if (ch as u32) < 128 {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    ascii.div_ceil(3) + other * 2 + 1
}

/// The words Whisper's prompt keeps, in order: each once, until the character or token budget is spent.
pub(crate) fn prompt_words(words: &[String]) -> Vec<String> {
    let (mut seen, mut kept) = (HashSet::new(), vec![]);
    let (mut length, mut tokens) = (0, 0);
    for raw in words {
        let word = raw.split(is_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
        if word.is_empty() || seen.contains(&lower(&word)) {
            continue;
        }
        let added = (if kept.is_empty() { 0 } else { 2 }) + units(&word);
        let added_tokens = estimate_tokens(&word);
        if length + added > WHISPER_PROMPT_MAX_CHARS || tokens + added_tokens > WHISPER_PROMPT_MAX_TOKENS {
            break;
        }
        seen.insert(lower(&word));
        kept.push(word);
        length += added;
        tokens += added_tokens;
    }
    kept
}

// ---- the view ---------------------------------------------------------------------------------------------------------

fn view(s: &Server, db: &Connection, project: Option<&str>) -> Value {
    let now = jiff::Timestamp::now().as_millisecond();
    let config = read_config(db);
    let own = project.map(|p| project_words(&config, p)).unwrap_or_else(|| json!({"words": [], "learned": []}));
    let self_learning = config["enabled"] == true && config["self_learning"] == true;
    let known = project.is_some_and(|p| project_known(db, p));
    let auto: Vec<Ranked> = match project {
        Some(p) if known && self_learning && config["learn_auto_vocabulary"] != false => auto_vocabulary(s, db, p, now),
        _ => vec![],
    };
    let mut learning: Vec<&Value> = list(&own, "candidates").iter().collect();
    learning.sort_by(|a, b| b["at"].as_str().cmp(&a["at"].as_str()));
    let prompt = match project {
        Some(p) => {
            let typed: HashSet<String> = strings(&own["words"]).into_iter().chain(strings(&config["words"])).map(|w| lower(&w)).collect();
            let picked: HashSet<String> = auto.iter().map(|t| lower(&t.term)).collect();
            prompt_words(&whisper_words(&config, p, self_learning, &auto, now))
                .into_iter()
                .map(|word| {
                    let key = lower(&word);
                    let source = if typed.contains(&key) {
                        "typed"
                    } else if picked.contains(&key) && !list(&own, "learned").iter().any(|l| lower(l["word"].as_str().unwrap_or("")) == key) {
                        "picked"
                    } else {
                        "learned"
                    };
                    json!({"word": word, "source": source})
                })
                .collect()
        }
        None => vec![],
    };
    json!({
        "enabled": config["enabled"] == true,
        "reviewBeforeSend": config["review_before_send"],
        "transcriptFix": config["transcript_fix"],
        "cleanupEnabled": SURFACES.iter().all(|s| config["transcript_fix"][*s] == "haiku"),
        "selfLearning": config["self_learning"] == true,
        "learnAutoVocabulary": config["learn_auto_vocabulary"],
        "learnFromCleanup": config["learn_from_cleanup"],
        "learnFromChat": config["learn_from_chat"],
        "weeklySummary": config["weekly_summary"],
        "vietnameseFixes": config["vietnamese_fixes"],
        "language": config["language"],
        "words": config["words"],
        "projectWords": own["words"],
        "projectLearned": list(&own, "learned").iter().filter(|l| !is_faded(l, now)).collect::<Vec<_>>(),
        "projectBlocked": own.get("blocked").cloned().unwrap_or_else(|| json!([])),
        "projectLearning": learning.iter().map(|c| json!({
            "from": c["from"], "to": c["to"], "hits": c["hits"], "at": c["at"],
            "source": c["source"].as_str().unwrap_or("cleanup"),
            "chats": c["chats"].as_array().map(Vec::len).unwrap_or(0),
        })).collect::<Vec<_>>(),
        "whisperPrompt": prompt,
        "whisperPromptMaxChars": WHISPER_PROMPT_MAX_CHARS,
        "whisperReady": crate::speech::voice::whisper_ready(&s.home),
    })
}

// ---- the routes -------------------------------------------------------------------------------------------------------

async fn read(State(s): State<Server>, RawQuery(raw): RawQuery) -> Result<Response, Failure> {
    let project = crate::basic::query_first(raw.as_deref()).get("project").filter(|p| !p.is_empty()).cloned();
    let state = s.clone();
    api::db(s, move |db| Ok(api::ok(view(&state, db, project.as_deref())).into_response())).await
}

async fn write(State(s): State<Server>, body: Bytes) -> Result<Response, Failure> {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let state = s.clone();
    let events = s.events.clone();
    api::db(s, move |db| {
        let patch = match parse_patch(db, &body) {
            Ok(p) => p,
            Err(message) => return Ok((StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": message}))).into_response()),
        };
        let mut config = read_config(db);
        apply(&mut config, &patch, &format!("{:.3}", jiff::Timestamp::now()));
        notifications::write(db, "voice_message", &normalize(&config))?;
        let b = body.as_object();
        if ["learnAutoVocabulary", "selfLearning"].iter().any(|k| b.is_some_and(|o| o.contains_key(*k))) {
            clear_auto_cache();
        }
        if ["enabled", "selfLearning"].iter().any(|k| b.is_some_and(|o| o.contains_key(*k))) && crate::bootstrap::choices::settle_decided_in_settings(db)? {
            let _ = events.send(json!({"type": "feature-intros:changed", "change": "settings"}).to_string());
        }
        Ok(api::ok(view(&state, db, patch.project.as_deref())).into_response())
    })
    .await
}

/// Strict read of the `voice_message` settings row inside a write transaction: propagates SQLite
/// and JSON parse errors instead of silently defaulting to an empty object and overwriting user data.
pub(crate) fn read_config_strict(tx: &Connection) -> Result<Value, String> {
    let raw: Option<String> = tx
        .query_row("SELECT value FROM settings WHERE key = 'voice_message'", [], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let parsed = match raw.as_deref() {
        None => Value::Null,
        Some(text) => serde_json::from_str::<Value>(text).map_err(|e| e.to_string())?,
    };
    Ok(normalize(&parsed))
}

/// Turned on from Telegram's "Turn voice messages on" button (`defaultTelegramVoiceDeps.enable`):
/// atomically reads existing `voice_message` settings, writes normalized settings with `enabled: true`,
/// and settles any feature intro that this switch answers inside one `BEGIN IMMEDIATE` transaction;
/// emits `feature-intros:changed` only after commit.
pub(crate) fn enable_from_telegram(s: &Server) -> Result<(), String> {
    let mut db = crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())?;
    if enable_in_db(&mut db)? {
        let _ = s.events.send(json!({"type": "feature-intros:changed", "change": "settings"}).to_string());
    }
    Ok(())
}

fn enable_in_db(db: &mut Connection) -> Result<bool, String> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut config = read_config_strict(&tx)?;
    config["enabled"] = json!(true);
    notifications::write(&tx, "voice_message", &normalize(&config)).map_err(|e| e.to_string())?;
    let settled = crate::bootstrap::choices::settle_decided_in_tx(&tx).map_err(|e| e.1)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(settled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_listens_for_auto_on_a_new_install_and_vi_on_an_old_row() {
        assert_eq!(normalize(&Value::Null)["language"], "auto");
        assert_eq!(normalize(&json!({"words": []}))["language"], "vi");
        assert_eq!(normalize(&json!({"language": "en"}))["language"], "en");
        assert_eq!(normalize(&json!({"language": "english"}))["language"], "vi");
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open_known(dir.path(), None).unwrap();
        assert_eq!(parse_patch(&db, &json!({"language": "de"})).unwrap().language.as_deref(), Some("de"));
        assert_eq!(parse_patch(&db, &json!({"language": "Deutsch"})).err().as_deref(), Some("language must be \"auto\" or a two-letter code"));
        let mut config = normalize(&json!({}));
        apply(&mut config, &parse_patch(&db, &json!({"language": "auto"})).unwrap(), "2026-12-12T00:00:00.000Z");
        assert_eq!(config["language"], "auto");
    }

    #[test]
    fn enable_from_telegram_preserves_existing_settings_and_settles_feature_intros() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open_known(dir.path(), None).unwrap();
        let seed = json!({
            "enabled": false,
            "review_before_send": false,
            "self_learning": false,
            "learn_auto_vocabulary": false,
            "learn_from_chat": false,
            "transcript_fix": { "composer": "haiku", "telegram": "haiku" },
            "words": ["GlobalTerm"],
            "projects": {
                "demo": {
                    "words": ["ProjTerm"],
                    "learned": [{ "word": "Hono", "from": "hồ nô", "at": "2026-12-01T00:00:00.000Z", "source": "edit", "hits": 1 }]
                }
            }
        });
        notifications::write(&db, "voice_message", &seed).unwrap();

        let settled = enable_in_db(&mut db).unwrap();
        assert!(settled, "turning voice on from Telegram settles the voice feature intro");

        let saved = notifications::read(&db, "voice_message").unwrap();
        assert_eq!(saved["enabled"], true);
        assert_eq!(saved["review_before_send"], false);
        assert_eq!(saved["self_learning"], false);
        assert_eq!(saved["learn_auto_vocabulary"], false);
        assert_eq!(saved["learn_from_chat"], false);
        assert_eq!(saved["transcript_fix"], json!({ "composer": "haiku", "telegram": "haiku" }));
        assert_eq!(saved["words"], json!(["GlobalTerm"]));
        assert_eq!(saved["projects"]["demo"]["words"], json!(["ProjTerm"]));
        assert_eq!(saved["projects"]["demo"]["learned"][0]["word"], "Hono");

        let intros = notifications::read(&db, "feature_intros").unwrap();
        assert_eq!(intros["voice-messages-2026-11"]["answer"], "on");
        assert_eq!(intros["voice-messages-2026-11"]["via"], "settings");
    }

    #[test]
    fn enable_from_telegram_rolls_back_voice_config_when_settlement_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open_known(dir.path(), None).unwrap();
        let before_voice = json!({
            "enabled": false,
            "review_before_send": false,
            "words": ["KeepMe"]
        });
        let before_intros = json!({
            "other-intro": { "skips": 1 }
        });
        notifications::write(&db, "voice_message", &before_voice).unwrap();
        notifications::write(&db, "feature_intros", &before_intros).unwrap();

        db.execute_batch(
            "CREATE TRIGGER fail_feature_intros_insert BEFORE INSERT ON settings
             WHEN NEW.key = 'feature_intros'
             BEGIN SELECT RAISE(ABORT, 'forced settlement write failure'); END;
             CREATE TRIGGER fail_feature_intros_update BEFORE UPDATE ON settings
             WHEN NEW.key = 'feature_intros'
             BEGIN SELECT RAISE(ABORT, 'forced settlement write failure'); END;",
        )
        .unwrap();

        let err = enable_in_db(&mut db).unwrap_err();
        assert!(err.contains("forced settlement write failure"), "unexpected err: {err}");

        db.execute_batch("DROP TRIGGER fail_feature_intros_insert; DROP TRIGGER fail_feature_intros_update;")
            .unwrap();

        assert_eq!(notifications::read(&db, "voice_message").unwrap(), before_voice);
        assert_eq!(notifications::read(&db, "feature_intros").unwrap(), before_intros);
    }

    #[test]
    fn enable_from_telegram_refuses_corrupt_voice_config_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = crate::storage::open_known(dir.path(), None).unwrap();
        db.execute("INSERT OR REPLACE INTO settings(key, value) VALUES('voice_message', '{not json')", [])
            .unwrap();

        assert!(enable_in_db(&mut db).is_err());

        let raw: String = db
            .query_row("SELECT value FROM settings WHERE key = 'voice_message'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw, "{not json");
        assert!(notifications::read(&db, "feature_intros").is_none());
    }
}
