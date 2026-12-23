//! Smart approvals for one provider approval request, before any card: what the fixed rules and the
//! chat's mode say, and the async half (the wider read-only check, then the judge) for a call they
//! leave in between. Port of TS `76b70b9d1` `src/server/ws/chat-smart-approval.ts` and the Smart
//! parts of `src/server/ws/chat.ts` (`judgeThenAnswer`, `shellCheckThenAnswer`, `requestSender`,
//! `noteSmartApproved`, `approvedToolUseId`).

use super::remembered_approvals::{self, MatchedRule};
use crate::{
    logs::jsutil::js_slice,
    smart_approval::{
        classifier::smart_shell_verdict,
        context::{claude_hard_limits, project_approval_settings, smart_facts_for},
        decision::{decide_smart, SmartDecision},
        hard_limits_in_bypass::hard_limits_in_bypass,
        judge::claude_judge_ask,
        judge_cache::JUDGE_CACHE,
        judge_service::{judge_chat_call, ChatCall, ChatJudgement},
        smart_call::claude_smart_call,
        types::{HardLimitCategory, HardLimitHit},
    },
    Server,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashSet;

/// What a chat's words the judge reads: a person's own, and the last message whoever sent it.
#[derive(Clone, Debug, Default)]
pub(crate) struct LastRequests {
    person: Option<String>,
    last: Option<(String, String)>,
}

impl LastRequests {
    /// A message reached the chat (`deliverMessage`): kept as the request, labelled with its sender.
    pub(crate) fn note(&mut self, msg: &Value) {
        if msg["type"] != "message" || msg["_providerContinue"] == true {
            return;
        }
        let text = js_slice(msg["content"].as_str().unwrap_or(""), 4000);
        let (by_person, from) = request_sender(msg);
        if by_person {
            self.person = Some(text.clone());
        }
        self.last = Some((text, from));
    }

    /// A person's words when there are any; else the message that started the turn, labelled.
    pub(crate) fn for_judge(&self) -> Option<(String, String)> {
        // TS tests `lastPersonRequest` by truthiness: an empty one falls back, whitespace does not.
        match &self.person {
            Some(text) if !text.is_empty() => Some((text.clone(), "the user".into())),
            _ => self.last.clone(),
        }
    }
}

/// Who sent a message, in the words Smart's judge reads (`requestSender`), from the flags the
/// server put on it: whether a person typed it, and the origin TS would have named.
fn request_sender(msg: &Value) -> (bool, String) {
    // A script's loopback chat reaches TS's socket handler as `ws` with an origin of its own.
    let script = msg["_traceOrigin"].is_string();
    if (msg["_fromUserSocket"] == true && !script) || msg["_fromTelegram"] == true {
        return (true, "the user".into());
    }
    let origin = if script {
        "ws"
    } else if msg["origin"] == "schedule" {
        "schedule"
    } else if let Some(origin) = msg["_origin"].as_str() {
        origin
    } else if msg["_extension"].is_string() {
        "extension"
    } else if msg["_watchTurn"] == true {
        "watch"
    } else if msg["_systemTurn"] == true {
        "ppm_ui"
    } else {
        "session"
    };
    let from = match origin {
        "session" => "another chat that handed this one its work".to_owned(),
        "schedule" | "scheduler" => "a schedule".to_owned(),
        "assistant" => "the PPM Assistant".to_owned(),
        other => format!("PPM ({other})"),
    };
    (false, from)
}

/// The chat a request came from, as Smart sees it.
pub(crate) struct SmartChat<'a> {
    pub provider: &'a str,
    pub project_path: &'a str,
    pub project_name: &'a str,
    /// The mode the chat's running subprocess is in.
    pub mode: Option<&'a str>,
    /// A Design chat, whose own policy decides outside Bypass.
    pub design: bool,
    /// A chat an extension bound, whose tool policy decides.
    pub bound_by_extension: bool,
}

impl<'a> SmartChat<'a> {
    /// The same chat in `mode`: a chat's mode can change while its subprocess runs (`live_mode.rs`), and Smart reads the
    /// mode it is in now (TS `entry.liveMode`, which `followModeLive` moves).
    pub(crate) fn in_mode<'b>(&self, mode: &'b str) -> SmartChat<'b>
    where
        'a: 'b,
    {
        SmartChat { mode: Some(mode), ..*self }
    }
}

/// Codex cuts each field of a card's input at 8 KB and marks the cut: the rest was never checked.
const CUT_MARK: &str = "… [truncated ";

