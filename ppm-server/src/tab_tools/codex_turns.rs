//! Codex rollouts for the session-history tools (`turn-index-codex.ts`, `turn-boundary-check.ts`, `codex-turn-tracker.ts`,
//! `codex-rollout-items.ts` and the parts of `codex-history.ts` they use, of the pinned reference): which turn each record of a rollout
//! belongs to, the byte ranges that hold each visible turn, a check that a line is still the record the index saw begin there, the
//! owned rollout of a thread, and a rollout read back as the messages a reader renders.
//!
//! Turn boundaries come from `Tracker`, codex's own rules (`ThreadHistoryBuilder`): `task_started` opens an explicit turn, a user
//! message outside one opens an implicit turn, a rollback removes whole turns, and a turn with no real prompt (a manual `/compact`)
//! belongs to the visible turn before it.
use super::turn_view::{Boundary, View, ViewTurn};
use crate::basic::{
    appearance::js_trim,
    turns::{first_line, fingerprint_at, prompt_text_of, strip_shared_context, Stamp},
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::LazyLock,
};

// ---- the turn tracker

struct Open {
    raw: String,
    explicit: bool,
    items: usize,
    saw_compaction: bool,
}

/// Id of a turn codex did not name, stable while the rollout is append-only.
fn implicit_turn_id(line_no: usize) -> String {
    format!("u:L{line_no:07}")
}

#[derive(Default)]
pub(crate) struct Tracker {
    /// Every turn still in the thread, in order, by raw id.
    turns: Vec<String>,
    current: Option<Open>,
}

impl Tracker {
    fn current_id(&self) -> Option<&str> {
        self.current.as_ref().map(|c| c.raw.as_str())
    }

    /// The open turn, else the newest one: where a tool call outside any turn is shown.
    pub(crate) fn latest_id(&self) -> Option<&str> {
        self.current_id().or_else(|| self.turns.last().map(String::as_str))
    }

    pub(crate) fn task_started(&mut self, raw: &str) {
        self.finish();
        self.open(raw.to_owned(), true);
    }

    /// `task_complete` / `turn_aborted`: closes the open turn when it is the one named.
    pub(crate) fn task_ended(&mut self, raw: Option<&str>) {
        let raw = raw.filter(|r| !r.is_empty());
        if self.current.as_ref().is_some_and(|c| raw.is_none_or(|r| c.raw == r)) {
            self.finish();
        }
    }

    /// A user message on `line_no`; returns the turn it belongs to.
    pub(crate) fn user_message(&mut self, line_no: usize) -> String {
        if self.current.as_ref().is_some_and(|t| !t.explicit && !(t.saw_compaction && t.items == 0)) {
            self.finish();
        }
        self.item(line_no)
    }

    /// An answer; returns its turn. Tool calls are not counted.
    pub(crate) fn item(&mut self, line_no: usize) -> String {
        let turn = self.ensure(line_no);
        turn.items += 1;
        turn.raw.clone()
    }

    pub(crate) fn compacted(&mut self, line_no: usize) -> String {
        let turn = self.ensure(line_no);
        turn.saw_compaction = true;
        turn.raw.clone()
    }

    /// Removes the last `n` turns; returns their raw ids.
    fn rollback(&mut self, n: i64) -> Vec<String> {
        self.finish();
        if n <= 0 {
            return vec![];
        }
        let keep = self.turns.len().saturating_sub(n as usize);
        self.turns.split_off(keep)
    }

    /// `rollback(n)` for any number a rollout may hold: the reference splices from `max(0, length - n)`, which a fraction truncates.
    pub(crate) fn rollback_by(&mut self, n: f64) -> Vec<String> {
        self.finish();
        if n.is_nan() || n <= 0.0 {
            return vec![];
        }
        let start = (self.turns.len() as f64 - n).max(0.0).trunc() as usize;
        self.turns.split_off(start.min(self.turns.len()))
    }

    fn ensure(&mut self, line_no: usize) -> &mut Open {
        if self.current.is_none() {
            self.open(implicit_turn_id(line_no), false);
        }
        self.current.as_mut().unwrap()
    }

    fn open(&mut self, raw: String, explicit: bool) {
        self.turns.push(raw.clone());
        self.current = Some(Open { raw, explicit, items: 0, saw_compaction: false });
    }

    fn finish(&mut self) {
        let Some(turn) = self.current.take() else { return };
        if turn.explicit || turn.items > 0 || turn.saw_compaction {
            return;
        }
        if let Some(at) = self.turns.iter().rposition(|t| *t == turn.raw) {
            self.turns.remove(at);
        }
    }
}

// ---- rollout items

fn text_from(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|c| c["text"].as_str()).collect(),
        _ => String::new(),
    }
}

/// `file:///C:/Users/...` → a path a person recognises.
pub(crate) fn plain_codex_path(cwd: &Value) -> Option<String> {
    let cwd = cwd.as_str().filter(|c| !c.is_empty())?;
    let Some(rest) = cwd.strip_prefix("file://") else { return Some(cwd.to_owned()) };
    let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    let path = path.split(['?', '#']).next().unwrap_or("");
    let Ok(decoded) = percent_encoding::percent_decode_str(path).decode_utf8() else { return Some(cwd.to_owned()) };
    let decoded = decoded.into_owned();
    let drive = decoded.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic) && decoded.starts_with('/') && decoded.as_bytes().get(2) == Some(&b':');
    Some(if drive { decoded[1..].to_owned() } else { decoded })
}

/// What a rollout item contributes to the reconstructed transcript (`RolloutItemMapping`).
enum Mapped {
    User(String),
    Assistant(String),
    Events(Vec<Value>),
    /// A spawned thread: the card of its spawn, or of its completion.
    Subagent { thread_id: String, path: String, done: bool },
    Ignore,
}

fn item_id(item: &Value) -> Value {
    item["id"].as_str().map(|s| json!(s)).unwrap_or(Value::Null)
}

fn with_id(mut event: Value, id: Value) -> Value {
    if !id.is_null() {
        event["toolUseId"] = id;
    }
    event
}

fn is_shell_powershell(command: &Value) -> bool {
    let raw = match command {
        Value::Array(parts) => parts.iter().map(|p| p.as_str().map(str::to_owned).unwrap_or_else(|| p.to_string())).collect::<Vec<_>>().join(" "),
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)powershell|pwsh").unwrap());
    RE.is_match(&raw)
}

fn shell_tool_name(command: &Value) -> &'static str {
    if is_shell_powershell(command) { "PowerShell" } else { "Bash" }
}

