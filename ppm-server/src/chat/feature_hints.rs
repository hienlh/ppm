//! "PPM features in this chat": a short list, sent as PPM's own shared-context entry, of the PPM features a chat has
//! and the requests each one is for ("làm mẫu giao diện" → a design, "nhắc" → a task, a question → a card…). Without
//! it an AI in PPM did those things by hand: on 15/12/2026 it wrote loose HTML mockups instead of a design, and AIs
//! kept private todo lists, asked in plain text instead of cards and wrote cron loops (ppm/334).
//!
//! The list is built, never written by hand:
//! - each PPM tool server keeps its lines in a `feature-hints.json` beside its own `tools.json` ([`SOURCES`]);
//! - a line is shown only when every tool it `requires` is one the chat's servers list for it, through the very
//!   functions those endpoints filter `tools/list` with, so it never names a tool the chat lacks;
//! - a tool added to a server without a line, or without a reason for having none, fails
//!   `every_tool_has_a_line_or_a_reason`.
//!
//! It is a shared-context entry (`Part::Features`), not the system prompt: a CLI keeps the system prompt it started
//! with, so a tool switched on later would need a restart and a cold read of the whole context. The entry is re-sent
//! when its text changes, after a compaction and after an error, like the manager's rules. The Assistant (whose own
//! instructions map its tools), Design chats and chats bound by an extension's tool policy get none: `prepare_for_turn`
//! asks only for chats given PPM's tool servers.
use crate::api::Failure;
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

/// The entry's first line.
pub(crate) const HEADING: &str = "PPM features in this chat. Prefer them to doing it by hand:";
/// The most the entry may hold with every line shown, in characters (about 400 tokens).
pub(crate) const MAX_CHARS: usize = 1600;
/// The stand-in for the provider's own question tool in a hint's `requires`, shown in its text as `{question}`.
const QUESTION: &str = "@question";
/// The `ai` setting that turns the entry off (Settings → Tools); on unless set to `false`.
pub(crate) const SETTING: &str = "feature_hints";

/// Whether the user left the entry on.
pub(crate) fn switched_on(ai: &Value) -> bool {
    ai[SETTING] != false
}

/// One tool server's lines, beside its tool definitions, and every tool name that server defines.
pub(crate) struct Source {
    pub(crate) server: &'static str,
    pub(crate) hints: &'static str,
    pub(crate) tools: fn() -> Vec<String>,
}

fn provider_tools() -> Vec<String> {
    vec![QUESTION.to_owned()]
}

fn design_tools() -> Vec<String> {
    let defs: Vec<Value> = serde_json::from_str(include_str!("../design_mcp/tools.json")).unwrap();
    defs.iter().filter_map(|d| d["name"].as_str().map(str::to_owned)).collect()
}

/// The sources in the order their lines are shown. Of hints sharing an id, the first that matches wins, so a
/// manager's `report_to_assistant` line comes before the provider's question tool.
pub(crate) const SOURCES: &[Source] = &[
    Source { server: "ppm-sessions", hints: include_str!("../collab/feature-hints.json"), tools: crate::specs::mcp::session_tool_names },
    Source { server: "provider", hints: include_str!("feature-hints-builtin.json"), tools: provider_tools },
    Source { server: "ppm-tabs", hints: include_str!("../tab_tools/feature-hints.json"), tools: crate::tab_tools::tool_names },
    Source { server: "ppm-db", hints: include_str!("../database/mcp/feature-hints.json"), tools: crate::database::mcp::tool_names },
    Source { server: "ppm-design", hints: include_str!("../design_mcp/feature-hints.json"), tools: design_tools },
];

#[derive(Deserialize)]
pub(crate) struct HintFile {
    pub(crate) hints: Vec<Hint>,
    #[serde(default)]
    pub(crate) unhinted: BTreeMap<String, String>,
}

#[derive(Deserialize, Clone)]
pub(crate) struct Hint {
    pub(crate) id: String,
    pub(crate) requires: Vec<String>,
    pub(crate) text: String,
}

fn files() -> &'static [HintFile] {
    static FILES: OnceLock<Vec<HintFile>> = OnceLock::new();
    FILES.get_or_init(|| {
        SOURCES
            .iter()
            .map(|s| serde_json::from_str(s.hints).unwrap_or_else(|e| panic!("{} feature-hints.json: {e}", s.server)))
            .collect()
    })
}

/// The provider's own tool for asking the user, which PPM shows as its question card; none for a provider without one.
pub(crate) fn question_tool(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("AskUserQuestion"),
        // Offered outside Plan mode because every chat thread turns on `codex_user_input::DEFAULT_MODE_FLAG`.
        "codex" => Some("request_user_input"),
        "antigravity" | "cursor" => None,
        _ => None,
    }
}

/// Which of PPM's tool servers a running provider process or session was started with. A provider reads its MCP
/// servers once, when it starts (the Claude CLI, a turn's Codex app-server, an Antigravity ACP session), so a message
/// that goes into one already running gets the servers it has, whatever the settings say now: an Antigravity session
/// opened with the tab tools off keeps having none after they are switched on. Recorded where each provider starts it
/// (`chat/socket.rs`, `Preview::ppm_servers`) and handed to [`entry_for_turn`] for such a message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Attached {
    pub(crate) tabs: bool,
    pub(crate) sessions: bool,
    pub(crate) db: bool,
}

