//! The rest of Settings → AI Provider and Tools for the PPM Assistant: the memory guard, resume recovery, the new chat
//! provider, Claude's built-in cron tools, next-message suggestions, and each provider's limits and switches.
//! Every write is the pane's own route (`PUT /api/settings/ai`, `PUT /api/settings/next-message-suggestions`).
//!
//! Protection: anything that lets chats run longer, spend more or reach more unasked asks with a card even in Full
//! mode (raising a turn, budget or memory limit, setting a guard to 0, switching on agent teams, the 1M context,
//! inherited MCP servers or suggestions); tightening needs no card in Full mode. A provider's Additional Instructions
//! are text every chat of that provider trusts, so they always ask. The base URL is refused (`settings_refused.rs`).
use super::settings_catalog::{Entry, Spec};
use super::settings_entries::{ai, put, Base};
use rusqlite::Connection;
use serde_json::{json, Value};

const PROVIDER: &str = "ai-provider";
const MORE_UNASKED: &str = "It lets chats run longer, spend more or reach more without asking you";
const GUARD_WEAKER: &str = "It weakens a guard that keeps the machine from running out of memory";
const TRUSTED: &str = "It is text every chat of this provider trusts as the user's own";

fn n(v: &Value) -> Option<f64> {
    v.as_f64()
}
/// 0 means "no limit" for these numbers: going to 0, or up, loosens.
fn raised_or_unlimited(before: &Value, after: &Value) -> bool {
    match (n(before), n(after)) {
        (Some(b), Some(a)) => (a == 0.0 && b != 0.0) || (b != 0.0 && a > b),
        (_, Some(a)) => a == 0.0,
        _ => false,
    }
}
/// A guard threshold: lowering it (0 = off) weakens the guard.
fn lowered(before: &Value, after: &Value) -> bool {
    matches!((n(before), n(after)), (Some(b), Some(a)) if a < b)
}
/// An optional budget: removing it (`null`) or raising it loosens.
fn budget_loosened(before: &Value, after: &Value) -> bool {
    match (n(before), n(after)) {
        (Some(b), Some(a)) => a > b,
        (Some(_), None) => true,
        _ => false,
    }
}
/// The memory guard's numbers as the server resolves them, defaults included.
fn guard(db: &Connection) -> crate::memory_guard::config::MemoryGuardSettings {
    crate::memory_guard::config::memory_guard_settings(&ai(db))
}
fn switched_on(_: &Value, after: &Value) -> bool {
    after == &json!(true)
}
fn top(key: &'static str) -> impl Fn(&Connection, &Value) -> super::settings_catalog::WriteCall + Send + Sync {
    move |_, v| put("/api/settings/ai", json!({ key: v }))
}

