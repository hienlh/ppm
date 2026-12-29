//! The part of an approval card a person has to see in full before "Allow" means anything (`approval-deciding-input.ts`,
//! `collab-deciding-input.ts`): the whole command, the whole content a write puts on disk, every replacement an edit makes,
//! the whole message or SQL an Assistant card sends. Every surface that shows a card away from the chat that asked builds it
//! here, so none can show one thing and approve another.
//!
//! The text is verbatim; only characters that draw nothing or reorder what does become `⟨U+XXXX⟩` markers. Nothing is cut:
//! whether it fits is the showing surface's job. `complete` is false when even this is not everything that will run.
//! A tool's JSON input is printed with its keys in sorted order (the Rust JSON map keeps them sorted; TS keeps arrival order).
use super::card_format::escape_hidden_characters;
use super::questions;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

const CAPPED_REASON: &str = "The request was cut short before it reached PPM; open the chat in PPM to see all of it.";
const UNREADABLE_REASON: &str = "Part of this request could not be read; open the chat in PPM to see all of it.";
const PATCH_REASON: &str = "The patch's changes are not part of this request; open the chat in PPM to review them.";
const SESSION_COLLAB_APPROVAL: &str = "ppm:session_collab";

/// What a provider leaves where it cut a value short: the text is no longer all of it.
static CUT_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"… \[(?:truncated \d+ chars|\d+ more)\]").unwrap());

#[derive(Clone, Debug, PartialEq)]
pub struct Deciding {
    pub kind: &'static str,
    pub title: String,
    pub facts: Vec<(String, String)>,
    pub text: String,
    pub label: Option<String>,
    pub lang: Option<&'static str>,
    pub complete: bool,
    pub incomplete_reason: Option<String>,
}

impl Deciding {
    pub fn to_value(&self) -> Value {
        let mut v = json!({
            "kind": self.kind,
            "title": self.title,
            "facts": self.facts.iter().map(|(l, v)| json!({"label": l, "value": v})).collect::<Vec<_>>(),
            "text": self.text,
            "complete": self.complete,
        });
        if let Some(label) = &self.label {
            v["label"] = json!(label);
        }
        if let Some(lang) = self.lang {
            v["lang"] = json!(lang);
        }
        if let Some(reason) = &self.incomplete_reason {
            v["incompleteReason"] = json!(reason);
        }
        v
    }
}

/// A part of the card before hidden characters are shown and "was anything cut" is asked.
struct Parts {
    kind: &'static str,
    title: String,
    facts: Vec<(String, String)>,
    text: String,
    label: Option<String>,
    lang: Option<&'static str>,
    complete: bool,
    reason: Option<String>,
}

fn parts(kind: &'static str, title: impl Into<String>, text: impl Into<String>, lang: Option<&'static str>) -> Parts {
    Parts { kind, title: title.into(), facts: vec![], text: text.into(), label: None, lang, complete: true, reason: None }
}

fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>, depth: usize) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(a) if depth < 10 => a.iter().for_each(|v| strings(v, out, depth + 1)),
        Value::Object(m) if depth < 10 => m.values().for_each(|v| strings(v, out, depth + 1)),
        _ => {}
    }
}

fn finish(d: Parts, raw: &Value) -> Deciding {
    let mut all = vec![];
    strings(raw, &mut all, 0);
    let cut = all.iter().any(|s| CUT_MARKER.is_match(s));
    let complete = d.complete && !cut;
    Deciding {
        kind: d.kind,
        title: escape_hidden_characters(&d.title),
        facts: d.facts.into_iter().map(|(l, v)| (l, escape_hidden_characters(&v))).collect(),
        text: escape_hidden_characters(&d.text),
        label: d.label.filter(|l| !l.is_empty()).map(|l| escape_hidden_characters(&l)),
        lang: d.lang,
        complete,
        incomplete_reason: (!complete).then(|| d.reason.unwrap_or_else(|| (if cut { CAPPED_REASON } else { UNREADABLE_REASON }).to_owned())),
    }
}