/// What a chat has: the PPM tools its servers list for it, and the provider's question tool.
#[derive(Default, Debug)]
pub(crate) struct Available {
    pub(crate) tools: HashSet<String>,
    pub(crate) question: Option<&'static str>,
}

impl Available {
    fn has(&self, tool: &str) -> bool {
        if tool == QUESTION {
            self.question.is_some()
        } else {
            self.tools.contains(tool)
        }
    }
}

/// The entry for what the chat has, or `None` when no line applies.
pub(crate) fn render(available: &Available) -> Option<String> {
    render_from(files(), available)
}

pub(crate) fn render_from(files: &[HintFile], available: &Available) -> Option<String> {
    let mut shown: HashSet<&str> = HashSet::new();
    let mut lines = vec![HEADING.to_owned()];
    for hint in files.iter().flat_map(|f| f.hints.iter()) {
        if shown.contains(hint.id.as_str()) || !hint.requires.iter().all(|t| available.has(t)) {
            continue;
        }
        shown.insert(hint.id.as_str());
        lines.push(format!("- {}", hint.text.replace("{question}", available.question.unwrap_or(""))));
    }
    (lines.len() > 1).then(|| lines.join("\n"))
}

/// Whether a chat on `provider` is given PPM's session tools server, as each provider's turn decides it.
fn sessions_attached(db: &Connection, ai: &Value, provider: &str, project: &str, session: &str) -> bool {
    let common = || {
        crate::org::enabled(db).unwrap_or(false)
            || crate::collab::any_enabled(ai)
            || crate::collab::schedules::any_enabled(ai)
    };
    match provider {
        "claude" => crate::chat::claude_spawn::sessions_on(db, ai, project, session, false, false),
        "codex" => {
            common()
                || crate::vault::tools::any_enabled(ai, false, false)
                || crate::tasks::mcp_create::attach_for(db, ai, project, false, false)
        }
        "antigravity" => common() || crate::tasks::mcp_tools::attach_for(db, ai, project, false, false),
        "cursor" => false,
        _ => false,
    }
}

/// The PPM tools a project chat (not the Assistant, not a Design chat, not extension-bound) on `provider` has.
/// `canonical`: the session's canonical id, as `/api/sessions-mcp` resolves its caller. `attached`: the servers of the
/// running process or session the message goes into; `None` when the turn starts one, which then attaches what the
/// settings give. Either way a tool is named only if its server is there and the server lists it now (a tool switched
/// off since is refused at its endpoint).
pub(crate) fn available_in(
    db: &Connection,
    provider: &str,
    project: &str,
    session: &str,
    canonical: &str,
    attached: Option<Attached>,
) -> Result<Available, Failure> {
    let read = |key: &str| -> Result<Value, Failure> {
        let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional()?;
        Ok(serde_json::from_str::<Value>(raw.as_deref().unwrap_or("{}"))?)
    };
    let (ai, wb) = (read("ai")?, read("web_browser")?);
    let mut available = Available { tools: HashSet::new(), question: question_tool(provider) };
    // A provider PPM gives no tool servers (Cursor) gets nothing but its question tool, which it does not have either.
    if !matches!(provider, "claude" | "codex" | "antigravity") {
        return Ok(available);
    }
    let tabs = attached.map_or_else(|| crate::tab_tools::any_on(&ai), |a| a.tabs);
    if tabs {
        available.tools.extend(crate::tab_tools::listed_names(&ai, &wb));
    }
    let sessions = attached.map_or_else(|| sessions_attached(db, &ai, provider, project, session), |a| a.sessions);
    if sessions {
        let antigravity = provider == "antigravity";
        let gate = crate::specs::mcp::SessionToolGate::load(db, project, session, canonical, antigravity, true)?;
        available.tools.extend(gate.listed_session_tools());
    }
    // A saved connection the user took away from the AI since leaves the server with nothing to answer.
    if attached.is_none_or(|a| a.db) && crate::database::mcp::offered_in(db, &ai)? {
        available.tools.extend(crate::database::mcp::tool_names().into_iter().filter(|n| crate::database::mcp::tool_listed(&ai, n)));
    }
    Ok(available)
}

/// The entry for this turn of a project chat that is given PPM's tool servers.
pub(crate) async fn entry_for_turn(
    server: &crate::Server,
    provider: &str,
    project: &str,
    session: &str,
    attached: Option<Attached>,
) -> Option<String> {
    let canonical = server.chats.canonical_of(session);
    let (provider, project, session) = (provider.to_owned(), project.to_owned(), session.to_owned());
    match crate::api::db(server.clone(), move |db| available_in(db, &provider, &project, &session, &canonical, attached)).await {
        Ok(available) => render(&available),
        Err(e) => {
            log_warn!("chat", "could not build the PPM features entry: {}", e.1);
            None
        }
    }
}

#[cfg(test)]
#[path = "feature_hints_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "feature_hints_e2e_tests.rs"]
mod e2e_tests;

#[cfg(all(test, unix))]
#[path = "feature_hints_lifecycle_tests.rs"]
mod lifecycle_tests;