pub(super) fn ai_more_rows(db: &Connection) -> Vec<Entry> {
    let mut out = vec![
        Base::card("ai.codex_cli_version", PROVIDER, "Codex CLI version (path rolls back to PATH)", Spec::Text { max_length: 32, multiline: false })
            .with(|db| ai(db)["codex_cli_version"].as_str().map(|v| json!(v)).unwrap_or(json!(crate::codex::managed::DEFAULT_VERSION)), top("codex_cli_version"))
            .reason("It installs and changes the executable used by new Codex chats"),
        Base::card("ai.codex_media_enabled", PROVIDER, "Codex audio and video attachments", Spec::Boolean)
            .with(|db| json!(ai(db)["codex_media_enabled"] != false), top("codex_media_enabled"))
            .reason("It changes whether attachments are sent to the model as audio and sampled frames"),
        Base::direct("ai.codex_media_frame_cap", PROVIDER, "Codex video frame cap", Spec::Int { min: 1, max: 120, unit: Some("frames") })
            .with(|db| json!(ai(db)["codex_media_frame_cap"].as_u64().unwrap_or(40)), top("codex_media_frame_cap")),
        Base::direct("ai.new_chat_provider_mode", PROVIDER, "AI Provider → New chat provider", Spec::Enum {
            values: vec!["default".into(), "follow-focus".into()],
            labels: &[("default", "Always the default provider"), ("follow-focus", "The provider of the chat in focus")],
        })
        .with(|db| ai(db)["new_chat_provider_mode"].as_str().map(|s| json!(s)).unwrap_or(json!("follow-focus")), top("new_chat_provider_mode")),
        Base::direct("ai.resume_recovery", PROVIDER, "AI Provider → Recover a chat Claude Code no longer has", Spec::Boolean)
            .with(|db| json!(ai(db)["resume_recovery"] != false), top("resume_recovery")),
        Base::direct("ai.hide_builtin_cron", "tools", "Tools → Hide Claude's built-in cron tools", Spec::Boolean)
            .with(|db| json!(ai(db)["hide_builtin_cron"] != false), top("hide_builtin_cron")),
        Base::direct("ai.memory_warn_free_gb", PROVIDER, "AI Provider → Warn when free memory falls under (0 = never)", Spec::Int { min: 0, max: 512, unit: Some("GB") })
            .with(|db| json!(guard(db).warn_free_gb), top("memory_warn_free_gb")),
        Base::direct("ai.memory_block_free_gb", PROVIDER, "AI Provider → Hold heavy commands while free memory is under (0 = never)", Spec::Int { min: 0, max: 512, unit: Some("GB") })
            .with(|db| json!(guard(db).block_free_gb), top("memory_block_free_gb"))
            .when(lowered, "when it lowers the threshold")
            .reason(GUARD_WEAKER),
        // The machine-wide heavy-job queue (`memory_guard::heavy_queue`): on, one job at a time, unless the user changed it.
        Base::direct("ai.heavy_queue_enabled", PROVIDER, "AI Provider → Queue heavy jobs (tests, builds)", Spec::Boolean)
            .with(|db| json!(crate::memory_guard::heavy_queue::heavy_queue_enabled_from_ai(&ai(db))), top("heavy_queue_enabled"))
            .when(|_, after| after == &json!(false), "when it switches the queue off")
            .reason(GUARD_WEAKER),
        Base::direct("ai.heavy_max_parallel", PROVIDER, "AI Provider → Heavy jobs at once (0 = no limit)", Spec::Int { min: 0, max: 8, unit: Some("jobs") })
            .with(|db| json!(crate::memory_guard::heavy_queue::heavy_max_parallel_from_ai(&ai(db))), top("heavy_max_parallel"))
            .when(raised_or_unlimited, "when it raises the limit or takes it away")
            .reason(GUARD_WEAKER),
        Base::direct("ai.idle_cli_release_minutes", PROVIDER, "AI Provider → Release a quiet chat's subprocess after (0 = never)", Spec::Int { min: 0, max: 10080, unit: Some("minutes") })
            .with(|db| json!(guard(db).idle_cli_release_minutes), top("idle_cli_release_minutes")),
        // PPM's own wakes of quiet chats (ppm/371): read directly, changed only on a card, either way.
        Base::card("ai.stall_wake_minutes", PROVIDER, "AI Provider → Wake a chat on duty that went quiet after (0 = off)", Spec::Int { min: 0, max: 1440, unit: Some("minutes") })
            .with(|db| json!(crate::tasks::child_alerts::wake_settings::read(db).stall_minutes), top("stall_wake_minutes"))
            .reason("It changes when PPM wakes chats that stopped on unfinished work"),
        Base::card("ai.wait_chain_wake_minutes", PROVIDER, "AI Provider → Wake a chat another chat waits on after (0 = off)", Spec::Int { min: 0, max: 1440, unit: Some("minutes") })
            .with(|db| json!(crate::tasks::child_alerts::wake_settings::read(db).wait_chain_minutes), top("wait_chain_wake_minutes"))
            .reason("It changes when PPM wakes chats that leave another chat waiting for an answer"),
        Base::direct("ai.chat_memory_max_gb", PROVIDER, "AI Provider → Memory cap per chat (0 = off)", Spec::Int { min: 0, max: 1024, unit: Some("GB") })
            .with(|db| ai(db)["chat_memory_max_gb"].as_u64().map(|v| json!(v)).unwrap_or(json!(0)), top("chat_memory_max_gb"))
            .when(raised_or_unlimited, "when it raises the cap or switches it off")
            .reason(GUARD_WEAKER),
    ];
    out.extend(machine_guard_rows());
    out.extend(suggestion_rows());
    out.extend(next_step_rows());
    out.extend(provider_rows(db));
    out
}