/// The command text to show: the unwrapped script of `parsed_cmd`, else the raw command.
fn command_text(item: &Value) -> String {
    let parts: Vec<&str> = item["parsed_cmd"].as_array().into_iter().flatten().filter_map(|e| e["cmd"].as_str()).filter(|c| !js_trim(c).is_empty()).collect();
    if !parts.is_empty() {
        return parts.join("\n");
    }
    match &item["command"] {
        Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// Whether an item's status says it did not succeed: failed, or declined by the user.
fn status_is_error(status: &Value) -> bool {
    let s = if status.is_object() { &status["type"] } else { status };
    s.as_str().is_some_and(|s| s.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("declined"))
}

fn command_events(item: &Value) -> Vec<Value> {
    let id = item_id(item);
    let exit_failed = item["exit_code"].as_f64().is_some_and(|c| c != 0.0);
    let mut input = Map::new();
    input.insert("command".into(), json!(command_text(item)));
    if let Some(cwd) = plain_codex_path(&item["cwd"]) {
        input.insert("cwd".into(), json!(cwd));
    }
    vec![
        with_id(json!({"type":"tool_use","tool":shell_tool_name(&item["command"]),"input":Value::Object(input)}), id.clone()),
        with_id(json!({"type":"tool_result","isError":exit_failed || status_is_error(&item["status"])}), id),
    ]
}

fn mcp_events(item: &Value) -> Vec<Value> {
    let id = item_id(item);
    let input = crate::chat::codex_redact::redact_fields(&json!({"server": item["server"], "tool": item["tool"], "arguments": item["arguments"]}));
    vec![
        with_id(json!({"type":"tool_use","tool":crate::chat::codex_events::mcp_tool_name(item),"input":input}), id.clone()),
        with_id(json!({"type":"tool_result","isError":status_is_error(&item["status"])}), id),
    ]
}

fn image_generation_events(item: &Value) -> Vec<Value> {
    let id = item_id(item);
    vec![
        with_id(
            json!({"type":"tool_use","tool":"ImageGen","input":{"file_path":item["savedPath"],"prompt":item["revisedPrompt"],"transparentBackground":item["transparentBackground"].as_bool().unwrap_or(false)}}),
            id.clone(),
        ),
        with_id(json!({"type":"tool_result","isError":!item["failure"].is_null()}), id),
    ]
}

/// The path and operation of every change of a patch the rollout recorded as `FileChange.changes`: `{ [path]: { type, … } }`.
fn rollout_file_changes(changes: &Value) -> Vec<(String, &'static str)> {
    let Some(map) = changes.as_object() else { return vec![] };
    map.iter()
        .filter(|(path, _)| !path.is_empty())
        .map(|(path, v)| (path.clone(), match v["type"].as_str() { Some("add") => "add", Some("delete") => "delete", _ => "update" }))
        .collect()
}

/// A patch → the Write/Edit tool_use the chat renders: the first file on the card.
fn change_tool_use(path: &str, op: &str, id: Value) -> Value {
    with_id(json!({"type":"tool_use","tool": if op == "add" { "Write" } else { "Edit" },"input":{"file_path":path}}), id)
}

fn file_change_events(item: &Value) -> Vec<Value> {
    let changes = rollout_file_changes(&item["changes"]);
    let Some((path, op)) = changes.first() else { return generic_events(item) };
    let id = item_id(item);
    vec![change_tool_use(path, op, id.clone()), with_id(json!({"type":"tool_result","isError":status_is_error(&item["status"])}), id)]
}

/// Everything the mapping does not know, shown rather than silently dropped.
fn generic_events(item: &Value) -> Vec<Value> {
    let mut rest = item.as_object().cloned().unwrap_or_default();
    rest.shift_remove("result");
    vec![with_id(json!({"type":"tool_use","tool":js_string(&item["type"], "tool"),"input":Value::Object(rest)}), item_id(item))]
}

/// `String(v ?? fallback)`.
fn js_string(v: &Value, fallback: &str) -> String {
    match v {
        Value::Null => fallback.to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// An agent message that asks the user something (`codexAsyncQuestionEvent`).
fn async_question(item: &Value) -> Option<Value> {
    let id = item["id"].as_str()?;
    let questions: Vec<&Value> = item["questions"]
        .as_array()?
        .iter()
        .filter(|q| q.is_object() && q["question"].as_str().or_else(|| q["title"].as_str()).is_some_and(|t| !js_trim(t).is_empty()))
        .collect();
    (!questions.is_empty()).then(|| json!({"type":"tool_use","tool":"RequestUserInput","toolUseId":id,"input":{"questions":questions}}))
}

fn map_item(item: &Value) -> Mapped {
    if !item.is_object() {
        return Mapped::Ignore;
    }
    let kind = item["type"].as_str().unwrap_or("");
    if matches!(kind, "Reasoning" | "DeveloperMessage") {
        return Mapped::Ignore;
    }
    if matches!(kind, "SubAgentActivity" | "subAgentActivity") {
        let named = |a: &str, b: &str| item[a].as_str().filter(|s| !s.is_empty()).or_else(|| item[b].as_str().filter(|s| !s.is_empty())).map(str::to_owned);
        if let Some(thread_id) = named("agent_thread_id", "agentThreadId") {
            let path = named("agent_path", "agentPath").unwrap_or_else(|| "subagent".into());
            let k = item["kind"].as_str().unwrap_or("");
            return Mapped::Subagent { thread_id, path, done: k == "completed" || k == "failed" };
        }
    }
    match kind {
        "UserMessage" => {
            let mut text = strip_shared_context(&text_from(&item["content"]));
            // Native attachments have no text marker: their paths are kept so a reader sees an image-only message.
            let mut paths: Vec<String> = vec![];
            for part in item["content"].as_array().into_iter().flatten() {
                if !matches!(part["type"].as_str(), Some("local_image" | "localImage")) {
                    continue;
                }
                let Some(path) = plain_codex_path(&part["path"]) else { continue };
                if !text.contains(&format!(": {path}]")) && !text.contains(&format!("\n{path}\n")) && !paths.contains(&path) {
                    paths.push(path);
                }
            }
            if !paths.is_empty() {
                let marks = paths.iter().map(|p| format!("[Attached image (contents included in this message): {p}]")).collect::<Vec<_>>().join("\n\n");
                text = if text.is_empty() { marks } else { format!("{marks}\n\n{text}") };
            }
            if text.is_empty() { Mapped::Ignore } else { Mapped::User(text) }
        }
        "AgentMessage" => {
            if let Some(question) = async_question(item) {
                return Mapped::Events(vec![question]);
            }
            let text = text_from(&item["content"]);
            if text.is_empty() { Mapped::Ignore } else { Mapped::Assistant(text) }
        }
        "CommandExecution" => Mapped::Events(command_events(item)),
        "McpToolCall" => Mapped::Events(mcp_events(item)),
        "ImageView" => {
            let path = plain_codex_path(&item["path"]);
            let id = item_id(item);
            Mapped::Events(vec![
                with_id(json!({"type":"tool_use","tool":"Read","input":{"file_path":path}}), id.clone()),
                with_id(json!({"type":"tool_result","isError":false}), id),
            ])
        }
        "FileChange" => Mapped::Events(file_change_events(item)),
        "Extension" if item["kind"].as_str().is_some_and(|k| k.starts_with("image_gen")) => Mapped::Events(image_generation_events(item)),
        _ => Mapped::Events(generic_events(item)),
    }
}

/// The text of a user message record's payload, or `None` when the record is not one.
fn user_text(p: &Value) -> Option<String> {
    match p["type"].as_str()? {
        "user_message" => p["message"].as_str().map(str::to_owned),
        "item_completed" if p["item"]["type"] == "UserMessage" => match map_item(&p["item"]) {
            Mapped::User(text) => Some(text),
            _ => None,
        },
        _ => None,
    }
}

/// JavaScript's `\s`: Unicode white space, with U+FEFF in and U+0085 out.
fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// A session-list label from a rollout's first user prompt (`readRolloutHeader` with a title): the first user message among the first
/// 2,000 event records after `session_meta`, its shared context and blocks removed, white space collapsed, cut to 80 UTF-16 units.
/// `None` when there is none — the caller names the chat then.
/// Most bytes of a rollout's head read to find its first prompt.
const TITLE_READ_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn rollout_title(path: &Path) -> Option<String> {
    // Only the head of the file is read (a line cut by the limit ends the search).
    let mut reader = BufReader::new(std::io::Read::take(File::open(path).ok()?, TITLE_READ_BYTES));
    let mut line = String::new();
    let (mut seen_meta, mut scanned) = (false, 0usize);
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 || !line.ends_with('\n') {
            return None;
        }
        let Ok(rec) = serde_json::from_str::<Value>(&line) else { continue };
        if rec["type"] == "session_meta" && !seen_meta {
            seen_meta = true;
            if rec["payload"]["parent_thread_id"].is_string() {
                return None;
            }
            continue;
        }
        if !seen_meta || rec["type"] != "event_msg" {
            continue;
        }
        scanned += 1;
        if scanned > 2000 {
            return None;
        }
        let Some(text) = user_text(&rec["payload"]) else { continue };
        let after_refs = super::turn_refs::decode_turn_refs(&crate::basic::turns::strip_shared_context(&text)).0;
        let body = crate::speech::voice_hints::decode_voice_hints(&after_refs).0;
        let flat = body.split(|c: char| js_space(c)).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        if flat.is_empty() {
            continue;
        }
        let units: Vec<u16> = flat.encode_utf16().collect();
        return Some(if units.len() > 80 { format!("{}…", String::from_utf16_lossy(&units[..79])) } else { flat });
    }
}

/// An answer, exactly as the history parser counts one.
fn is_answer(p: &Value) -> bool {
    match p["type"].as_str() {
        Some("agent_message") => p["message"].is_string(),
        Some("item_completed") => p["item"]["type"] == "AgentMessage" && matches!(map_item(&p["item"]), Mapped::Assistant(_)),
        _ => false,
    }
}

// ---- the scan

struct Info {
    raw: String,
    start: u64,
    end: Option<u64>,
    started_at: String,
    prompt: Option<String>,
    messages: usize,
    closed: bool,
    compacted: bool,
}

#[derive(Default)]
struct State {
    tracker: Tracker,
    info: HashMap<String, Info>,
    /// Raw ids in the order their turn was entered.
    entered: Vec<String>,
    rolled_back: HashSet<String>,
    /// Non-empty complete lines seen: what an implicit turn id is numbered by.
    line_no: usize,
    /// The turn whose range is still open.
    open_raw: Option<String>,
}

impl State {
    /// Note a turn the tracker just put a record in; a new one starts its range on this line.
    fn enter(&mut self, raw: &str, start: u64, at: &str) -> &mut Info {
        if !self.info.contains_key(raw) {
            if let Some(previous) = self.open_raw.as_ref().and_then(|r| self.info.get_mut(r)) {
                if previous.end.is_none() {
                    previous.end = Some(start);
                }
            }
            self.info.insert(
                raw.to_owned(),
                Info {
                    raw: raw.to_owned(),
                    start,
                    end: None,
                    started_at: at.to_owned(),
                    prompt: None,
                    messages: 0,
                    closed: false,
                    compacted: false,
                },
            );
            self.entered.push(raw.to_owned());
            self.open_raw = Some(raw.to_owned());
        }
        self.info.get_mut(raw).unwrap()
    }

    fn record(&mut self, rec: &Value, start: u64, line_no: usize) {
        let at = rec["timestamp"].as_str().unwrap_or("");
        if rec["type"] == "compacted" {
            let raw = self.tracker.compacted(line_no);
            self.enter(&raw, start, at).compacted = true;
            return;
        }
        if rec["type"] != "event_msg" {
            return;
        }
        let p = &rec["payload"];
        let kind = p["type"].as_str().unwrap_or("");
        if kind == "task_started" && p["turn_id"].is_string() {
            let raw = p["turn_id"].as_str().unwrap();
            self.tracker.task_started(raw);
            self.enter(raw, start, at);
        } else if kind == "task_complete" || kind == "turn_aborted" {
            if let Some(raw) = self.tracker.current_id().map(str::to_owned) {
                if p["turn_id"].as_str().is_none_or(|t| t == raw) {
                    if let Some(info) = self.info.get_mut(&raw) {
                        info.closed = true;
                    }
                }
            }
            self.tracker.task_ended(p["turn_id"].as_str());
        } else if kind == "thread_rolled_back" {
            if let Some(open) = self.open_raw.as_ref().and_then(|r| self.info.get_mut(r)) {
                if open.end.is_none() {
                    open.end = Some(start);
                }
            }
            self.open_raw = None;
            let n = p["num_turns"].as_f64().map(|n| n as i64).unwrap_or(0);
            for raw in self.tracker.rollback(n) {
                self.rolled_back.insert(raw);
            }
        } else if let Some(text) = user_text(p) {
            let raw = self.tracker.user_message(line_no);
            let info = self.enter(&raw, start, at);
            info.messages += 1;
            let prompt = if info.prompt.is_none() { prompt_text_of(&text) } else { None };
            if let Some(prompt) = prompt {
                info.prompt = Some(first_line(&prompt, 200));
                if !at.is_empty() {
                    info.started_at = at.to_owned();
                }
            }
        } else if is_answer(p) {
            let raw = self.tracker.item(line_no);
            self.enter(&raw, start, at).messages += 1;
        }
    }
}

/// The records whose line the scan need not parse at all.
fn skipped(line: &str) -> bool {
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^\{"timestamp":"[^"]*","type":"([a-z_]+)""#).unwrap());
    let head: String = line.chars().take(120).collect();
    HEAD.captures(&head).is_some_and(|c| matches!(&c[1], "response_item" | "turn_context" | "session_meta" | "world_state"))
}

/// A rollout scanned into turns, as a `View` readers check ranges against.
pub(crate) fn scan(path: &Path) -> std::io::Result<View> {
    let (state, offset, stamp) = scan_state(path)?;
    Ok(into_view(state, offset, stamp))
}

/// Every native turn id of a rollout → the visible turn it belongs to (its id and number): a turn with no prompt belongs to the one
/// before it (`stampOf` of the reference's Codex view). What the search index stamps its rows by.
pub(crate) fn turn_stamps(path: &Path) -> std::io::Result<HashMap<String, (String, i64)>> {
    let (state, _, _) = scan_state(path)?;
    let mut out = HashMap::new();
    let mut owner: Option<(String, i64)> = None;
    let mut visible = 0i64;
    for raw in &state.tracker.turns {
        let Some(info) = state.info.get(raw) else { continue };
        if info.prompt.is_some() {
            visible += 1;
            owner = Some((raw.clone(), visible));
        }
        if let Some(own) = &owner {
            out.insert(raw.clone(), own.clone());
        }
    }
    Ok(out)
}

fn scan_state(path: &Path) -> std::io::Result<(State, u64, Stamp)> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let mut stamp = Stamp { size: meta.len(), modified: meta.modified().ok(), fingerprint: String::new() };
    let mut reader = BufReader::new(file);
    let mut state = State::default();
    let mut offset = 0u64;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let start = offset;
        if reader.read_until(b'\n', &mut buf)? == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        offset += buf.len() as u64;
        buf.pop();
        let text = String::from_utf8_lossy(&buf);
        if js_trim(&text).is_empty() {
            continue;
        }
        let line_no = state.line_no;
        state.line_no += 1;
        if skipped(&text) {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<Value>(&text) {
            if rec.is_object() {
                state.record(&rec, start, line_no);
            }
        }
    }
    stamp.fingerprint = fingerprint_at(path, offset).unwrap_or_default();
    Ok((state, offset, stamp))
}

/// The visible turns of a scan: turns with a prompt, each owning the prompt-less ones after it (`codexTurnView`).
fn into_view(state: State, indexed_to: u64, file: Stamp) -> View {
    let mut turns: Vec<ViewTurn> = vec![];
    for raw in &state.tracker.turns {
        let Some(info) = state.info.get(raw) else { continue };
        let range = (info.start, info.end);
        if let Some(prompt) = &info.prompt {
            turns.push(ViewTurn {
                id: raw.clone(),
                started_at: info.started_at.clone(),
                prompt: prompt.clone(),
                messages: info.messages,
                closed: info.closed,
                ranges: vec![range],
            });
        } else if let Some(owner) = turns.last_mut() {
            owner.ranges.push(range);
            owner.messages += info.messages;
            owner.closed = info.closed;
        }
    }
    let starts = state.info.values().map(|i| (i.start, (i.raw.clone(), i.prompt.clone()))).collect();
    View { provider: "codex", turns, rolled_back: state.rolled_back, indexed_to, file, starts, summaries: HashSet::new() }
}

// ---- the boundary check

/// Whether `line`, the one at a recorded offset, is still the record the index saw begin there (`lineOpensBoundary`, Codex): a named
/// turn opens on its `task_started`; an implicit one is recognised by content — the user message whose prompt is its label, or a
/// compaction; a prompt-less implicit turn (only ever a range's far end) opened on whatever the tracker counted first.
pub(crate) fn opens(line: &str, boundary: Option<Boundary>) -> bool {
    let Some(boundary) = boundary else { return false };
    let Ok(rec) = serde_json::from_str::<Value>(line) else { return false };
    if !rec.is_object() {
        return false;
    }
    let p = &rec["payload"];
    let Boundary::Turn { anchor, prompt } = boundary else {
        return rec["type"] == "event_msg" && p["type"] == "thread_rolled_back";
    };
    if !anchor.starts_with("u:L") {
        return rec["type"] == "event_msg" && p["type"] == "task_started" && p["turn_id"] == anchor;
    }
    if rec["type"] == "compacted" {
        return true;
    }
    if rec["type"] != "event_msg" {
        return false;
    }
    let text = user_text(p);
    let Some(prompt) = prompt else { return text.is_some() || is_answer(p) };
    let Some(text) = text else { return false };
    prompt_text_of(&text).is_some_and(|t| first_line(&t, 200) == prompt)
}

// ---- the rollout as messages

fn safe_args(raw: &Value) -> Value {
    match raw {
        Value::Object(_) => raw.clone(),
        Value::String(s) => serde_json::from_str::<Value>(s).ok().filter(Value::is_object).unwrap_or_else(|| json!({})),
        _ => json!({}),
    }
}

fn call_id(p: &Value) -> Value {
    p["call_id"].as_str().map(|s| json!(s)).unwrap_or(Value::Null)
}

/// A rollout `function_call` (Responses format) → a tool_use.
fn fn_call_to_tool_use(p: &Value) -> Value {
    let args = safe_args(&p["arguments"]);
    let command = args["command"].as_str().unwrap_or("");
    if p["name"] == "shell_command" || !command.is_empty() {
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)powershell|pwsh").unwrap());
        let tool = if RE.is_match(command) { "PowerShell" } else { "Bash" };
        return with_id(json!({"type":"tool_use","tool":tool,"input":{"command":command,"cwd":args["workdir"]}}), call_id(p));
    }
    with_id(json!({"type":"tool_use","tool":js_string(&p["name"], "tool"),"input":args}), call_id(p))
}

/// The first change of an `apply_patch` input: its path and whether it adds the file.
fn first_patch_change(input: &str) -> Option<(String, bool)> {
    for line in input.split('\n') {
        let (rest, add) = if let Some(r) = line.strip_prefix("*** Add File: ") {
            (r, true)
        } else if let Some(r) = line.strip_prefix("*** Update File: ").or_else(|| line.strip_prefix("*** Delete File: ")) {
            (r, false)
        } else {
            continue;
        };
        let path = js_trim(rest);
        if !path.is_empty() {
            return Some((path.to_owned(), add));
        }
    }
    None
}

/// A rollout `custom_tool_call` (apply_patch and other custom tools) → a tool_use.
fn custom_tool_call_to_tool_use(p: &Value) -> Value {
    if p["name"] == "apply_patch" {
        if let Some((path, add)) = p["input"].as_str().and_then(first_patch_change) {
            return change_tool_use(&path, if add { "add" } else { "update" }, call_id(p));
        }
    }
    let input = if p["input"].is_null() { json!({}) } else { p["input"].clone() };
    with_id(json!({"type":"tool_use","tool":js_string(&p["name"], "tool"),"input":input}), call_id(p))
}

/// An unknown `*_call` record → a visible tool_use (never dropped).
fn generic_call_to_tool_use(p: &Value) -> Value {
    let tool = if !p["name"].is_null() { js_string(&p["name"], "tool") } else { js_string(&p["type"], "tool") };
    let input = if p["input"].is_null() { safe_args(&p["arguments"]) } else { p["input"].clone() };
    with_id(json!({"type":"tool_use","tool":tool,"input":input}), call_id(p))
}

/// A rollout `function_call_output` / `custom_tool_call_output` → a tool_result.
fn fn_output_to_tool_result(p: &Value) -> Value {
    let output = match &p["output"] {
        Value::String(s) => s.clone(),
        Value::Null => "\"\"".into(),
        other => other.to_string(),
    };
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)exit code:\s*(\d+)").unwrap());
    let failed = RE.captures(&output).is_some_and(|m| &m[1] != "0");
    with_id(json!({"type":"tool_result","isError":failed}), call_id(p))
}