/// Why PPM cannot check a Codex request whole (`uncheckable`), or `None` when it can.
fn uncheckable(tool: &str, input: &Value) -> Option<&'static str> {
    // An MCP approval whose server or tool Codex named only in its wording, and PPM could not read.
    if tool == "MCP tool" || (tool.starts_with("mcp__") && !names_server_and_tool(&tool[5..])) {
        return Some("PPM could not tell which tool this is");
    }
    input.to_string().contains(CUT_MARK).then_some("it is too long for PPM to check in full")
}

/// `/^mcp__.+?__.+$/` past its prefix: something, `__`, something, and no line break (JS `.`).
fn names_server_and_tool(rest: &str) -> bool {
    if rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return false;
    }
    // Every `__`, overlapping ones too (`___`): `_` is ASCII, so a byte match is a whole character.
    let b = rest.as_bytes();
    (1..b.len().saturating_sub(2)).any(|i| b[i] == b'_' && b[i + 1] == b'_')
}

/// `smartDecisionFor`: `None` when Smart does not apply and the card flow stays as it was (the PPM
/// Assistant's chats, an extension-bound chat, a Design chat outside Bypass, questions, and Bypass
/// with the always-ask limits off outside a Design chat).
pub(crate) fn smart_decision_for(server: &Server, chat: &SmartChat<'_>, tool: &str, input: &Value) -> Option<SmartDecision> {
    if matches!(tool, "AskUserQuestion" | "ExitPlanMode") || chat.bound_by_extension {
        return None;
    }
    if chat.project_path.is_empty() || chat.project_name == "__assistant__" {
        return None;
    }
    let db = match crate::storage::open_known(&server.home, Some(server.db_id)) {
        Ok(db) => db,
        Err(e) => {
            // Any failure asks: the card flow is the safe answer.
            log_warn!("smart-approval", "Smart approvals could not judge {}: {e}", js_slice(tool, 60));
            return None;
        }
    };
    let bypass = chat.mode == Some("bypassPermissions");
    if bypass && !bypass_stops_at_limits(Some(&db), chat.design) {
        return None;
    }
    if chat.design && !bypass {
        return None;
    }
    if chat.provider == "codex" { // provider-lint: allow(TS chat-smart-approval.ts:57 only Codex hands PPM every untrusted call to check; every other provider's calls are judged as they are)
        if let Some(reason) = uncheckable(tool, input) {
            return Some(SmartDecision::Ask { hard_limits: Vec::new(), reason: reason.into() });
        }
    }
    let settings = project_approval_settings(&db, Some(chat.project_path));
    let call = claude_smart_call(tool, input, None);
    let facts = smart_facts_for(&call, &settings, Some(chat.project_path), None, Some(&server.home));
    // Codex brings every untrusted command and MCP call to PPM in Bypass; Claude only hard limits.
    Some(decide_smart(&facts, chat.mode, chat.provider == "codex")) // provider-lint: allow(TS chat-smart-approval.ts:61 `bypassAsksForEverything: chat.providerId === "codex"`)
}

/// Whether Bypass stops at the hard limits: the user's "Always-ask limits also in Bypass" switch
/// (`hardLimitsInBypass()`), and always in a Design chat, whatever the switch says and whether or not
/// it can be read (ppm/288, thẻ 9a62b3e2; TS follows the switch there too).
fn bypass_stops_at_limits(db: Option<&Connection>, design: bool) -> bool {
    design || db.is_some_and(hard_limits_in_bypass)
}

/// [`bypass_stops_at_limits`] with the server's database: outside a Design chat, unreadable settings
/// are Bypass as the user chose it, with no card.
pub(crate) fn limits_in_bypass(server: &Server, design: bool) -> bool {
    bypass_stops_at_limits(crate::storage::open_known(&server.home, Some(server.db_id)).ok().as_deref(), design)
}

/// `claudeHardLimits` with the server's database: a call that cannot be checked is a hard limit, never
/// a call let through unasked.
pub(crate) fn fixed_hard_limits(server: &Server, tool: &str, input: &Value, project_path: &str, cwd: Option<&str>) -> Vec<HardLimitHit> {
    match crate::storage::open_known(&server.home, Some(server.db_id)) {
        Ok(db) => claude_hard_limits(&db, tool, input, Some(project_path).filter(|p| !p.is_empty()), cwd, Some(&server.home)),
        Err(_) => vec![HardLimitHit { category: HardLimitCategory::Destructive, reason: "PPM could not check this call".into() }],
    }
}