/// The machine guard (`machine_guard`): which commands PPM refuses for every chat on this machine. Every change asks,
/// in either direction: switching a rule on can stop the work of every running chat, switching it off lets them all
/// reach what it protects.
const GUARD_RULES: &str = "It changes which commands PPM refuses for every chat on this machine";

fn guard_rules(db: &Connection) -> crate::machine_guard::GuardSettings {
    crate::machine_guard::settings_in(db)
}
fn put_guard(field: &'static str) -> impl Fn(&Connection, &Value) -> super::settings_catalog::WriteCall + Send + Sync {
    move |_, v| put("/api/settings/ai", json!({ "machine_guard": { field: v } }))
}

fn machine_guard_rows() -> Vec<Entry> {
    const L: &str = "AI Provider → Machine guard → ";
    vec![
        Base::card("ai.machine_guard.no_native_rust_build", PROVIDER, format!("{L}Refuse native ppm-server builds on this machine"), Spec::Boolean)
            .with(|db| json!(guard_rules(db).no_native_rust_build), put_guard("no_native_rust_build"))
            .reason(GUARD_RULES),
        Base::card("ai.machine_guard.block_ppm_db", PROVIDER, format!("{L}Refuse commands that open PPM's live database or its backups"), Spec::Boolean)
            .with(|db| json!(guard_rules(db).block_ppm_db), put_guard("block_ppm_db"))
            .reason(GUARD_RULES),
        Base::card(
            "ai.machine_guard.allow",
            PROVIDER,
            format!("{L}Commands it lets through (text a command contains)"),
            Spec::StringList { max_items: crate::machine_guard::ALLOW_MAX_ITEMS, max_length: crate::machine_guard::ALLOW_MAX_LENGTH },
        )
        .with(|db| json!(guard_rules(db).allow), put_guard("allow"))
        .reason(GUARD_RULES),
    ]
}

fn suggestion(db: &Connection, field: &str) -> Value {
    crate::suggestions::settings::Settings::of_ai(&ai(db)).to_json()[field].clone()
}
fn put_suggestion(field: &'static str) -> impl Fn(&Connection, &Value) -> super::settings_catalog::WriteCall + Send + Sync {
    move |_, v| put("/api/settings/next-message-suggestions", json!({ field: v }))
}

fn suggestion_rows() -> Vec<Entry> {
    const L: &str = "AI Provider → Suggest my next message → ";
    vec![
        Base::direct("ai.next_message_suggestions.enabled", PROVIDER, format!("{L}On"), Spec::Boolean)
            .with(|db| suggestion(db, "enabled"), put_suggestion("enabled"))
            .when(switched_on, "when it switches suggestions on")
            .reason("It spends money on every turn you type"),
        Base::direct("ai.next_message_suggestions.provider", PROVIDER, format!("{L}Provider"), Spec::Text { max_length: 40, multiline: false })
            .with(|db| suggestion(db, "provider"), put_suggestion("provider")),
        Base::direct("ai.next_message_suggestions.model", PROVIDER, format!("{L}Model"), Spec::Text { max_length: 120, multiline: false })
            .with(|db| suggestion(db, "model"), put_suggestion("model")),
        Base::direct("ai.next_message_suggestions.daily_budget_usd", PROVIDER, format!("{L}Daily cap (0 = no suggestions)"), Spec::Decimal { min: 0.0, max: 100.0, unit: Some("USD"), unset: None })
            .with(|db| suggestion(db, "daily_budget_usd"), put_suggestion("daily_budget_usd"))
            .when(|b, a| matches!((n(b), n(a)), (Some(b), Some(a)) if a > b), "when it raises the cap")
            .reason("It lets suggestions spend more each day"),
        Base::direct("ai.next_message_suggestions.telegram", PROVIDER, format!("{L}Button on Telegram"), Spec::Boolean)
            .with(|db| suggestion(db, "telegram"), put_suggestion("telegram")),
        Base::direct("ai.next_message_suggestions.claude_native", PROVIDER, format!("{L}Use Claude's own suggestions"), Spec::Boolean)
            .with(|db| suggestion(db, "claude_native"), put_suggestion("claude_native")),
    ]
}