const COMPACTED_MARKER: &str = "(context compacted here)";

struct Parser {
    messages: Vec<Value>,
    tracker: Tracker,
    pending: Vec<Value>,
    /// The message ids (`rollout-N`) handed out so far, counted whether or not a rollback later removes the message.
    next_id: usize,
    /// The timestamp of the record being read.
    ts: String,
}

impl Parser {
    fn take_id(&mut self) -> String {
        self.next_id += 1;
        format!("rollout-{}", self.next_id - 1)
    }
}

impl Parser {
    fn flush_assistant(&mut self, content: &str) {
        if content.is_empty() && self.pending.is_empty() {
            return;
        }
        let id = self.take_id();
        let mut msg = json!({"id":id,"role":"assistant","content":content,"timestamp":self.ts});
        if !self.pending.is_empty() {
            let mut events = std::mem::take(&mut self.pending);
            if !content.is_empty() {
                events.push(json!({"type":"text","content":content}));
            }
            msg["events"] = Value::Array(events);
        }
        if let Some(turn) = self.tracker.latest_id() {
            msg["turnId"] = json!(turn);
        }
        self.pending.clear();
        self.messages.push(msg);
    }

    fn push_user(&mut self, text: &str, line_no: usize) {
        if !self.pending.is_empty() {
            self.flush_assistant("");
        }
        let turn = self.tracker.user_message(line_no);
        let id = self.take_id();
        self.messages.push(json!({"id":id,"role":"user","content":strip_shared_context(text),"timestamp":self.ts,"turnId":turn}));
    }
}