fn fact(label: &str, value: &Value) -> Vec<(String, String)> {
    match value.as_str() {
        Some(v) if !v.is_empty() => vec![(label.to_owned(), v.to_owned())],
        _ => vec![],
    }
}

fn prefixed(prefix: char, text: &str) -> String {
    text.split('\n').map(|line| format!("{prefix}{line}")).collect::<Vec<_>>().join("\n")
}

fn edit_hunks(edits: &[(Option<&str>, Option<&str>)]) -> (String, bool) {
    let mut out = vec![];
    let mut ok = true;
    for (i, (old, next)) in edits.iter().enumerate() {
        let (Some(old), Some(next)) = (old, next) else {
            ok = false;
            continue;
        };
        let head = if edits.len() > 1 { format!("@@ edit {} of {} @@\n", i + 1, edits.len()) } else { String::new() };
        out.push(format!("{head}{}\n{}", prefixed('-', old), prefixed('+', next)));
    }
    (out.join("\n"), ok)
}

fn question_text(qs: &[Value]) -> String {
    qs.iter()
        .enumerate()
        .map(|(i, q)| {
            let mut lines = vec![format!(
                "{}{}{}",
                if qs.len() > 1 { format!("{}. ", i + 1) } else { String::new() },
                questions::header(q).filter(|h| !h.is_empty()).map(|h| format!("[{h}] ")).unwrap_or_default(),
                questions::question(q)
            )];
            for o in questions::options(q) {
                let d = o["description"].as_str().filter(|d| !d.is_empty());
                lines.push(format!("  - {}{}", o["label"].as_str().unwrap_or(""), d.map(|d| format!(" — {d}")).unwrap_or_default()));
            }
            if questions::allows_free_text(q) {
                lines.push((if questions::options(q).is_empty() { "  (a typed answer)" } else { "  - (or a typed answer)" }).to_owned());
            }
            if questions::multi_select(q) {
                lines.push("  (several may be chosen)".to_owned());
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// JS `String(value)` for what a template literal prints; a field a checked input always has.
fn js(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "undefined".to_owned(),
        other => other.to_string(),
    }
}

fn truthy(v: &Value) -> bool {
    super::super::card_store::truthy(v)
}

fn provider_label(id: &Value) -> String {
    match id.as_str() {
        Some("codex") => "Codex".to_owned(),
        Some("claude") => "Claude".to_owned(),
        _ => js(id),
    }
}

fn mode_label(mode: &str) -> String {
    match mode {
        "default" => "Ask before risky tools (default)",
        "acceptEdits" => "Smart — reads and edits in the project run, a small AI judge decides the rest, hard limits ask",
        "plan" => "Plan — no changes until a plan is approved",
        "bypassPermissions" => "Bypass permissions — every tool runs without asking",
        other => other,
    }
    .to_owned()
}

fn source_label(source: &str) -> &str {
    match source {
        "running" => "the mode its running session started in",
        "stored" => "the mode saved for this chat",
        "live" => "the mode this chat last ran in",
        "project-default" => "the project's mode for new chats",
        "provider-default" => "the provider's default (Settings)",
        other => other,
    }
}

fn mode_facts(mode: &Value, source: &Value, creator_mode: &Value) -> Vec<(String, String)> {
    let Some(mode) = mode.as_str().filter(|m| !m.is_empty()) else { return vec![] };
    let mut out = vec![("Runs in".to_owned(), mode_label(mode))];
    if let Some(source) = source.as_str().filter(|s| !s.is_empty()) {
        out.push(("Mode from".to_owned(), source_label(source).to_owned()));
    }
    if let Some(creator) = creator_mode.as_str().filter(|m| !m.is_empty()) {
        out.push(("More rights than".to_owned(), format!("the chat asking for it, which runs in {}", mode_label(creator))));
    }
    if mode == "bypassPermissions" {
        out.push(("Warning".to_owned(), "That chat runs every tool without asking: whatever it does after this message will not ask you first.".to_owned()));
    }
    out
}

/// A summary's facts and warning, as the deciding facts.
fn summary_facts(summary: &Value) -> Vec<(String, String)> {
    let mut facts: Vec<(String, String)> = summary["facts"].as_array().map_or(vec![], |f| f.iter().map(|f| (js(&f["label"]), js(&f["value"]))).collect());
    if let Some(w) = summary["warning"].as_str().filter(|w| !w.is_empty()) {
        facts.push(("Warning".to_owned(), w.to_owned()));
    }
    facts
}

/// What the creator of a Codex chat said its work is, and whether the Codex week's reserve sends it to Claude instead.
/// An older card carries the work kind in `kind`.
fn work_facts(input: &Value) -> Vec<(String, String)> {
    let mut facts = vec![];
    let named = input["workKind"].as_str().or_else(|| input["kind"].as_str().filter(|k| *k != "create"));
    if let Some(kind) = named {
        let label = crate::accounts::chat_work_kind::label(kind);
        let value = input["kindReason"].as_str().filter(|r| !r.is_empty()).map_or(label.to_owned(), |r| format!("{label} ({r})"));
        facts.push(("Kind of work".to_owned(), value));
    }
    if input["routed"].is_object() {
        let (from, to) = (provider_label(&input["routed"]["from"]), provider_label(&input["routed"]["to"]));
        let reason = input["routed"]["reason"].as_str().unwrap_or("");
        facts.push(("Provider".to_owned(), format!("Asked for on {from}, starts on {to}. {reason}").trim_end().to_owned()));
    }
    facts
}

/// What a session-tool card says (`collabDecidingParts`): title, facts, body and the body's heading.
fn collab_parts(input: &Value) -> (String, Vec<(String, String)>, String, Option<&'static str>) {
    let kind = crate::collab::approval_card_kind(input["kind"].as_str().unwrap_or(""));
    let p = |a: &Value| -> String { js(a) };
    match kind {
        "schedule" | "org" | "mode" | "tool_action" => {
            let s = &input["summary"];
            (p(&s["headline"]), summary_facts(s), s["body"]["text"].as_str().unwrap_or("").to_owned(), None)
        }
        "message" => (
            format!("Send a message to a {} chat in \"{}\"; it runs there as if you sent it", provider_label(&input["providerId"]), p(&input["projectName"])),
            [
                vec![("Project".to_owned(), p(&input["projectName"])), ("Chat".to_owned(), format!("{} ({})", p(&input["targetTitle"]), p(&input["targetSessionId"])))],
                mode_facts(&input["permissionMode"], &input["modeSource"], &Value::Null),
            ]
            .concat(),
            p(&input["message"]),
            Some("Message"),
        ),
        "create" if truthy(&input["manager"]) => (
            format!("Create the manager chat for \"{}\"", input["projectName"].as_str().map_or("this project".to_owned(), str::to_owned)),
            [
                fact("Project", &input["projectName"]),
                vec![("Title".to_owned(), p(&input["title"]))],
                mode_facts(&input["permissionMode"], &input["modeSource"], &input["moreRightsThanCreator"]["creatorMode"]),
                vec![("After this".to_owned(), "PPM Assistant can message this chat without asking, also while you are away.".to_owned())],
            ]
            .concat(),
            p(&input["task"]),
            truthy(&input["task"]).then_some("Task"),
        ),
        "create" if truthy(&input["design"]) => (
            format!("Open a {} Design chat for \"{}\" and give it this task", provider_label(&input["providerId"]), p(&input["design"]["title"])),
            [
                fact("Project", &input["projectName"]),
                vec![("Design".to_owned(), format!("{} (designs/{})", p(&input["design"]["title"]), p(&input["design"]["slug"]))), ("Title".to_owned(), p(&input["title"]))],
                vec![("Model".to_owned(), input["model"].as_str().map_or("the provider's default".to_owned(), str::to_owned))],
                work_facts(input),
                mode_facts(&input["permissionMode"], &input["modeSource"], &input["moreRightsThanCreator"]["creatorMode"]),
            ]
            .concat(),
            p(&input["task"]),
            Some("Task"),
        ),
        "create" => (
            if truthy(&input["projectName"]) {
                format!("Open a new {} chat in \"{}\" and give it this task", provider_label(&input["providerId"]), p(&input["projectName"]))
            } else {
                format!("Open a new {} session and give it this task", provider_label(&input["providerId"]))
            },
            [
                fact("Project", &input["projectName"]),
                vec![("Title".to_owned(), p(&input["title"])), ("Model".to_owned(), input["model"].as_str().map_or("the provider's default".to_owned(), str::to_owned))],
                work_facts(input),
                mode_facts(&input["permissionMode"], &input["modeSource"], &input["moreRightsThanCreator"]["creatorMode"]),
            ]
            .concat(),
            p(&input["task"]),
            Some("Task"),
        ),
        "spec_manager" => (
            format!("Allow the manager chat to manage specs in \"{}\"", p(&input["projectName"])),
            vec![
                ("Project".to_owned(), p(&input["projectName"])),
                ("What it can do".to_owned(), "Everything you can do in the Spec pane: approve or request changes to each document, run a task, Run all, reset a task, stop, check the suite, switch Thorough TDD".to_owned()),
                ("Reset".to_owned(), "Resetting a task in Thorough unlocks its locked tests, so the task's chat can change them".to_owned()),
                ("How long".to_owned(), "Until you revoke it in Settings → PPM Assistant; every action is recorded there".to_owned()),
            ],
            String::new(),
            None,
        ),
        "browser" => (
            format!("Let this chat drive PPM's web browser for {} hours", crate::web_browser::ai_control::AI_GRANT_HOURS),
            [
                fact("First page", &input["url"]),
                vec![
                    ("What it can do".to_owned(), "Open pages, read them, click and type, on its own tab of PPM's browser".to_owned()),
                    (
                        "How long".to_owned(),
                        format!(
                            "One Allow covers this whole chat for {h} hours (or until PPM restarts, if that comes first). It asks no more in that time, and you can take it back by asking the PPM Assistant to revoke it",
                            h = crate::web_browser::ai_control::AI_GRANT_HOURS
                        ),
                    ),
                    ("Logins".to_owned(), "Sites the browser is signed in to are signed in for the AI too".to_owned()),
                ],
            ]
            .concat(),
            String::new(),
            None,
        ),
        "design_share" => (
            format!("Share the design \"{}\" with a review link", p(&input["design"])),
            vec![
                ("Project".to_owned(), p(&input["projectName"])),
                ("Design".to_owned(), p(&input["design"])),
                ("Open for".to_owned(), format!("{} day(s)", p(&input["days"]))),
                ("Opens at".to_owned(), format!("{}{}", p(&input["opensAt"]), if input["reviewOnly"] == true { " (review-only address)" } else { " (PPM's own public address)" })),
                ("Version".to_owned(), if input["snapshot"] == "current" { "The design as it is now".to_owned() } else { p(&input["snapshot"]) }),
                ("Anyone with the link".to_owned(), "Can open it until it expires".to_owned()),
            ],
            String::new(),
            None,
        ),
        "escalation" => (
            "Message a session that runs with more rights".to_owned(),
            vec![
                ("Chat".to_owned(), format!("{} ({})", p(&input["targetTitle"]), p(&input["targetSessionId"]))),
                ("Its mode".to_owned(), mode_label(&p(&input["targetMode"]))),
                ("Sender's mode".to_owned(), mode_label(&p(&input["senderMode"]))),
            ],
            p(&input["message"]),
            Some("Message"),
        ),
        _ => (
            "Two sessions reached their limit of automatic messages".to_owned(),
            vec![
                ("Chat".to_owned(), format!("{} ({})", p(&input["targetTitle"]), p(&input["targetSessionId"]))),
                ("Sent".to_owned(), format!("{} of {}", p(&input["sent"]), p(&input["limit"]))),
                ("Allowing grants".to_owned(), format!("{} more", p(&input["grant"]))),
            ],
            String::new(),
            None,
        ),
    }
}

/// `sessionCollabApprovalInput`: the card's input when it is one a session tool asked, else none.
fn collab_input<'a>(tool: &str, input: &'a Value) -> Option<&'a Value> {
    if tool != SESSION_COLLAB_APPROVAL || !input.is_object() {
        return None;
    }
    match crate::collab::approval_card_kind(input["kind"].as_str()?) {
        "schedule" | "org" | "mode" | "tool_action" => (input["summary"].is_object() && input["summary"]["headline"].is_string()).then_some(input),
        "spec_manager" => input["projectName"].is_string().then_some(input),
        "design_share" => (input["design"].is_string() && input["opensAt"].is_string()).then_some(input),
        "create" | "pair_limit" | "escalation" | "message" | "browser" => Some(input),
        _ => None,
    }
}

fn obj_str<'a>(i: &'a Value, key: &str) -> Option<&'a str> {
    i[key].as_str()
}