/// The next-step box's fallback (ppm/155), as `GET /api/settings/next-step` resolves it.
fn next_step_fallback(db: &Connection) -> crate::next_step::FallbackSettings {
    crate::next_step::fallback_from_ai(&ai(db))
}
fn put_next_step(field: &'static str) -> impl Fn(&Connection, &Value) -> super::settings_catalog::WriteCall + Send + Sync {
    move |_, v| put("/api/settings/next-step", json!({ field: v }))
}

/// The box's own switch is the tool's (`ai.ppm_tools.next_step`, from `chat/tool-names.json`); these are its fallback's.
fn next_step_rows() -> Vec<Entry> {
    const L: &str = "AI Provider → Next-step box → ";
    vec![
        Base::direct("ai.next_step_fallback.enabled", PROVIDER, format!("{L}Fill the box when the AI did not"), Spec::Boolean)
            .with(|db| json!(next_step_fallback(db).enabled), put_next_step("fallback"))
            .when(switched_on, "when it switches the fallback on")
            .reason("It spends money with nobody watching, after turns that end on a question"),
        Base::direct(
            "ai.next_step_fallback.daily_budget_usd",
            PROVIDER,
            format!("{L}Fallback's daily cap"),
            Spec::Decimal { min: crate::suggestions::settings::DAILY_BUDGET_USD.0, max: crate::suggestions::settings::DAILY_BUDGET_USD.1, unit: Some("USD"), unset: None },
        )
        .with(|db| json!(next_step_fallback(db).daily_budget_usd), put_next_step("daily_budget_usd"))
        .when(|b, a| matches!((n(b), n(a)), (Some(b), Some(a)) if a > b), "when it raises the cap")
        .reason("It lets the fallback spend more each day"),
    ]
}