/// A rollout's complete lines → the messages a reader renders, the whole thread rather than the resumable conversation: a compaction
/// leaves one marker where it happened (`parseRolloutJsonl` with `full`, then `collapseCompactions`). Subagent transcripts are not
/// loaded, so a spawned agent is a card with no children. Output text is not kept: a reader shows only what each call was and whether
/// it failed.
pub(crate) fn rollout_messages(lines: &[String]) -> Vec<Value> {
    let lines: Vec<&String> = lines.iter().filter(|l| !js_trim(l).is_empty()).collect();
    let has_item_events = lines.iter().any(|l| l.contains("\"item_completed\""));
    let mut parser = Parser { messages: vec![], tracker: Tracker::default(), pending: vec![], next_id: 0, ts: String::new() };
    for (line_no, line) in lines.iter().enumerate() {
        let Ok(rec) = serde_json::from_str::<Value>(line) else { continue };
        let p = &rec["payload"];
        if let Some(ts) = rec["timestamp"].as_str() {
            parser.ts = ts.to_owned();
        }
        match rec["type"].as_str() {
            Some("event_msg") => match p["type"].as_str() {
                Some("task_started") if p["turn_id"].is_string() => {
                    if !parser.pending.is_empty() {
                        parser.flush_assistant("");
                    }
                    parser.tracker.task_started(p["turn_id"].as_str().unwrap());
                }
                Some("task_complete" | "turn_aborted") => parser.tracker.task_ended(p["turn_id"].as_str()),
                Some("user_message") if p["message"].is_string() => parser.push_user(p["message"].as_str().unwrap(), line_no),
                Some("agent_message") if p["message"].is_string() => {
                    parser.tracker.item(line_no);
                    parser.flush_assistant(p["message"].as_str().unwrap());
                }
                Some("item_completed") => match map_item(&p["item"]) {
                    Mapped::User(text) => parser.push_user(&text, line_no),
                    Mapped::Assistant(text) => {
                        parser.tracker.item(line_no);
                        parser.flush_assistant(&text);
                    }
                    Mapped::Events(events) => parser.pending.extend(events),
                    Mapped::Subagent { thread_id, path, done } => {
                        let id = format!("subagent-{thread_id}");
                        parser.pending.push(if done {
                            json!({"type":"tool_result","output":format!("{path} finished"),"toolUseId":id})
                        } else {
                            json!({"type":"tool_use","tool":"Agent","input":{"description":path},"toolUseId":id})
                        });
                    }
                    Mapped::Ignore => {}
                },
                Some("thread_rolled_back") => {
                    let n = p["num_turns"].as_f64().map(|n| n as i64).unwrap_or(0);
                    if n > 0 {
                        parser.pending.clear();
                        let removed: HashSet<String> = parser.tracker.rollback(n).into_iter().collect();
                        parser.messages.retain(|m| m["turnId"].as_str().is_none_or(|t| !removed.contains(t)));
                    }
                }
                _ => {}
            },
            Some("response_item") => {
                if has_item_events {
                    continue;
                }
                let kind = p["type"].as_str().unwrap_or("");
                let event = match kind {
                    "function_call" => fn_call_to_tool_use(p),
                    "function_call_output" | "custom_tool_call_output" => fn_output_to_tool_result(p),
                    "custom_tool_call" => custom_tool_call_to_tool_use(p),
                    k if k.ends_with("_call_output") => fn_output_to_tool_result(p),
                    k if k.ends_with("_call") => generic_call_to_tool_use(p),
                    _ => continue,
                };
                parser.pending.push(event);
            }
            Some("compacted") => {
                parser.tracker.compacted(line_no);
                if !parser.pending.is_empty() {
                    parser.flush_assistant("");
                }
                let last_is_marker = parser.messages.last().is_some_and(|m| m["synthetic"] == true && m["content"] == COMPACTED_MARKER);
                if !last_is_marker {
                    parser.messages.push(json!({"id":format!("codex-compacted-{line_no}"),"role":"system","content":COMPACTED_MARKER,"timestamp":parser.ts,"synthetic":true}));
                }
            }
            _ => {}
        }
    }
    if !parser.pending.is_empty() {
        parser.flush_assistant("");
    }
    parser.messages
}