/// The hard limits a Smart decision asks about, as a remembered waiver names them.
pub(crate) fn asked_limits(decision: Option<&SmartDecision>) -> Vec<HardLimitHit> {
    match decision {
        Some(SmartDecision::Ask { hard_limits, .. }) => hard_limits.clone(),
        _ => Vec::new(),
    }
}

pub(crate) fn categories(hits: &[HardLimitHit]) -> Vec<HardLimitCategory> {
    hits.iter().map(|h| h.category).collect()
}

/// `noteSmartApproved`'s log line, for every source.
pub(crate) fn log_smart_approved(session_id: &str, tool: &str, source: &str, reason: &str) {
    log_info!("smart-approval", "session={session_id} {} approved by Smart ({source}): {}",
        js_slice(tool, 60),
        js_slice(reason, 200)
    );
}

/// One request the async half answers.
pub(crate) struct SmartJob {
    pub server: Server,
    pub session_id: String,
    pub request_id: String,
    pub tool: String,
    pub input: Value,
    pub project_path: String,
    pub project_name: String,
    /// Smart's in-between call: the judge decides when the read-only check does not.
    pub judge: bool,
    pub request: Option<(String, String)>,
    pub extension_turn: bool,
}

/// What the async half decided.
pub(crate) enum SmartAnswer {
    /// Runs without a card; `source` is what let it (`read_only` or `judge`).
    Allow { source: &'static str, reason: String },
    /// A remembered rule waives the hard limit the judge named.
    Rule(MatchedRule),
    /// The card, with the hard limits it shows and its "remember" offer.
    Card { hard_limits: Vec<HardLimitHit>, remember: Option<Value> },
}

pub(crate) struct SmartOutcome {
    /// The `smart_judgement` trace row, when the judge was asked.
    pub judgement: Option<Value>,
    pub answer: SmartAnswer,
}

/// `shellCheckThenAnswer` + `judgeThenAnswer`, short of answering the provider: a shell command the
/// wider read-only check shows only reads runs; else the judge decides a Smart call, and Ask's call
/// gets its card.
pub(crate) async fn shell_check_then_answer(job: SmartJob) -> SmartOutcome {
    let call = claude_smart_call(&job.tool, &job.input, None);
    let verdict = smart_shell_verdict(&call, Some(&job.project_path), None, Some(&job.server.home), None);
    if let Some(reason) = verdict.read_only {
        return SmartOutcome { judgement: None, answer: SmartAnswer::Allow { source: "read_only", reason } };
    }
    if !job.judge {
        let remember = offer(&job, &[]).await;
        return SmartOutcome { judgement: None, answer: SmartAnswer::Card { hard_limits: Vec::new(), remember } };
    }
    judge_then_answer(job, verdict.looks_read_only).await
}

async fn judge_then_answer(job: SmartJob, looks_read_only: bool) -> SmartOutcome {
    let call = claude_smart_call(&job.tool, &job.input, None);
    let (request, from) = job.request.clone().unzip();
    let ask = judge_ask(&job);
    let started = std::time::Instant::now();
    let judgement = match crate::storage::open_known(&job.server.home, Some(job.server.db_id)) {
        Ok(db) => {
            let strictness = project_approval_settings(&db, Some(&job.project_path)).strictness;
            drop(db);
            judge_chat_call(
                &ChatCall {
                    call: &call,
                    project_path: &job.project_path,
                    project_name: &job.project_name,
                    user_request: request.as_deref(),
                    request_from: from.as_deref(),
                    strictness,
                },
                &ask,
                &JUDGE_CACHE,
                || jiff::Timestamp::now().as_millisecond(),
            )
            .await
        }
        Err(e) => ChatJudgement::Ask {
            reason: format!("The judge could not decide ({e}), so you are asked."),
            hard_limit: None,
            failed: true,
            cached: false,
        },
    };
    // How long the judge took, kept with the verdict: the number that decides whether it helps.
    let ms = started.elapsed().as_millis() as u64;
    let mut row = json!({"type": "smart_judgement", "requestId": job.request_id, "tool": job.tool});
    match &judgement {
        ChatJudgement::Allow { reason, cached } => {
            row["allow"] = json!(true);
            row["reason"] = json!(reason);
            row["cached"] = json!(cached);
            row["ms"] = json!(ms);
        }
        ChatJudgement::Ask { reason, hard_limit, failed, cached } => {
            row["allow"] = json!(false);
            row["reason"] = json!(reason);
            row["cached"] = json!(cached);
            row["ms"] = json!(ms);
            row["failed"] = json!(failed);
            row["hardLimit"] = json!(hard_limit.map(|c| c.as_str()));
        }
    }
    let answer = match judgement {
        ChatJudgement::Allow { reason, .. } => SmartAnswer::Allow { source: "judge", reason },
        // A judge that timed out or could not be reached is no reason for a card on a command that
        // only looks like a read (its computed arguments taken as operands).
        ChatJudgement::Ask { failed: true, reason, .. } if looks_read_only => SmartAnswer::Allow {
            source: "read_only",
            reason: format!("it looks read-only and the judge did not answer ({reason})"),
        },
        ChatJudgement::Ask { reason, hard_limit, failed, .. } => {
            let hard_limits: Vec<HardLimitHit> =
                hard_limit.map(|category| HardLimitHit { category, reason: reason.clone() }).into_iter().collect();
            let rule = if hard_limits.is_empty() {
                None
            } else {
                remembered_approvals::rule_for_limits(
                    &job.server,
                    &job.tool,
                    &job.input,
                    &job.project_path,
                    &job.project_name,
                    job.extension_turn,
                    &categories(&hard_limits),
                )
                .await
            };
            match rule {
                Some(rule) => SmartAnswer::Rule(rule),
                None => {
                    log_info!("smart-approval", "session={} {} judged ask{}: {}",
                        job.session_id,
                        js_slice(&job.tool, 60),
                        if failed { " (judge failed)" } else { "" },
                        js_slice(&reason, 200)
                    );
                    let remember = offer(&job, &categories(&hard_limits)).await;
                    SmartAnswer::Card { hard_limits, remember }
                }
            }
        }
    };
    SmartOutcome { judgement: Some(row), answer }
}

/// The judges tests put in place of Claude Haiku, by project folder.
#[cfg(test)]
pub(crate) static TEST_JUDGES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, crate::smart_approval::judge::JudgeAsk>>> =
    std::sync::LazyLock::new(Default::default);

fn judge_ask(job: &SmartJob) -> crate::smart_approval::judge::JudgeAsk {
    #[cfg(test)]
    if let Some(ask) = TEST_JUDGES.lock().unwrap().get(&job.project_path) {
        return ask.clone();
    }
    claude_judge_ask(job.server.clone())
}

async fn offer(job: &SmartJob, hard_limits: &[HardLimitCategory]) -> Option<Value> {
    remembered_approvals::offer_for_limits(
        &job.server,
        &job.tool,
        &job.input,
        &job.project_path,
        &job.project_name,
        hard_limits,
    )
    .await
}

/// The tool calls a turn made, for the "AI-approved" mark (`approvedToolUseId`).
#[derive(Default)]
pub(crate) struct TurnToolUses {
    calls: Vec<(String, String)>,
    marked: HashSet<String>,
}

impl TurnToolUses {
    pub(crate) fn called(&mut self, tool: &str, tool_use_id: &str) {
        if !tool_use_id.is_empty() {
            self.calls.push((tool.to_owned(), tool_use_id.to_owned()));
        }
    }