fn provider_rows(db: &Connection) -> Vec<Entry> {
    let settings = ai(db);
    let Some(providers) = settings["providers"].as_object() else { return vec![] };
    let mut out = vec![];
    for (id, p) in providers {
        let name = match id.as_str() {
            "claude" => "Claude".to_owned(),
            "codex" => "Codex".to_owned(),
            other => other.to_owned(),
        };
        let field = |field: &'static str, default: Value| {
            let id = id.clone();
            move |db: &Connection| {
                let v = ai(db)["providers"][&id][field].clone();
                if v.is_null() { default.clone() } else { v }
            }
        };
        let set = |field: &'static str| {
            let id = id.clone();
            move |_: &Connection, v: &Value| put("/api/settings/ai", json!({"providers":{id.clone():{field:v}}}))
        };
        let key = |f: &str| format!("ai.providers.{id}.{f}");
        let label = |l: &str| format!("AI Provider → {name} → {l}");
        if p["type"] == "agent-sdk" {
            out.push(
                Base::direct(key("max_turns"), PROVIDER, label("Max turns (0 = no limit)"), Spec::Int { min: 0, max: 1000, unit: Some("turns") })
                    .with(field("max_turns", json!(0)), set("max_turns"))
                    .when(raised_or_unlimited, "when it raises the limit or removes it")
                    .reason(MORE_UNASKED),
            );
            out.push(
                Base::direct(key("max_budget_usd"), PROVIDER, label("Max budget per turn"), Spec::Decimal { min: 0.01, max: 50.0, unit: Some("USD"), unset: Some("No budget") })
                    .with(field("max_budget_usd", Value::Null), set("max_budget_usd"))
                    .when(budget_loosened, "when it raises the budget or removes it")
                    .reason(MORE_UNASKED),
            );
            out.push(
                Base::direct(key("thinking_budget_tokens"), PROVIDER, label("Thinking budget (0 = the model's own)"), Spec::Int { min: 0, max: 1_000_000, unit: Some("tokens") })
                    .with(field("thinking_budget_tokens", json!(0)), set("thinking_budget_tokens")),
            );
            for (f, l, default) in [
                ("agent_teams", "Agent teams", false),
                // On unless switched off (`claude_spawn::one_m_switch`): an unsaved switch reads as on.
                ("context_1m", "1M context window", true),
                ("inherit_claude_mcp", "Use Claude Code's own MCP servers", true),
            ] {
                out.push(
                    Base::direct(key(f), PROVIDER, label(l), Spec::Boolean)
                        .with(field(f, json!(default)), set(f))
                        .when(switched_on, "when it switches it on")
                        .reason(MORE_UNASKED),
                );
            }
            out.push(
                Base::card(key("system_prompt"), PROVIDER, label("Additional instructions"), Spec::Text { max_length: 10_000, multiline: true })
                    .with(field("system_prompt", json!("")), set("system_prompt"))
                    .reason(TRUSTED),
            );
        }
        if id == "codex" {
            for (f, l) in [("model_context_window", "Context window"), ("model_auto_compact_token_limit", "Compact the context at")] {
                out.push(
                    Base::direct(key(f), PROVIDER, label(l), Spec::OptionalInt { min: 1, max: 10_000_000, unit: Some("tokens"), unset: "The model's own" })
                        .with(field(f, Value::Null), set(f)),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    fn scratch(ai: Value) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
        db
    }
    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }
    fn ai_fixture() -> Value {
        json!({"providers":{"claude":{"type":"agent-sdk","max_turns":1000},"codex":{"type":"cli","cli_command":"codex"}},"memory_block_free_gb":10})
    }

    #[test]
    fn the_rows_read_the_stored_values_and_write_the_panes_routes() {
        let db = scratch(ai_fixture());
        assert_eq!((entry(&db, "ai.providers.claude.max_turns").read)(&db), json!(1000));
        assert_eq!((entry(&db, "ai.providers.claude.inherit_claude_mcp").read)(&db), json!(true));
        assert_eq!((entry(&db, "ai.providers.claude.max_budget_usd").read)(&db), Value::Null);
        assert_eq!((entry(&db, "ai.providers.claude.system_prompt").write)(&db, &json!("Be brief")).body, json!({"providers":{"claude":{"system_prompt":"Be brief"}}}));
        assert_eq!((entry(&db, "ai.providers.codex.model_context_window").read)(&db), Value::Null);
        assert!(matches!(lookup(&db, "ai.providers.codex.max_turns"), Lookup::Unknown), "Codex has no turn limit");
        assert_eq!((entry(&db, "ai.next_message_suggestions.daily_budget_usd").write)(&db, &json!(0.5)).path, "/api/settings/next-message-suggestions");
        assert_eq!((entry(&db, "ai.memory_block_free_gb").read)(&db), json!(10.0));
        assert_eq!((entry(&db, "ai.hide_builtin_cron").write)(&db, &json!(false)).body, json!({"hide_builtin_cron":false}));
        assert!(matches!(lookup(&db, "ai.providers.claude.base_url"), Lookup::Refused(_)), "the base URL is refused");
    }

    #[test]
    fn loosening_asks_with_a_card_and_the_instructions_always_ask() {
        let db = scratch(ai_fixture());
        assert_eq!(change_tier(&entry(&db, "ai.codex_cli_version"), &json!("0.177.4"), &json!("path")), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.codex_media_enabled"), &json!(false), &json!(true)), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.codex_media_frame_cap"), &json!(40), &json!(20)), Tier::Direct);
        let turns = entry(&db, "ai.providers.claude.max_turns");
        assert_eq!(change_tier(&turns, &json!(1000), &json!(0)), Tier::Card, "0 is no limit");
        assert_eq!(change_tier(&turns, &json!(100), &json!(200)), Tier::Card);
        assert_eq!(change_tier(&turns, &json!(200), &json!(100)), Tier::Direct);
        assert_eq!(change_tier(&turns, &json!(0), &json!(100)), Tier::Direct, "any limit is tighter than none");
        let budget = entry(&db, "ai.providers.claude.max_budget_usd");
        assert_eq!(change_tier(&budget, &json!(5), &Value::Null), Tier::Card);
        assert_eq!(change_tier(&budget, &Value::Null, &json!(5)), Tier::Direct);
        assert_eq!(change_tier(&entry(&db, "ai.memory_block_free_gb"), &json!(10), &json!(0)), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.memory_block_free_gb"), &json!(10), &json!(12)), Tier::Direct);
        let parallel = entry(&db, "ai.heavy_max_parallel");
        assert_eq!((parallel.read)(&db), json!(1), "one heavy job at a time unless raised");
        assert_eq!((parallel.write)(&db, &json!(2)).body, json!({"heavy_max_parallel": 2}));
        assert_eq!(change_tier(&parallel, &json!(1), &json!(2)), Tier::Card, "more at once asks");
        assert_eq!(change_tier(&parallel, &json!(3), &json!(1)), Tier::Direct, "fewer at once does not");
        assert_eq!(change_tier(&entry(&db, "ai.chat_memory_max_gb"), &json!(8), &json!(0)), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.chat_memory_max_gb"), &json!(0), &json!(8)), Tier::Direct);
        assert_eq!(change_tier(&entry(&db, "ai.providers.claude.agent_teams"), &json!(false), &json!(true)), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.providers.claude.agent_teams"), &json!(true), &json!(false)), Tier::Direct);
        assert_eq!(change_tier(&entry(&db, "ai.next_message_suggestions.enabled"), &json!(false), &json!(true)), Tier::Card);
        // The next-step box's fallback spends unattended: switching it on or raising its cap asks; the rest does not.
        let fallback = entry(&db, "ai.next_step_fallback.enabled");
        assert_eq!(change_tier(&fallback, &json!(false), &json!(true)), Tier::Card);
        assert_eq!(change_tier(&fallback, &json!(true), &json!(false)), Tier::Direct);
        let cap = entry(&db, "ai.next_step_fallback.daily_budget_usd");
        assert_eq!(change_tier(&cap, &json!(0.25), &json!(1)), Tier::Card);
        assert_eq!(change_tier(&cap, &json!(1), &json!(0.25)), Tier::Direct);
        assert_eq!((fallback.write)(&db, &json!(true)).path, "/api/settings/next-step");
        assert_eq!((fallback.write)(&db, &json!(true)).body, json!({"fallback": true}));
        assert_eq!((fallback.read)(&db), json!(false), "off until someone answers");
        assert_eq!(change_tier(&entry(&db, "ai.providers.claude.system_prompt"), &json!(""), &json!("x")), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.resume_recovery"), &json!(true), &json!(false)), Tier::Direct);
    }

    /// 0 is no limit, the loosest value there is.
    #[test]
    fn taking_the_heavy_job_limit_away_asks_and_any_limit_after_none_does_not() {
        let db = scratch(ai_fixture());
        let parallel = entry(&db, "ai.heavy_max_parallel");
        assert_eq!(change_tier(&parallel, &json!(1), &json!(0)), Tier::Card, "no limit asks");
        assert_eq!(change_tier(&parallel, &json!(0), &json!(2)), Tier::Direct, "a limit after none does not");
        let queue = entry(&db, "ai.heavy_queue_enabled");
        assert_eq!((queue.read)(&db), json!(true), "on when never set");
        assert_eq!((queue.write)(&db, &json!(false)).body, json!({"heavy_queue_enabled": false}));
        assert_eq!(change_tier(&queue, &json!(true), &json!(false)), Tier::Card, "off asks");
        assert_eq!(change_tier(&queue, &json!(false), &json!(true)), Tier::Direct);
        assert_eq!((parallel.read)(&scratch(json!({"heavy_max_parallel": 0}))), json!(0));
        // Keys an older build wrote are not read: the Assistant sees the defaults.
        let legacy = scratch(json!({"heavy_jobs_max": 3, "heavy_gate_enabled": false}));
        assert_eq!(((parallel.read)(&legacy), (queue.read)(&legacy)), (json!(1), json!(true)), "older keys are not read");
    }

    /// "1M context" is on unless switched off (`claude_spawn::one_m_switch`): the Assistant reads an unsaved switch as on,
    /// a saved `false` as off, writes the pane's route, and still asks with a card only to switch it on.
    #[test]
    fn the_1m_switch_reads_on_until_switched_off_and_keeps_its_protection() {
        let db = scratch(ai_fixture());
        let one_m = entry(&db, "ai.providers.claude.context_1m");
        assert_eq!((one_m.read)(&db), json!(true), "never saved: on");
        assert_eq!((one_m.write)(&db, &json!(false)).body, json!({"providers":{"claude":{"context_1m":false}}}));
        assert_eq!(change_tier(&one_m, &json!(false), &json!(true)), Tier::Card);
        assert_eq!(change_tier(&one_m, &json!(true), &json!(false)), Tier::Direct);
        let mut off = ai_fixture();
        off["providers"]["claude"]["context_1m"] = json!(false);
        let db = scratch(off);
        assert_eq!((entry(&db, "ai.providers.claude.context_1m").read)(&db), json!(false), "switched off: off");
    }
}

/// `settings_set` then `settings_undo` through the real routes for two of these rows.
#[cfg(test)]
mod round_trip_tests {
    use crate::assistant::settings_route::in_process;
    use crate::assistant::settings_tools::{apply_set, apply_undo, plan_set, plan_undo, SetPlan, ToolContext};
    use serde_json::json;

    #[tokio::test]
    async fn a_lower_turn_limit_and_a_suggestion_cap_are_set_then_undone() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let db = || crate::storage::open_db_file(&server.home, &server.db_file, Some(server.db_id)).unwrap();
        let ctx = ToolContext { session_id: None, origin: "ppm" };
        let changes = json!({"changes":[
            {"key":"ai.providers.claude.max_turns","value":50},
            {"key":"ai.next_message_suggestions.daily_budget_usd","value":0.25}
        ]});
        let SetPlan::Ready(plan) = plan_set(&db(), &changes).unwrap() else { panic!("nothing to change") };
        assert!(plan.always_ask.is_none(), "a lower turn limit and a lower cap need no card in Full mode");
        let done = apply_set(&server, &in_process(server.clone()), &ctx, &plan, true).await.unwrap();
        assert_eq!(done["outcome"], "changed", "{done}");
        let ai = crate::chat::prepare::config(&db()).unwrap();
        assert_eq!(ai["providers"]["claude"]["max_turns"], json!(50));
        assert_eq!(ai["next_message_suggestions"]["daily_budget_usd"], json!(0.25));

        let id = done["changes"][0]["changeId"].as_i64().unwrap();
        let undo = plan_undo(&db(), &json!({"changeId":id})).unwrap();
        assert!(undo.always_ask.is_some(), "putting the higher turn limit back loosens it: a card");
        apply_undo(&server, &in_process(server.clone()), &ctx, &undo, false).await.unwrap();
        let ai = crate::chat::prepare::config(&db()).unwrap();
        assert_eq!(ai["providers"]["claude"]["max_turns"], json!(1000));
    }
}