// ---- which rollout a session is

fn header_of(path: &Path) -> Option<Value> {
    let mut reader = BufReader::new(std::io::Read::take(File::open(path).ok()?, HEADER_READ_BYTES));
    let mut line = String::new();
    for _ in 0..8 {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 || !line.ends_with('\n') {
            return None;
        }
        if let Ok(rec) = serde_json::from_str::<Value>(&line) {
            if rec["type"] == "session_meta" {
                return Some(rec["payload"].clone());
            }
        }
    }
    None
}

/// A path as `path.resolve` leaves it: `.` dropped, `..` applied, no trailing separator.
fn resolved(p: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in Path::new(p).components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) fn same_dir(a: &str, b: &str) -> bool {
    resolved(a) == resolved(b)
}

/// Header reads from disk one lookup may make while it looks for a rollout by its `session_meta.id`; what it did not get to is read
/// by the next lookup, because every header read is kept.
const MAX_HEADER_PROBES: usize = 5_000;
/// Most bytes one header read looks at (`session_meta` measures 22–27 KB).
const HEADER_READ_BYTES: u64 = 128 * 1024;
/// A folder's file list is walked again once it is this old; a lookup that found nothing walks again unless a walk finished after the
/// lookup began (concurrent lookups share it), so a rollout created just before the call is never missed.
const LISTING_TTL: std::time::Duration = std::time::Duration::from_secs(2);

struct FileStat {
    path: PathBuf,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

struct Listing {
    at: std::time::Instant,
    files: Vec<FileStat>,
}

/// What a rollout's `session_meta` said: its id and its cwd, when it said them.
#[derive(Clone)]
struct Meta {
    id: Option<String>,
    cwd: Option<String>,
    /// One step of another session (a subagent's rollout), which is not a session of its own.
    child: bool,
    timestamp: Option<String>,
}

struct Cached {
    size: u64,
    modified: Option<std::time::SystemTime>,
    meta: Option<Meta>,
}

#[derive(Default)]
struct Inner {
    listings: HashMap<PathBuf, Listing>,
    headers: HashMap<PathBuf, Cached>,
}

/// The rollouts of the sessions folders and what each one's header says, kept by path, size and mtime: a lookup reads a header only
/// when the file is new or changed, and concurrent lookups share one walk and one set of reads (they queue on the lock).
#[derive(Default)]
pub(crate) struct HeaderIndex {
    inner: std::sync::Mutex<Inner>,
    /// Header reads from disk, for tests that count them.
    reads: std::sync::atomic::AtomicUsize,
    walks: std::sync::atomic::AtomicUsize,
}

fn walk_rollouts(root: &Path) -> Vec<FileStat> {
    let mut files: Vec<FileStat> = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .follow_links(false)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()) && e.file_name().to_str().is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl")))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some(FileStat { path: e.into_path(), size: meta.len(), modified: meta.modified().ok() })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

impl HeaderIndex {
    fn refresh(&self, inner: &mut Inner, root: &Path, not_before: std::time::Instant) {
        if inner.listings.get(root).is_some_and(|l| l.at >= not_before) {
            return;
        }
        self.walks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let files = walk_rollouts(root);
        let present: HashSet<&PathBuf> = files.iter().map(|f| &f.path).collect();
        inner.headers.retain(|path, _| !path.starts_with(root) || present.contains(path));
        inner.listings.insert(root.to_owned(), Listing { at: std::time::Instant::now(), files });
    }