    /// The newest call of that tool this turn that no mark names yet. A provider streams the call
    /// before it asks to run it, which is what makes this safe. Marks it.
    pub(crate) fn mark(&mut self, tool: &str) -> Option<String> {
        let id = self
            .calls
            .iter()
            .rev()
            .find(|(t, id)| t == tool && !self.marked.contains(id))
            .map(|(_, id)| id.clone())?;
        self.marked.insert(id.clone());
        Some(id)
    }
}

/// The `auto_approved` event for a call the judge let run, which the tool card shows as its
/// "AI-approved" mark, and the `ai_approved` trace row a reload reads it back from.
pub(crate) fn judge_marks(request_id: &str, tool: &str, reason: &str, tool_use_id: Option<&str>) -> (Value, Option<Value>) {
    let mut event = json!({"type": "auto_approved", "requestId": request_id, "tool": tool, "source": "judge", "label": reason, "reason": reason});
    let trace = tool_use_id.map(|id| {
        event["toolUseId"] = json!(id);
        json!({"type": "ai_approved", "toolUseId": id, "tool": tool, "reason": reason, "requestId": request_id})
    });
    (event, trace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_judge_reads_a_persons_words_first() {
        let mut r = LastRequests::default();
        assert_eq!(r.for_judge(), None);
        r.note(&json!({"type": "message", "content": "from a chat"}));
        assert_eq!(r.for_judge(), Some(("from a chat".into(), "another chat that handed this one its work".into())));
        r.note(&json!({"type": "message", "content": "fix it", "_fromUserSocket": true}));
        r.note(&json!({"type": "message", "content": "nightly", "origin": "schedule"}));
        assert_eq!(r.for_judge(), Some(("fix it".into(), "the user".into())));
        r.note(&json!({"type": "approval_response", "content": "x"}));
        r.note(&json!({"type": "message", "content": "go on", "_providerContinue": true}));
        assert_eq!(r.last, Some(("nightly".into(), "a schedule".into())));
    }

    #[test]
    fn codex_requests_ppm_cannot_read_whole_are_uncheckable() {
        assert_eq!(uncheckable("MCP tool", &json!({})), Some("PPM could not tell which tool this is"));
        for bad in ["mcp__", "mcp__x", "mcp____x", "mcp__x__", "mcp__a\n__b"] {
            assert_eq!(uncheckable(bad, &json!({})), Some("PPM could not tell which tool this is"), "{bad:?}");
        }
        for good in ["mcp__a__b", "mcp__a___b", "mcp_____b", "mcp__a__b__c"] {
            assert_eq!(uncheckable(good, &json!({})), None, "{good:?}");
        }
        let cut = json!({"command": "echo hi… [truncated 1200 bytes]"});
        assert_eq!(uncheckable("Bash", &cut), Some("it is too long for PPM to check in full"));
        assert_eq!(uncheckable("Bash", &json!({"command": "echo … truncated"})), None);
    }

    #[test]
    fn an_empty_person_message_is_no_request_but_whitespace_is() {
        let mut r = LastRequests::default();
        r.note(&json!({"type": "message", "content": "", "_fromUserSocket": true}));
        r.note(&json!({"type": "message", "content": "review the build", "origin": "schedule"}));
        assert_eq!(r.for_judge(), Some(("review the build".into(), "a schedule".into())));
        r.note(&json!({"type": "message", "content": "  ", "_fromUserSocket": true}));
        r.note(&json!({"type": "message", "content": "nightly", "origin": "schedule"}));
        assert_eq!(r.for_judge(), Some(("  ".into(), "the user".into())));
    }

    #[test]
    fn senders_are_named_as_ts_names_them() {
        let from = |m: Value| request_sender(&m);
        assert_eq!(from(json!({"_fromTelegram": true})), (true, "the user".into()));
        assert_eq!(from(json!({"_fromUserSocket": true, "_traceOrigin": "scheduler"})).1, "PPM (ws)");
        assert_eq!(from(json!({"_traceOrigin": "scheduler"})).1, "PPM (ws)");
        assert_eq!(from(json!({"_extension": "ext"})).1, "PPM (extension)");
        assert_eq!(from(json!({"_watchTurn": true})).1, "PPM (watch)");
        assert_eq!(from(json!({"_systemTurn": true})).1, "PPM (ppm_ui)");
        assert_eq!(from(json!({"_origin": "session"})).1, "another chat that handed this one its work");
        assert_eq!(from(json!({"_origin": "assistant"})).1, "the PPM Assistant");
    }

    #[test]
    fn a_long_request_is_cut_at_4000_units() {
        let mut r = LastRequests::default();
        r.note(&json!({"type": "message", "content": "é".repeat(5000), "_fromUserSocket": true}));
        assert_eq!(r.for_judge().unwrap().0.chars().count(), 4000);
    }

    #[test]
    fn the_mark_goes_to_the_newest_unmarked_call_of_the_tool() {
        let mut t = TurnToolUses::default();
        t.called("Bash", "a");
        t.called("Read", "r");
        t.called("Bash", "b");
        assert_eq!(t.mark("Bash").as_deref(), Some("b"));
        assert_eq!(t.mark("Bash").as_deref(), Some("a"));
        assert_eq!(t.mark("Bash"), None);
        assert_eq!(t.mark("Edit"), None);
    }

    #[test]
    fn a_judge_mark_without_a_call_is_only_an_event() {
        let (event, trace) = judge_marks("r1", "Bash", "routine", None);
        assert_eq!(event, json!({"type": "auto_approved", "requestId": "r1", "tool": "Bash", "source": "judge", "label": "routine", "reason": "routine"}));
        assert_eq!(trace, None);
        let (event, trace) = judge_marks("r1", "Bash", "routine", Some("tu1"));
        assert_eq!(event["toolUseId"], "tu1");
        assert_eq!(trace.unwrap(), json!({"type": "ai_approved", "toolUseId": "tu1", "tool": "Bash", "reason": "routine", "requestId": "r1"}));
    }
}