fn json_text(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// The deciding part of `card` (`{tool, input, summary?, questions?}`).
pub fn deciding_input(card: &Value) -> Deciding {
    let tool = card["tool"].as_str().unwrap_or("");
    let input = &card["input"];
    let summary = &card["summary"];

    if summary.is_object() && truthy(summary) {
        return summary_deciding(summary);
    }

    // A database change or a vault unlock is answered with a password typed into PPM, and what it asks (the SQL, the
    // item) is read only on PPM's own card: never by whatever lists a chat's waiting cards (the Assistant's chat
    // attention tool, Telegram's status).
    let password_card = match tool {
        "ppm:db_execute" => Some(("db_execute", "A database change waits for your approval")),
        "ppm:vault" => Some(("vault", "A vault item waits to be unlocked")),
        _ => None,
    };
    if let Some((kind, title)) = password_card {
        let mut d = parts(kind, title, "", None);
        d.complete = false;
        d.reason = Some(crate::assistant::waiting_cards::PPM_ONLY_REASON.to_owned());
        return finish(d, &Value::Null);
    }

    // A session tool's card: built by the server from input it checked, never capped on the way.
    if let Some(collab) = collab_input(tool, input) {
        let kind = collab["kind"].as_str().unwrap_or("");
        // A schedule, org-chart or tool-action card (`ext_run`, `git_worktree`...) carries the same kind of summary the
        // Assistant's would.
        if kind == "schedule" || kind == "org" || kind == "tool_action" {
            return summary_deciding(&collab["summary"]);
        }
        let (title, facts, text, label) = collab_parts(collab);
        let label = match kind {
            "mode" if !text.is_empty() => collab["summary"]["body"]["label"].as_str().map(str::to_owned),
            _ => label.map(str::to_owned),
        };
        let mut d = parts("endpoint", title, text, Some("text"));
        d.facts = facts;
        d.label = label;
        return finish(d, &Value::Null);
    }

    if tool == "AskUserQuestion" {
        let qs: Vec<Value> = match card["questions"].as_array() {
            Some(q) => q.clone(),
            None => questions::normalize_claude(input),
        };
        let title = if qs.len() > 1 { format!("{} questions", qs.len()) } else { "Question".to_owned() };
        return finish(parts("question", title, question_text(&qs), Some("text")), &Value::Array(qs));
    }

    let empty = Value::Null;
    let i = if input.is_object() { input } else { &empty };

    if tool == "Bash" || tool == "PowerShell" {
        let command = match &i["command"] {
            Value::Array(a) => Some(a.iter().filter_map(|c| c.as_str()).collect::<Vec<_>>().join(" ")),
            Value::String(s) => Some(s.clone()),
            _ => None,
        };
        let Some(command) = command else {
            let mut d = parts("command", tool, json_text(input), Some("json"));
            d.complete = false;
            return finish(d, input);
        };
        let mut d = parts("command", tool, command, Some("bash"));
        d.facts = [fact("Folder", &i["cwd"]), if i["run_in_background"] == true { vec![("Runs".to_owned(), "in the background".to_owned())] } else { vec![] }].concat();
        return finish(d, input);
    }

    if tool == "WebFetch" {
        let mut d = parts("web", tool, obj_str(i, "prompt").unwrap_or(""), Some("text"));
        d.facts = fact("URL", &i["url"]);
        d.complete = i["url"].is_string();
        return finish(d, input);
    }
    if tool == "WebSearch" {
        let domains = |key: &str, label: &str| match i[key].as_array() {
            Some(a) => fact(label, &json!(a.iter().filter_map(|d| d.as_str()).collect::<Vec<_>>().join(", "))),
            None => vec![],
        };
        let mut d = parts("web", tool, obj_str(i, "query").unwrap_or(""), Some("text"));
        d.facts = [domains("allowed_domains", "Only these sites"), domains("blocked_domains", "Never these sites")].concat();
        d.complete = i["query"].is_string();
        return finish(d, input);
    }

    if tool == "Write" {
        let mut d = parts("write", tool, obj_str(i, "content").unwrap_or(""), Some("text"));
        d.facts = fact("File", &i["file_path"]);
        d.complete = i["file_path"].is_string() && i["content"].is_string();
        return finish(d, input);
    }

    if (tool == "Edit" || tool == "MultiEdit") && i["file_path"].is_string() {
        let edits: Vec<(Option<&str>, Option<&str>)> = if tool == "MultiEdit" {
            i["edits"].as_array().map_or(vec![], |a| a.iter().map(|e| (e["old_string"].as_str(), e["new_string"].as_str())).collect())
        } else {
            vec![(obj_str(i, "old_string"), obj_str(i, "new_string"))]
        };
        let all = tool == "Edit" && i["replace_all"] == true;
        let (text, ok) = edit_hunks(&edits);
        let mut d = parts("edit", tool, text, Some("diff"));
        d.facts = [fact("File", &i["file_path"]), if all { vec![("Replaces".to_owned(), "every occurrence".to_owned())] } else { vec![] }].concat();
        d.complete = ok && !edits.is_empty();
        return finish(d, input);
    }

    if tool == "Edit" || tool == "MultiEdit" {
        // Codex's patch approval: it names the files (or nothing) and a reason, never the diff.
        let files = i["files"].as_array().map_or(String::new(), |a| a.iter().filter_map(|f| f.as_str()).collect::<Vec<_>>().join(", "));
        let mut d = parts("patch", "Patch", "", None);
        d.facts = [fact("Files", &json!(files)), fact("Write access to", &i["grantRoot"]), fact("Reason", &i["reason"])].concat();
        d.complete = false;
        d.reason = Some(PATCH_REASON.to_owned());
        return finish(d, input);
    }

    if tool == "NotebookEdit" {
        let mut d = parts("notebook", tool, obj_str(i, "new_source").unwrap_or(""), Some("text"));
        d.facts = [fact("Notebook", &i["notebook_path"]), fact("Cell", &i["cell_id"]), fact("Cell type", &i["cell_type"]), fact("Change", &i["edit_mode"])].concat();
        d.complete = i["notebook_path"].is_string() && (i["edit_mode"] == "delete" || i["new_source"].is_string());
        return finish(d, input);
    }

    // An MCP tool or any other tool: all of its input, since PPM cannot know which field matters.
    match input {
        Value::String(s) => finish(parts("tool", tool, s.clone(), Some("text")), input),
        other => finish(parts("tool", tool, json_text(other), Some("json")), input),
    }
}

/// An Assistant endpoint card's own summary: the server built it and never capped it.
fn summary_deciding(summary: &Value) -> Deciding {
    let text = summary["body"]["text"].as_str().unwrap_or("").to_owned();
    let review = summary["reviewInPpm"].as_str().filter(|r| !r.is_empty()).map(str::to_owned);
    let mut d = parts("endpoint", js(&summary["headline"]), text.clone(), Some(if summary["body"]["format"] == "sql" { "sql" } else { "text" }));
    d.facts = summary_facts(summary);
    if !text.is_empty() {
        d.label = summary["body"]["label"].as_str().map(str::to_owned);
    }
    d.complete = review.is_none();
    d.reason = review;
    finish(d, &Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(input: Value) -> Deciding {
        deciding_input(&json!({"tool": SESSION_COLLAB_APPROVAL, "input": input}))
    }

    fn fact_of<'a>(d: &'a Deciding, label: &str) -> Option<&'a str> {
        d.facts.iter().find(|(l, _)| l == label).map(|(_, v)| v.as_str())
    }

    /// `ext_run`, `ext_install` and the `git_worktree` actions that ask: their card is the server's summary, read away
    /// from PPM (Telegram, the Assistant's mirror) the way a schedule card is.
    #[test]
    fn a_tool_action_card_reads_as_its_summary() {
        let d = read(json!({"kind":"tool_action","tool":"git_worktree","projectName":"demo","summary":{
            "headline":"Remove the worktree /w/demo-wt","facts":[{"label":"Project","value":"demo"},{"label":"Worktree","value":"/w/demo-wt"}]}}));
        assert_eq!(d.title, "Remove the worktree /w/demo-wt");
        assert_eq!(fact_of(&d, "Worktree"), Some("/w/demo-wt"));
        assert!(d.complete);
    }

    #[test]
    fn a_codex_create_names_provider_title_model_work_and_task() {
        let d = read(json!({"kind":"create","title":"Cut the promo","providerId":"codex","model":"gpt-6-astra","task":"Render the video","depth":1,"workKind":"media","kindReason":"needs image generation"}));
        assert_eq!(d.title, "Open a new Codex session and give it this task");
        assert_eq!(fact_of(&d, "Title"), Some("Cut the promo"));
        assert_eq!(fact_of(&d, "Model"), Some("gpt-6-astra"));
        assert_eq!(fact_of(&d, "Kind of work"), Some("Images, video or audio (needs image generation)"));
        assert_eq!((d.text.as_str(), d.label.as_deref(), d.complete), ("Render the video", Some("Task"), true));
    }

    #[test]
    fn a_create_moved_to_claude_says_where_it_was_asked_for_and_why() {
        let d = read(json!({"kind":"create","title":"Fix it","providerId":"claude","model":null,"task":"fix","depth":1,"workKind":"code","routed":{"from":"codex","to":"claude","reason":"Codex reserve reached: 75%"}}));
        assert_eq!(fact_of(&d, "Provider"), Some("Asked for on Codex, starts on Claude. Codex reserve reached: 75%"));
        assert_eq!(fact_of(&d, "Kind of work"), Some("Code"));
    }

    #[test]
    fn an_older_card_with_the_work_kind_in_kind_reads_as_the_same_create() {
        let old = read(json!({"kind":"code","title":"Fix it","providerId":"codex","model":null,"task":"fix","depth":1}));
        let new = read(json!({"kind":"create","workKind":"code","title":"Fix it","providerId":"codex","model":null,"task":"fix","depth":1}));
        assert_eq!(old, new);
        assert_eq!(old.title, "Open a new Codex session and give it this task");
    }

    #[test]
    fn a_plain_claude_create_has_no_work_line() {
        let d = read(json!({"kind":"create","title":"Fix it","providerId":"claude","model":null,"task":"fix","depth":1}));
        assert_eq!((fact_of(&d, "Kind of work"), fact_of(&d, "Provider")), (None, None));
    }

    /// What a database change asks (the SQL) is read only on PPM's own card: whoever lists a chat's waiting cards (the
    /// Assistant's chat attention tool, Telegram's status) gets the title and where to answer, never the script.
    #[test]
    fn a_password_card_reads_as_a_title_and_where_to_answer_never_its_content() {
        for (tool, kind) in [("ppm:db_execute", "db_execute"), ("ppm:vault", "vault")] {
            let d = deciding_input(&json!({"tool": tool, "input": {"sql": "DELETE FROM payroll WHERE id = 7", "reason": "tidy up", "itemName": "prod root"}}));
            assert_eq!(d.kind, kind);
            assert!(!d.complete, "{tool}: nothing to allow from here");
            assert!(d.text.is_empty() && d.facts.is_empty(), "{tool}: no content");
            let all = format!("{:?}", d.to_value());
            for secret in ["DELETE FROM", "payroll", "tidy up", "prod root"] {
                assert!(!all.contains(secret), "{tool}: {secret} stays on PPM's own card: {all}");
            }
            assert_eq!(d.incomplete_reason.as_deref(), Some(crate::assistant::waiting_cards::PPM_ONLY_REASON));
        }
    }
}