    /// The header of one listed file: from the cache when its size and mtime are unchanged, else read; `fresh` counts a read.
    fn meta(&self, inner: &mut Inner, file: &FileStat, fresh: &mut usize) -> Option<Meta> {
        if let Some(c) = inner.headers.get(&file.path) {
            if c.size == file.size && c.modified == file.modified {
                return c.meta.clone();
            }
        }
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *fresh += 1;
        let meta = header_of(&file.path).map(|h| Meta { id: h["id"].as_str().map(str::to_owned), cwd: h["cwd"].as_str().map(str::to_owned), child: h["parent_thread_id"].is_string(), timestamp: h["timestamp"].as_str().map(str::to_owned) });
        inner.headers.insert(file.path.clone(), Cached { size: file.size, modified: file.modified, meta: meta.clone() });
        meta
    }

    /// Whether a candidate chosen from the cache is still that file: its size and mtime now are those its header was read under.
    /// When it changed, its header is read again (shared with the cache) and must still satisfy `holds`; a file that is gone is not a match.
    fn current(&self, inner: &mut Inner, path: &Path, size: u64, modified: Option<std::time::SystemTime>, holds: impl Fn(&Meta) -> bool) -> bool {
        let Ok(now) = std::fs::metadata(path) else {
            inner.headers.remove(path);
            return false;
        };
        let now = FileStat { path: path.to_owned(), size: now.len(), modified: now.modified().ok() };
        if now.size == size && now.modified == modified {
            return true;
        }
        let mut fresh = 0usize;
        self.meta(inner, &now, &mut fresh).is_some_and(|m| holds(&m))
    }

    /// One pass over `roots` in order: in each, a rollout named for the thread whose cwd is the project's, else one whose
    /// `session_meta.id` is the thread (its name may carry another id). At most `budget` headers are read from disk for the by-id
    /// part, over all passes of one lookup; an exhausted budget ends that part only, a later folder's named rollout is still looked for.
    fn pass(&self, inner: &mut Inner, roots: &[PathBuf], project_path: &str, thread_id: &str, budget: usize, spent: &mut usize, not_before: std::time::Instant) -> Option<PathBuf> {
        let suffix = format!("-{thread_id}.jsonl");
        for root in roots {
            self.refresh(inner, root, not_before);
            let files: Vec<(PathBuf, u64, Option<std::time::SystemTime>)> = inner.listings[root].files.iter().map(|f| (f.path.clone(), f.size, f.modified)).collect();
            let stat = |p: &PathBuf, size, modified| FileStat { path: p.clone(), size, modified };
            let named = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(&suffix));
            let mut ignored = 0usize;
            for (path, size, modified) in files.iter().filter(|(p, _, _)| named(p)) {
                let meta = self.meta(inner, &stat(path, *size, *modified), &mut ignored);
                if meta.and_then(|m| m.cwd).is_some_and(|cwd| same_dir(&cwd, project_path)) && self.current(inner, path, *size, *modified, |m| m.cwd.as_deref().is_some_and(|cwd| same_dir(cwd, project_path))) {
                    return Some(path.clone());
                }
            }
            for (path, size, modified) in files.iter().filter(|(p, _, _)| !named(p)) {
                let cached = inner.headers.get(path).is_some_and(|c| c.size == *size && c.modified == *modified);
                if !cached && *spent >= budget {
                    continue;
                }
                let meta = self.meta(inner, &stat(path, *size, *modified), spent);
                let is_it = |m: &Meta| m.id.as_deref() == Some(thread_id) && m.cwd.as_deref().is_some_and(|cwd| same_dir(cwd, project_path));
                if meta.as_ref().is_some_and(is_it) && self.current(inner, path, *size, *modified, is_it) {
                    return Some(path.clone());
                }
            }
        }
        None
    }

    /// Every rollout under `roots` that ran in `project_path` and is a session of its own (`listCodexRollouts`), newest first; the first
    /// folder to hold a thread's id wins. The walk is made now, so a rollout written a moment ago is listed.
    pub(crate) fn list(&self, roots: &[PathBuf], project_path: &str) -> Vec<ListedRollout> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let began = std::time::Instant::now();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for root in roots {
            self.refresh(&mut inner, root, began);
            let files: Vec<(PathBuf, u64, Option<std::time::SystemTime>)> = inner.listings[root].files.iter().map(|f| (f.path.clone(), f.size, f.modified)).collect();
            for (path, size, modified) in files {
                let mut ignored = 0usize;
                let Some(meta) = self.meta(&mut inner, &FileStat { path: path.clone(), size, modified }, &mut ignored) else { continue };
                if meta.child || !meta.cwd.as_deref().is_some_and(|cwd| same_dir(cwd, project_path)) {
                    continue;
                }
                let named = path.file_stem().and_then(|n| n.to_str()).and_then(|n| n.get(n.len().saturating_sub(36)..)).filter(|t| uuid::Uuid::parse_str(t).is_ok()).map(str::to_owned);
                let Some(id) = meta.id.clone().or(named) else { continue };
                if !seen.insert(id.clone()) {
                    continue;
                }
                let modified_ms = modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
                out.push(ListedRollout { id, path, modified_ms, created: meta.timestamp.clone() });
            }
        }
        out.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
        out
    }

    pub(crate) fn lookup(&self, roots: &[PathBuf], project_path: &str, thread_id: &str, budget: usize) -> Option<PathBuf> {
        self.lookup_since(std::time::Instant::now(), roots, project_path, thread_id, budget)
    }

    /// `lookup` for a call that began at `began`: a walk that finished after it is as good as one the call started itself.
    fn lookup_since(&self, began: std::time::Instant, roots: &[PathBuf], project_path: &str, thread_id: &str, budget: usize) -> Option<PathBuf> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut spent = 0usize;
        let recent = began.checked_sub(LISTING_TTL).unwrap_or(began);
        self.pass(&mut inner, roots, project_path, thread_id, budget, &mut spent, recent)
            .or_else(|| self.pass(&mut inner, roots, project_path, thread_id, budget, &mut spent, began))
    }
}

/// A rollout found by its folder's headers: the thread it holds and when it last changed.
pub(crate) struct ListedRollout {
    pub id: String,
    pub path: PathBuf,
    pub modified_ms: i64,
    pub created: Option<String>,
}

static HEADERS: LazyLock<HeaderIndex> = LazyLock::new(HeaderIndex::default);

/// The folders a thread's rollout may be in, in the order they are looked at: each account home's sessions, then the default folder.
fn sessions_roots(ppm_home: &Path, default_root: Option<PathBuf>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![];
    if let Ok(entries) = std::fs::read_dir(ppm_home.join("codex-accounts")) {
        let mut homes: Vec<PathBuf> = entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path().join("sessions")).collect();
        homes.sort();
        roots.extend(homes);
    }
    roots.extend(default_root);
    roots
}

/// Where a thread's rollout is for a chat in `project_path`. Only a rollout whose own `session_meta` records the project's folder as
/// its `cwd` is ever returned.
pub(crate) fn owned_rollout(ppm_home: &Path, default_root: Option<PathBuf>, project_path: &str, thread_id: &str) -> Option<PathBuf> {
    if uuid::Uuid::parse_str(thread_id).is_err() {
        return None;
    }
    HEADERS.lookup(&sessions_roots(ppm_home, default_root), project_path, thread_id, MAX_HEADER_PROBES)
}

/// The project's Codex sessions on disk, in every account's folder and the default one.
pub(crate) fn project_rollouts(ppm_home: &Path, default_root: Option<PathBuf>, project_path: &str) -> Vec<ListedRollout> {
    HEADERS.list(&sessions_roots(ppm_home, default_root), project_path)
}

/// The default sessions folder: `$CODEX_HOME/sessions` or `~/.codex/sessions`, never one inside PPM's own folder.
pub(crate) fn default_sessions_root() -> Option<PathBuf> {
    crate::chat::rollout::sessions_root()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: &str, payload: Value) -> String {
        json!({"timestamp":"2026-12-01T10:00:00.000Z","type":kind,"payload":payload}).to_string()
    }

    fn write(name: &str, lines: &[String]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tt-codex-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout.jsonl");
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        path
    }

    fn started(id: &str) -> String {
        rec("event_msg", json!({"type":"task_started","turn_id":id}))
    }
    fn said(text: &str) -> String {
        rec("event_msg", json!({"type":"user_message","message":text}))
    }
    fn answered(text: &str) -> String {
        rec("event_msg", json!({"type":"agent_message","message":text}))
    }
    fn done(id: &str) -> String {
        rec("event_msg", json!({"type":"task_complete","turn_id":id}))
    }

    #[test]
    fn a_steered_message_stays_in_its_turn_and_a_rollback_removes_whole_turns() {
        let path = write(
            "tracker",
            &[started("turn-00000001"), said("first"), answered("a1"), said("steer"), done("turn-00000001"), started("turn-00000002"), said("second"), answered("a2"), done("turn-00000002"), rec("event_msg", json!({"type":"thread_rolled_back","num_turns":1}))],
        );
        let view = scan(&path).unwrap();
        assert_eq!(view.turns.len(), 1);
        assert_eq!(view.turns[0].id, "turn-00000001");
        assert_eq!(view.turns[0].messages, 3);
        assert!(view.rolled_back.contains("turn-00000002"));
        assert!(view.turns[0].closed);
    }

    #[test]
    fn a_turn_with_no_prompt_belongs_to_the_one_before_it() {
        let path = write("compact", &[started("turn-00000001"), said("hello"), answered("hi"), done("turn-00000001"), started("turn-00000002"), rec("compacted", json!({"message":"s"})), done("turn-00000002")]);
        let view = scan(&path).unwrap();
        assert_eq!(view.turns.len(), 1);
        assert_eq!(view.turns[0].ranges.len(), 2);
    }

    #[test]
    fn messages_carry_an_id_and_a_timestamp_and_stamps_name_the_visible_turn() {
        let path = write(
            "stamps",
            &[started("turn-00000001"), said("first"), answered("a1"), done("turn-00000001"), started("turn-00000002"), done("turn-00000002"), started("turn-00000003"), said("third"), answered("a3"), done("turn-00000003")],
        );
        let lines: Vec<String> = std::fs::read_to_string(&path).unwrap().lines().map(str::to_owned).collect();
        let messages = rollout_messages(&lines);
        let ids: Vec<_> = messages.iter().map(|m| m["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids, vec!["rollout-0", "rollout-1", "rollout-2", "rollout-3"]);
        assert!(messages.iter().all(|m| m["timestamp"] == "2026-12-01T10:00:00.000Z"));
        let stamps = turn_stamps(&path).unwrap();
        assert_eq!(stamps["turn-00000001"], ("turn-00000001".to_string(), 1));
        assert_eq!(stamps["turn-00000002"], ("turn-00000001".to_string(), 1), "a turn with no prompt belongs to the one before it");
        assert_eq!(stamps["turn-00000003"], ("turn-00000003".to_string(), 2));
    }

    #[test]
    fn a_rollout_without_turn_ids_numbers_its_turns_by_line() {
        let path = write("implicit", &[said("one"), answered("a"), said("two"), answered("b")]);
        let view = scan(&path).unwrap();
        assert_eq!(view.turns.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec!["u:L0000000", "u:L0000002"]);
        let opens_second = opens(&said("two"), view.boundary_at(view.starts.iter().find(|(_, (a, _))| a == "u:L0000002").map(|(o, _)| *o).unwrap()));
        assert!(opens_second);
        // The same line with another prompt is not the record that opened the turn.
        assert!(!opens(&said("other"), Some(Boundary::Turn { anchor: "u:L0000002", prompt: Some("two") })));
    }

    #[test]
    fn a_line_opens_a_named_turn_only_by_its_task_started_and_a_rollback_by_its_record() {
        assert!(opens(&started("turn-00000001"), Some(Boundary::Turn { anchor: "turn-00000001", prompt: Some("x") })));
        assert!(!opens(&started("turn-00000002"), Some(Boundary::Turn { anchor: "turn-00000001", prompt: Some("x") })));
        assert!(opens(&rec("event_msg", json!({"type":"thread_rolled_back","num_turns":1})), Some(Boundary::Rollback)));
        assert!(!opens(&said("x"), Some(Boundary::Rollback)));
        assert!(!opens(&said("x"), None));
    }

    #[test]
    fn item_events_replace_the_raw_exchange_and_each_call_is_one_event() {
        let lines = vec![
            said("run it"),
            rec("event_msg", json!({"type":"item_completed","item":{"type":"CommandExecution","id":"c1","command":["bash","-lc","ls"],"parsed_cmd":[{"cmd":"ls -la"}],"exit_code":2,"cwd":"/tmp"}})),
            rec("response_item", json!({"type":"function_call","name":"shell_command","arguments":"{\"command\":\"duplicate\"}","call_id":"c1"})),
            answered("done"),
        ];
        let out = rollout_messages(&lines);
        assert_eq!(out.len(), 2);
        let events = out[1]["events"].as_array().unwrap();
        assert_eq!(events[0]["input"]["command"], "ls -la");
        assert_eq!(events[1]["isError"], true);
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn an_mcp_call_is_named_by_server_and_tool() {
        let lines = vec![
            said("read it"),
            rec("event_msg", json!({"type":"item_completed","item":{"type":"McpToolCall","id":"m1","server":"ppm_tabs","tool":"memory_read","arguments":{"id":"m-1"},"status":"failed"}})),
            answered("done"),
        ];
        let events = rollout_messages(&lines)[1]["events"].clone();
        assert_eq!(events[0]["tool"], "ppm_tabs:memory_read");
        assert_eq!(events[0]["input"]["arguments"]["id"], "m-1");
        assert_eq!(events[1]["isError"], true);
    }

    #[test]
    fn without_item_events_the_raw_calls_are_read_and_a_compaction_is_one_marker() {
        let lines = vec![
            said("go"),
            rec("response_item", json!({"type":"function_call","name":"shell_command","arguments":"{\"command\":\"pwsh -c x\"}","call_id":"c1"})),
            rec("response_item", json!({"type":"function_call_output","call_id":"c1","output":"Exit code: 1"})),
            rec("compacted", json!({"message":"m"})),
            rec("compacted", json!({"message":"m"})),
            answered("fin"),
        ];
        let out = rollout_messages(&lines);
        assert_eq!(out[1]["events"][0]["tool"], "PowerShell");
        assert_eq!(out[1]["events"][1]["isError"], true);
        assert_eq!(out.iter().filter(|m| m["synthetic"] == true).count(), 1);
    }

    #[test]
    fn a_cwd_with_dot_dot_is_the_same_folder_and_a_header_id_finds_a_misnamed_rollout() {
        assert!(same_dir("/a/other/../app", "/a/app/"));
        assert!(!same_dir("/a/app2", "/a/app"));
        let root = std::env::temp_dir().join(format!("tt-owned-{}", std::process::id()));
        let thread = "11111111-2222-4333-8444-555555555555";
        let misnamed = root.join("2026/12/01/rollout-2026-12-01T10-00-00-99999999-2222-4333-8444-555555555555.jsonl");
        std::fs::create_dir_all(misnamed.parent().unwrap()).unwrap();
        let meta = |cwd: &str| format!("{}\n", json!({"type":"session_meta","payload":{"id":thread,"cwd":cwd}}));
        std::fs::write(&misnamed, meta("/proj/x/../app")).unwrap();
        let home = root.join("ppm");
        assert_eq!(owned_rollout(&home, Some(root.clone()), "/proj/app", thread), Some(misnamed.clone()));
        assert_eq!(owned_rollout(&home, Some(root.clone()), "/proj/other", thread), None);
    }

    // ---- the header index: reads counted, not timed

    const THREAD: &str = "11111111-2222-4333-8444-555555555555";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tt-index-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A rollout under `root` whose `session_meta` says `id` and `cwd`; `uuid` is what its file name carries.
    fn put(root: &Path, uuid: &str, id: &str, cwd: &str) -> PathBuf {
        let path = root.join(format!("2026/12/01/rollout-2026-12-01T10-00-00-{uuid}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{}\n", json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}}))).unwrap();
        path
    }

    fn filler(root: &Path, n: usize) {
        for i in 0..n {
            put(root, &format!("00000000-0000-4000-8000-{i:012}"), &format!("00000000-0000-4000-8000-{i:012}"), "/proj/app");
        }
    }

    fn reads(index: &HeaderIndex) -> usize {
        index.reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn a_cold_lookup_reads_each_header_once_and_a_warm_miss_reads_none() {
        let root = scratch("cold");
        filler(&root, 20);
        let index = HeaderIndex::default();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
        assert_eq!(reads(&index), 20);
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
        assert_eq!(reads(&index), 20, "a miss over unchanged files reads nothing");
        let hit = put(&root, THREAD, THREAD, "/proj/app");
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), Some(hit));
        assert_eq!(reads(&index), 21, "only the new file was read");
    }

    #[test]
    fn a_changed_file_is_read_again_and_nothing_else_is() {
        let root = scratch("changed");
        filler(&root, 10);
        let moving = put(&root, "99999999-2222-4333-8444-555555555555", "99999999-2222-4333-8444-555555555555", "/proj/other");
        let index = HeaderIndex::default();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
        assert_eq!(reads(&index), 11);
        // The file now says it is the thread's, in the project: its size changed, so it is read again.
        std::fs::write(&moving, format!("{}\n", json!({"type":"session_meta","payload":{"id":THREAD,"cwd":"/proj/app","extra":"padding"}}))).unwrap();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), Some(moving));
        assert_eq!(reads(&index), 12, "exactly the changed file");
    }

    #[test]
    fn concurrent_lookups_share_one_pass_of_reads() {
        let root = scratch("concurrent");
        filler(&root, 30);
        let index = std::sync::Arc::new(HeaderIndex::default());
        // All eight calls began at the same moment, before any walk: whichever walks first serves the rest, however late the others run.
        let began = std::time::Instant::now();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (index, root) = (index.clone(), root.clone());
                std::thread::spawn(move || index.lookup_since(began, &[root], "/proj/app", THREAD, 5_000))
            })
            .collect();
        assert!(handles.into_iter().all(|h| h.join().unwrap().is_none()));
        assert_eq!(reads(&index), 30, "eight callers, one set of reads");
        assert_eq!(index.walks.load(std::sync::atomic::Ordering::Relaxed), 1, "and one walk");
    }

    #[test]
    fn a_call_that_begins_after_a_walk_finished_walks_again() {
        let root = scratch("later");
        filler(&root, 3);
        let index = HeaderIndex::default();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
        assert_eq!(index.walks.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
        assert_eq!(index.walks.load(std::sync::atomic::Ordering::Relaxed), 2, "a rollout created since could be missed otherwise");
    }

    #[test]
    fn a_later_roots_named_rollout_is_found_after_an_earlier_root_spends_the_budget() {
        let (first, second) = (scratch("first"), scratch("second"));
        filler(&first, 12);
        let hit = put(&second, THREAD, THREAD, "/proj/app");
        let index = HeaderIndex::default();
        assert_eq!(index.lookup(&[first.clone(), second.clone()], "/proj/app", THREAD, 5), Some(hit));
        assert_eq!(reads(&index), 6, "five headers of the first root, then the named file");
    }

    #[test]
    fn the_budget_is_spent_across_lookups_so_the_rest_is_read_next_time() {
        let root = scratch("budget");
        filler(&root, 12);
        let hit = put(&root, "99999999-2222-4333-8444-555555555555", THREAD, "/proj/app");
        let index = HeaderIndex::default();
        let mut found = None;
        for _ in 0..4 {
            found = index.lookup(&[root.clone()], "/proj/app", THREAD, 5);
            if found.is_some() {
                break;
            }
        }
        assert_eq!(found, Some(hit));
        assert!(reads(&index) <= 13, "no header is read twice");
    }

    #[test]
    fn a_positive_hit_is_checked_against_the_file_as_it_is_now() {
        let root = scratch("positive");
        let hit = put(&root, THREAD, THREAD, "/proj/app");
        let index = HeaderIndex::default();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), Some(hit.clone()));
        assert_eq!(reads(&index), 1);
        // Within the listing's lifetime: unchanged is answered from the cache, with no read.
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), Some(hit.clone()));
        assert_eq!(reads(&index), 1);
        // The rollout is replaced by one of another project: its header is read again and the hit is gone.
        std::fs::write(&hit, format!("{}\n", json!({"type":"session_meta","payload":{"id":THREAD,"cwd":"/proj/elsewhere","pad":"x"}}))).unwrap();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
        assert_eq!(reads(&index), 2, "the replaced file was read once");
        // And back to the project's: found again, one more read.
        std::fs::write(&hit, format!("{}\n", json!({"type":"session_meta","payload":{"id":THREAD,"cwd":"/proj/app","pad":"xyz"}}))).unwrap();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), Some(hit.clone()));
        assert_eq!(reads(&index), 3);
        // Removed: no longer a match, even though the listing still names it.
        std::fs::remove_file(&hit).unwrap();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
    }

    #[test]
    fn a_header_fallback_hit_is_checked_too() {
        let root = scratch("positive-id");
        let hit = put(&root, "99999999-2222-4333-8444-555555555555", THREAD, "/proj/app");
        let index = HeaderIndex::default();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), Some(hit.clone()));
        std::fs::write(&hit, format!("{}\n", json!({"type":"session_meta","payload":{"id":"aaaaaaaa-2222-4333-8444-555555555555","cwd":"/proj/app","pad":"x"}}))).unwrap();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None, "its header now names another thread");
        std::fs::remove_file(&hit).unwrap();
        assert_eq!(index.lookup(&[root.clone()], "/proj/app", THREAD, 5_000), None);
    }
}
