//! What the catalog holds: General, Appearance, Notifications, Storage, File Filters, AI Provider, PPM Assistant
//! (its own settings and its Telegram bridge) and Design. Provider rows are built per call from the providers
//! configured now. Every write is the pane's own route (see `settings_route.rs` for the ones that may be called).
use super::settings::current as assistant_settings;
use super::settings_catalog::{Entry, Lookup, Spec, Tier, WriteCall};
use super::settings_refused::refused_setting;
use super::settings_read::{EFFORTS, INSTRUCTIONS_MAX_CHARS, MANAGER_MODES};
use rusqlite::Connection;
use serde_json::{json, Value};

const PRUNES: &str = "It can delete older history for good";
const PERMISSIONS: &str = "It changes what chats may run without asking";
const TRUSTED_TEXT: &str = "It is text every Assistant session trusts as the user's own";
const ASSISTANT_PERMISSIONS: &str = "It changes what the Assistant itself may do";
const LOWER_WARNS: &str = "A lower limit deletes what is older or larger right away; Undo puts the number back, not what was deleted.";

const LOG_LEVELS: [&str; 5] = ["debug", "info", "warn", "error", "fatal"];
const THEME_STYLES: &[(&str, &str)] = &[("aurora", "Aurora"), ("slate", "Slate"), ("precision", "Precision")];
const THEME_MODES: &[(&str, &str)] = &[("light", "Light"), ("dark", "Dark"), ("system", "Follow the system")];
const MODE_LABELS: &[(&str, &str)] = &[
    ("default", "Ask before risky tools"),
    ("acceptEdits", "Smart"),
    ("plan", "Plan first"),
    ("bypassPermissions", "Bypass permissions — every tool runs unasked"),
];
const PERMISSION_MODES: [&str; 4] = ["default", "acceptEdits", "plan", "bypassPermissions"];
const ASSISTANT_MODE_LABELS: &[(&str, &str)] = &[("full", "Full"), ("ask", "Ask")];
const NOTIFICATION_EVENT_LABELS: [(&str, &str); 11] = [
    ("done", "Chat finished"),
    ("approval_request", "Needs approval"),
    ("question", "AI has a question"),
    ("collab_approval", "Sessions need you"),
    ("schedule", "Scheduled run finished"),
    ("schedule_created", "AI scheduled a prompt"),
    ("jira", "Jira"),
    ("design_review", "Reviewer comments"),
    ("spec_review", "Spec waiting for your approval"),
    ("extension", "Extensions"),
    ("memory", "Low memory"),
];

/// Keys the Assistant's settings route keeps as stored when a body leaves them out, which `write_assistant` therefore
/// leaves out when unchanged. The instructions, providers and MCP servers are kept too when left out (ppm/398), but
/// `write_assistant` still sends them as stored.
const KEPT_WHEN_UNNAMED: [&str; 34] = [
    "digest", "quiet_hours", "timezone", "timezone_secondary", "watched_machines", "manager_default_mode", "manager_template", "restart_news", "waiting_task_reminders", "persona", "auto_readonly_commands", "act_on_own",
    "permission_mode", "db_write_connections", "settings_tools", "main_session", "report_file_dirs", "rule_changes_need_approval", "card_button_ai", "card_lint", "card_weekly_stats", "card_queue",
    "report_expiry_days", "duplicate_card_guard", "duplicate_title_percent", "unattended_budget", "ai_messaging_level", "ai_messaging_per_hour",
    "ai_pair_cap", "ai_pair_cap_assistant", "ai_pair_reopen_minutes",
    "full_mode_uncapped", "full_mode_escalation", "telegram_script_approval",
];

fn row(db: &Connection, key: &str) -> Value {
    crate::notifications::read(db, key).unwrap_or(Value::Null)
}
pub(super) fn ai(db: &Connection) -> Value {
    crate::chat::prepare::config(db).unwrap_or(Value::Null)
}
pub(super) fn put(path: &str, body: Value) -> WriteCall {
    WriteCall { method: "PUT", path: path.into(), body }
}
fn lowered(before: &Value, after: &Value) -> bool {
    matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if a < b)
}
/// A size limit that may be off (`null`): setting one, or lowering the one set, deletes what is over it.
fn cap_tightened(before: &Value, after: &Value) -> bool {
    match (before.as_f64(), after.as_f64()) {
        (Some(b), Some(a)) => a < b,
        (None, Some(_)) => true,
        _ => false,
    }
}
/// Execution modes from the one that asks most to the one that asks least.
fn mode_rank(v: &Value) -> usize {
    ["plan", "default", "acceptEdits", "bypassPermissions"].iter().position(|m| v == &json!(m)).unwrap_or(1)
}
fn looser_mode(before: &Value, after: &Value) -> bool {
    mode_rank(after) > mode_rank(before)
}
/// An id list grows: something that was not in it now is.
fn added_to_list(before: &Value, after: &Value) -> bool {
    let had = before.as_array().cloned().unwrap_or_default();
    after.as_array().is_some_and(|a| a.iter().any(|v| !had.contains(v)))
}
fn lower_warns(_: &Value) -> Option<String> {
    Some(LOWER_WARNS.into())
}
fn list(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).to_owned()).collect()
}
fn provider_name(id: &str) -> String {
    match id {
        "codex" => "Codex".into(),
        "claude" => "Claude".into(),
        other => other.into(),
    }
}

pub(super) struct Base {
    key: String,
    category: &'static str,
    label: String,
    tier: Tier,
    spec: Spec,
}
impl Base {
    pub(super) fn direct(key: impl Into<String>, category: &'static str, label: impl Into<String>, spec: Spec) -> Self {
        Self { key: key.into(), category, label: label.into(), tier: Tier::Direct, spec }
    }
    pub(super) fn card(key: impl Into<String>, category: &'static str, label: impl Into<String>, spec: Spec) -> Self {
        Self { tier: Tier::Card, ..Self::direct(key, category, label, spec) }
    }
    pub(super) fn with(self, read: impl Fn(&Connection) -> Value + Send + Sync + 'static, write: impl Fn(&Connection, &Value) -> WriteCall + Send + Sync + 'static) -> Entry {
        Entry {
            key: self.key, category: self.category, label: self.label, tier: self.tier, card_reason: None, card_when: None, card_when_text: None, spec: self.spec,
            read: Box::new(read), write: Box::new(write), expand: None, validate: None, warn: None, note: None, never: None, never_way: None,
        }
    }
}
impl Entry {
    pub(super) fn reason(mut self, why: &'static str) -> Self {
        self.card_reason = Some(why);
        self
    }
    fn warns(mut self, f: fn(&Value) -> Option<String>) -> Self {
        self.warn = Some(f);
        self
    }
    pub(super) fn never(mut self, f: fn(&Value) -> Option<&'static str>) -> Self {
        self.never = Some(f);
        self
    }
    pub(super) fn reached_by(mut self, way: String) -> Self {
        self.never_way = Some(way);
        self
    }
    pub(super) fn noted(mut self, note: &'static str) -> Self {
        self.note = Some(note);
        self
    }
    pub(super) fn when(mut self, f: impl Fn(&Value, &Value) -> bool + Send + Sync + 'static, text: &'static str) -> Self {
        self.card_when = Some(std::sync::Arc::new(f));
        self.card_when_text = Some(text);
        self
    }
    fn expands(mut self, f: fn(&Value) -> Vec<(String, Value)>) -> Self {
        self.expand = Some(f);
        self
    }
    pub(super) fn validates(mut self, f: impl Fn(&Connection, &Value, &Value) -> Option<String> + Send + Sync + 'static) -> Self {
        self.validate = Some(Box::new(f));
        self
    }
}

const BOOL: fn() -> Spec = || Spec::Boolean;
fn int(min: i64, max: i64, unit: &'static str) -> Spec {
    Spec::Int { min, max, unit: Some(unit) }
}
fn choice(values: Vec<String>, labels: &'static [(&'static str, &'static str)]) -> Spec {
    Spec::Enum { values, labels }
}

fn config_key(key: &'static str) -> impl Fn(&Connection, &Value) -> WriteCall + Send + Sync {
    move |_, v| put("/api/settings/config-key", json!({"key":key,"value":v}))
}

fn theme(db: &Connection) -> Value {
    let t = row(db, "theme");
    if t.is_object() { t } else { json!({"style":"aurora","mode":"system"}) }
}

fn core() -> Vec<Entry> {
    let mut out = vec![
        Base::direct("device_name", "general", "General → Device name", Spec::Text { max_length: 100, multiline: false }).with(
            |db| row(db, "device_name").as_str().map(|s| json!(s)).unwrap_or(json!("")),
            |_, v| put("/api/settings/device-name", json!({"device_name":v})),
        ),
        Base::direct("log_level", "general", "General → Log level", choice(list(&LOG_LEVELS), &[])).with(
            |db| row(db, "log_level").as_str().map(|s| json!(s)).unwrap_or(json!("info")),
            config_key("log_level"),
        ),
        Base::card("auth.enabled", "general", "General → Require login", BOOL())
            .with(|db| json!(row(db, "auth")["enabled"] != false), config_key("auth.enabled"))
            .reason("It changes who can reach PPM")
            .never(|v| (v == &json!(false)).then_some("Only the user switches PPM's login off: anyone who can reach its address could then use it with no password.")),
        Base::direct("theme.style", "appearance", "Appearance → Theme", choice(THEME_STYLES.iter().map(|(k, _)| (*k).to_owned()).collect(), THEME_STYLES)).with(
            |db| theme(db)["style"].clone(),
            |db, v| put("/api/settings/theme", json!({"style":v,"mode":theme(db)["mode"]})),
        )
        .noted("Choosing a built-in theme leaves an imported custom theme; the user picks that again in Settings → Appearance."),
        Base::direct("theme.mode", "appearance", "Appearance → Light or dark", choice(THEME_MODES.iter().map(|(k, _)| (*k).to_owned()).collect(), THEME_MODES)).with(
            |db| theme(db)["mode"].clone(),
            |db, v| {
                let t = theme(db);
                let mut body = json!({"style":t["style"],"mode":v});
                if let Some(id) = t["customThemeId"].as_str().filter(|s| !s.is_empty()) {
                    body["customThemeId"] = json!(id);
                }
                put("/api/settings/theme", body)
            },
        ),
        Base::direct("voice.enabled", "voice", "Voice Input → Voice messages", BOOL()).with(
            |db| json!(crate::voice_settings::read_config(db)["enabled"] == true),
            |_, v| put("/api/speech/voice-settings", json!({"enabled":v})),
        ),
        Base::direct("voice.review_before_send", "voice", "Voice Input → Read the transcript before sending", BOOL()).with(
            |db| crate::voice_settings::read_config(db)["review_before_send"].clone(),
            |_, v| put("/api/speech/voice-settings", json!({"reviewBeforeSend":v})),
        ),
        Base::direct("voice.cleanup_enabled", "voice", "Voice Input → Haiku clean-up (chat box and Telegram)", BOOL())
            .with(
                |db| {
                    let cfg = crate::voice_settings::read_config(db);
                    json!(["composer", "telegram"].iter().all(|s| cfg["transcript_fix"][*s] == "haiku"))
                },
                |_, v| put("/api/speech/voice-settings", json!({"cleanupEnabled":v})),
            )
            .expands(|v| {
                let mode = if v == &json!(true) { "haiku" } else { "hints" };
                vec![
                    ("voice.transcript_fix.composer".into(), json!(mode)),
                    ("voice.transcript_fix.telegram".into(), json!(mode)),
                ]
            }),
    ];
    for (surface, label) in [("composer", "Chat box"), ("telegram", "Telegram")] {
        out.push(
            Base::direct(
                format!("voice.transcript_fix.{surface}"),
                "voice",
                format!("Voice Input → {label} transcript: Haiku clean-up or hints"),
                choice(list(&["haiku", "hints"]), &[("haiku", "Tidied by Claude Haiku"), ("hints", "As heard, with hints")]),
            )
            .with(
                move |db| crate::voice_settings::read_config(db)["transcript_fix"][surface].clone(),
                move |_, v| put("/api/speech/voice-settings", json!({"transcriptFix":{surface:v}})),
            ),
        );
    }
    out.push(
        Base::direct("voice.words", "voice", "Voice Input → Words for every project", Spec::StringList { max_items: 200, max_length: 80 }).with(
            |db| crate::voice_settings::read_config(db)["words"].clone(),
            |_, v| put("/api/speech/voice-settings", json!({"words":v})),
        ),
    );
    for (event, label) in NOTIFICATION_EVENT_LABELS {
        let mut entry = Base::direct(format!("notifications.events.{event}"), "notifications", format!("Notifications → {label}"), BOOL()).with(
            move |db| crate::notifications::settings::resolve(Some(&row(db, "notifications")))["events"][event].clone(),
            move |_, v| put("/api/notifications/settings", json!({"events":{event:v}})),
        );
        // Switching approval alerts off would let a card wait unseen: that direction asks.
        if event == "approval_request" {
            entry = entry.reason("It silences the alert that a card is waiting for you").when(|_, after| after == &json!(false), "when it is switched off");
        }
        out.push(entry);
    }
    for (field, label, spec) in [
        ("delay_seconds", "Notifications → Wait before notifying", int(0, 3600, "seconds")),
        ("telegram", "Notifications → Send to Telegram", BOOL()),
        ("ntfy", "Notifications → Send to ntfy", BOOL()),
    ] {
        let entry = Base::direct(format!("notifications.{field}"), "notifications", label, spec).with(
            move |db| crate::notifications::settings::resolve(Some(&row(db, "notifications")))[field].clone(),
            move |_, v| put("/api/notifications/settings", json!({field:v})),
        );
        // Switching Telegram or ntfy off hides the alert that a card is waiting on that channel.
        out.push(if field == "delay_seconds" {
            entry
        } else {
            entry.when(|_, after| after == &json!(false), "when it switches the channel off").reason("It stops the alerts that a card is waiting for you on that channel")
        });
    }
    out.push(
        Base::direct("ai.leftover_processes_idle_minutes", "ai-provider", "AI Provider → Stop processes a chat left running after (0 = never)", int(0, 1440, "minutes")).with(
            |db| ai(db).get("leftover_processes_idle_minutes").cloned().filter(|v| !v.is_null()).unwrap_or(json!(0)),
            |_, v| put("/api/settings/ai", json!({"leftover_processes_idle_minutes":v})),
        ),
    );
    for (field, label, spec) in [
        ("retention_days", "Storage → Keep session traces for", int(1, 3650, "days")),
        ("max_size_mb", "Storage → Session traces at most", int(50, 102_400, "MB")),
    ] {
        let default = if field == "retention_days" { 30 } else { 500 };
        out.push(
            Base::direct(format!("session_trace.{field}"), "storage", label, spec)
                .with(move |db| row(db, "session_trace").get(field).cloned().filter(|v| !v.is_null()).unwrap_or(json!(default)), move |_, v| put("/api/settings/session-trace", json!({field:v})))
                .reason(PRUNES)
                .when(lowered, "when the limit is lowered")
                .warns(lower_warns),
        );
    }
    for (field, label, spec) in [
        ("retention_days", "Storage → Keep the query log for", int(1, 3650, "days")),
        ("max_size_mb", "Storage → Query log at most", int(10, 102_400, "MB")),
    ] {
        let default = if field == "retention_days" { 30 } else { 500 };
        out.push(
            Base::direct(format!("query_audit.{field}"), "storage", label, spec)
                .with(move |db| row(db, "query_audit").get(field).cloned().filter(|v| !v.is_null()).unwrap_or(json!(default)), move |_, v| put("/api/settings/query-audit", json!({field:v})))
                .reason(PRUNES)
                .when(lowered, "when the limit is lowered")
                .warns(lower_warns),
        );
    }
    {
        use crate::storage_retention::{
            BASELINES_KEY, BASELINE_DAYS_DEFAULT, BASELINE_DAYS_MIN, BASELINE_MB_MIN, CARD_DAYS_DEFAULT, CARD_DAYS_MIN, CARD_FILES_KEY, CARD_MB_DEFAULT,
            CARD_MB_MIN, DAYS_MAX, MB_MAX,
        };
        for (field, label, spec, default) in [
            ("retention_days", "Storage → Keep card files for", int(CARD_DAYS_MIN, DAYS_MAX, "days"), CARD_DAYS_DEFAULT),
            ("max_size_mb", "Storage → Card files at most", int(CARD_MB_MIN, MB_MAX, "MB"), CARD_MB_DEFAULT),
        ] {
            out.push(
                Base::direct(format!("card_files.{field}"), "storage", label, spec)
                    .with(move |db| row(db, CARD_FILES_KEY).get(field).cloned().filter(|v| !v.is_null()).unwrap_or(json!(default)), move |_, v| put("/api/settings/card-files", json!({field:v})))
                    .reason(PRUNES)
                    .when(lowered, "when the limit is lowered")
                    .warns(lower_warns),
            );
        }
        out.push(
            Base::direct("session_baselines.retention_days", "storage", "Storage → Keep file-review copies for", int(BASELINE_DAYS_MIN, DAYS_MAX, "days"))
                .with(
                    |db| row(db, BASELINES_KEY).get("retention_days").cloned().filter(|v| !v.is_null()).unwrap_or(json!(BASELINE_DAYS_DEFAULT)),
                    |_, v| put("/api/settings/session-baselines", json!({"retention_days":v})),
                )
                .reason(PRUNES)
                .when(lowered, "when the limit is lowered")
                .warns(lower_warns),
        );
        out.push(
            Base::direct(
                "session_baselines.max_size_mb",
                "storage",
                "Storage → File-review copies at most",
                Spec::OptionalInt { min: BASELINE_MB_MIN, max: MB_MAX, unit: Some("MB"), unset: "No size limit" },
            )
            .with(
                |db| row(db, BASELINES_KEY).get("max_size_mb").cloned().unwrap_or(Value::Null),
                |_, v| put("/api/settings/session-baselines", json!({"max_size_mb":v})),
            )
            .reason(PRUNES)
            .when(cap_tightened, "when a size limit is set or lowered")
            .warns(lower_warns),
        );
    }
    for (key, label, field, spec) in [
        ("files.exclude", "File Filters → Hidden from the file tree", "filesExclude", Spec::StringList { max_items: 200, max_length: 200 }),
        ("files.search_exclude", "File Filters → Left out of search", "searchExclude", Spec::StringList { max_items: 200, max_length: 200 }),
        ("files.use_ignore_files", "File Filters → Follow .gitignore", "useIgnoreFiles", BOOL()),
    ] {
        let stored = match field {
            "filesExclude" => "files.exclude",
            "searchExclude" => "files.searchExclude",
            _ => "files.useIgnoreFiles",
        };
        out.push(Base::direct(key, "files", label, spec).with(
            move |db| {
                let v = row(db, stored);
                if field == "useIgnoreFiles" {
                    json!(v.as_bool().unwrap_or(true))
                } else if v.is_array() {
                    v
                } else {
                    json!([])
                }
            },
            move |_, v| WriteCall { method: "PATCH", path: "/api/settings/files".into(), body: json!({field:v}) },
        ));
    }
    out
}

/// The Assistant's settings with one field changed, as its own route takes them: the fields it requires are
/// sent as stored, and every field it keeps by itself is left out unless this change touched it, so a switch
/// flipped elsewhere meanwhile is not put back and nothing else is announced.
pub(super) fn write_assistant(db: &Connection, change: impl FnOnce(&mut Value)) -> WriteCall {
    let before = assistant_settings(db).unwrap_or(Value::Null);
    let mut next = before.clone();
    change(&mut next);
    if let Some(fields) = next.as_object_mut() {
        for key in KEPT_WHEN_UNNAMED {
            if fields.get(key) == before.get(key) {
                fields.remove(key);
            }
        }
    }
    put("/api/assistant/settings", next)
}

fn assistant_row(
    key: &str, label: &str, base: fn(String, &'static str, String, Spec) -> Base, spec: Spec, read: fn(&Value) -> Value, set: fn(&mut Value, &Value),
) -> Entry {
    base(format!("assistant.{key}"), "assistant", format!("PPM Assistant → {label}"), spec).with(
        move |db| read(&assistant_settings(db).unwrap_or(Value::Null)),
        move |db, v| write_assistant(db, |s| set(s, v)),
    )
}
fn direct(key: String, category: &'static str, label: String, spec: Spec) -> Base {
    Base::direct(key, category, label, spec)
}
fn card(key: String, category: &'static str, label: String, spec: Spec) -> Base {
    Base::card(key, category, label, spec)
}

fn assistant_rows() -> Vec<Entry> {
    let text = |max| Spec::Text { max_length: max, multiline: true };
    vec![
        assistant_row("quiet_hours.enabled", "Quiet hours", direct, BOOL(), |s| s["quiet_hours"]["enabled"].clone(), |s, v| s["quiet_hours"]["enabled"] = v.clone()),
        assistant_row("quiet_hours.start", "Quiet hours start", direct, Spec::Time, |s| s["quiet_hours"]["start"].clone(), |s, v| s["quiet_hours"]["start"] = v.clone()),
        assistant_row("quiet_hours.end", "Quiet hours end", direct, Spec::Time, |s| s["quiet_hours"]["end"].clone(), |s, v| s["quiet_hours"]["end"] = v.clone()),
        assistant_row("digest.enabled", "Morning digest", direct, BOOL(), |s| s["digest"]["enabled"].clone(), |s, v| s["digest"]["enabled"] = v.clone()),
        assistant_row("digest.time", "Morning digest time", direct, Spec::Time, |s| s["digest"]["time"].clone(), |s, v| s["digest"]["time"] = v.clone()),
        // The clocks the Assistant reads on every turn (ppm/404): the user's zone, and an optional second one shown
        // beside it. An IANA name ("Europe/London"); "" clears it. The settings route refuses an unknown name.
        assistant_row(
            "timezone", "Time zone for the clock, notebook, quiet hours and digest (IANA name, e.g. Europe/London; empty = this computer's zone)", direct, Spec::Text { max_length: 64, multiline: false },
            |s| s.get("timezone").cloned().unwrap_or(Value::Null), |s, v| s["timezone"] = v.clone(),
        ),
        assistant_row(
            "timezone_secondary", "Second time zone shown beside it (IANA name; empty = none)", direct, Spec::Text { max_length: 64, multiline: false },
            |s| s.get("timezone_secondary").cloned().unwrap_or(Value::Null), |s, v| s["timezone_secondary"] = v.clone(),
        ),
        // The machines whose Tailscale state the Assistant's live state shows each turn (ppm/404 P2). Only listed machines
        // are read or named; an empty list means none. Direct, like the zones: it only chooses what is shown.
        assistant_row(
            "watched_machines", "Machines shown in the Assistant's live state (Tailscale host or MagicDNS names)", direct,
            Spec::StringList { max_items: crate::assistant::settings_read::WATCHED_MACHINES_MAX, max_length: 64 },
            |s| s.get("watched_machines").cloned().unwrap_or_else(|| json!([])), |s, v| s["watched_machines"] = v.clone(),
        ),
        assistant_row("restart_news", "Tell me what happened while PPM restarted", direct, BOOL(), |s| s["restart_news"].clone(), |s, v| s["restart_news"] = v.clone()),
        assistant_row(
            "waiting_task_reminders",
            "Remind managers about tasks waiting on me with no card",
            direct,
            BOOL(),
            |s| s["waiting_task_reminders"].clone(),
            |s, v| s["waiting_task_reminders"] = v.clone(),
        ),
        assistant_row("card_button_ai", "Check card buttons with Claude Haiku", direct, BOOL(), |s| s["card_button_ai"].clone(), |s, v| s["card_button_ai"] = v.clone()),
        assistant_row("card_queue", "Show me one card of a matter at a time", direct, BOOL(), |s| s["card_queue"].clone(), |s, v| s["card_queue"] = v.clone()),
        // Turning it on sends the user's typed replies to Claude Haiku each week, on their account: that asks first.
        assistant_row("card_weekly_stats", "Measure each week how often I ask back on cards", direct, BOOL(), |s| s["card_weekly_stats"].clone(), |s, v| s["card_weekly_stats"] = v.clone())
            .when(|_, after| after == &serde_json::json!(true), "when it starts sending your replies to Claude Haiku")
            .reason("It sends what you typed on cards to Claude Haiku every week, on your account"),
        assistant_row("card_lint", "Check that cards say what I need to do", direct, BOOL(), |s| s["card_lint"].clone(), |s, v| s["card_lint"] = v.clone()),
        assistant_row(
            "report_expiry_days",
            "Done and failed reports leave Waiting on you after (days, 0 = never)",
            direct,
            Spec::Int { min: 0, max: super::report_cleanup::REPORT_EXPIRY_DAYS_MAX, unit: Some("days") },
            |s| s["report_expiry_days"].clone(),
            |s, v| s["report_expiry_days"] = v.clone(),
        ),
        assistant_row(
            "duplicate_card_guard", "Make managers say what a card that looks like an open one is", direct, BOOL(),
            |s| s["duplicate_card_guard"].clone(), |s, v| s["duplicate_card_guard"] = v.clone(),
        )
        .when(|_, after| after == &json!(false), "when it stops checking")
        .reason("It decides whether a manager can pile near-identical cards on you"),
        assistant_row(
            "duplicate_title_percent", "How alike two card titles must be to count as one matter (%)", direct,
            Spec::Int { min: super::report_duplicates::TITLE_PERCENT_MIN, max: super::report_duplicates::TITLE_PERCENT_MAX, unit: Some("%") },
            |s| s["duplicate_title_percent"].clone(), |s, v| s["duplicate_title_percent"] = v.clone(),
        ),
        assistant_row(
            "unattended_budget", "Limit what I send to managers on my own (6 an hour, 20 a day)", direct, BOOL(),
            |s| s["unattended_budget"].clone(), |s, v| s["unattended_budget"] = v.clone(),
        )
        .when(|_, after| after == &json!(false), "when it lifts the limit")
        .reason("It stops a runaway Assistant from flooding manager chats, and pauses it until you write"),
        // Full mode asking less (`full_mode_options`): each off by default and each change on a card, either way.
        assistant_row(
            "full_mode_uncapped", "Full mode: no limit on actions without a card (normally 10 a turn, 30 an hour)", card, BOOL(),
            |s| s["full_mode_uncapped"].clone(), |s, v| s["full_mode_uncapped"] = v.clone(),
        )
        .reason("It decides how much the Assistant does without a card in a turn you started"),
        assistant_row(
            "full_mode_escalation", "Full mode: message a chat with more permissions without a card", card, BOOL(),
            |s| s["full_mode_escalation"].clone(), |s, v| s["full_mode_escalation"] = v.clone(),
        )
        .reason("It lets the Assistant hand work to chats that may do more than it may"),
        assistant_row(
            "telegram_script_approval", "Allow script schedules from Telegram, not only in PPM", card, BOOL(),
            |s| s["telegram_script_approval"].clone(), |s, v| s["telegram_script_approval"] = v.clone(),
        )
        .reason("A script schedule runs code unattended; on Telegram you see its summary, not the whole script in PPM"),
        assistant_row(
            "ai_messaging_level", "Which chats may message other AI chats (off / managers to me / between managers too)", direct,
            Spec::Enum {
                values: crate::ai_messages::guard::LEVELS.map(String::from).to_vec(),
                labels: &[("off", "Off"), ("assistant", "Managers may message me"), ("managers", "Managers may also message each other")],
            },
            |s| json!(crate::ai_messages::guard::level_name(s)), |s, v| s[crate::ai_messages::guard::LEVEL_KEY] = v.clone(),
        )
        .when(|before, after| crate::ai_messages::guard::Level::rank_of(after) > crate::ai_messages::guard::Level::rank_of(before), "when it lets more chats message")
        .reason("AI chats that message each other act without you; each step up lets more of them talk"),
        assistant_row(
            "ai_messaging_per_hour", "AI messages each manager may send in an hour", direct,
            int(crate::ai_messages::guard::PER_HOUR_MIN, crate::ai_messages::guard::PER_HOUR_MAX, "messages"),
            |s| json!(crate::ai_messages::guard::per_hour(s)), |s, v| s[crate::ai_messages::guard::PER_HOUR_KEY] = v.clone(),
        )
        .when(|before, after| matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if a > b), "when it raises the limit")
        .reason("It bounds how often a manager can wake the Assistant on its own"),
        // The loop guard between two AI chats (`ai_messages::pairs`): letting them talk longer asks, holding them sooner does not.
        assistant_row(
            "ai_pair_cap", "Answers back and forth two manager chats may trade before PPM pauses them", direct,
            int(crate::ai_messages::pairs::CAP_MIN, crate::ai_messages::pairs::CAP_MAX, "answers"),
            |s| json!(crate::ai_messages::pairs::cap(s)), |s, v| s[crate::ai_messages::pairs::CAP_KEY] = v.clone(),
        )
        .when(crate::ai_messages::pairs::cap_raised, "when it raises the limit")
        .reason("It decides how long two AI chats may answer each other without you before PPM stops a loop"),
        assistant_row(
            "ai_pair_cap_assistant", "Answers back and forth a manager chat and I may trade before PPM pauses us", direct,
            int(crate::ai_messages::pairs::CAP_MIN, crate::ai_messages::pairs::CAP_MAX, "answers"),
            |s| json!(crate::ai_messages::pairs::cap_assistant(s)), |s, v| s[crate::ai_messages::pairs::CAP_ASSISTANT_KEY] = v.clone(),
        )
        .when(crate::ai_messages::pairs::cap_raised, "when it raises the limit")
        .reason("It decides how long a manager and the Assistant may answer each other without you before PPM stops a loop"),
        assistant_row(
            "ai_pair_reopen_minutes", "Paused AI chats go on by themselves after (minutes, 0 = only when I say)", direct,
            Spec::Int { min: 0, max: crate::ai_messages::pairs::REOPEN_MAX, unit: Some("minutes") },
            |s| json!(crate::ai_messages::pairs::reopen_minutes(s)), |s, v| s[crate::ai_messages::pairs::REOPEN_KEY] = v.clone(),
        )
        .when(crate::ai_messages::pairs::reopen_loosened, "when paused chats go on sooner")
        .reason("A paused loop starts again by itself after this time, without you"),
        assistant_row("instructions", "Instructions", card, text(INSTRUCTIONS_MAX_CHARS), |s| s["instructions"].clone(), |s, v| s["instructions"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row("persona.name", "Persona → Name", card, Spec::Text { max_length: 32, multiline: false }, |s| s["persona"]["name"].clone(), |s, v| s["persona"]["name"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row("persona.soul", "Persona → Personality", card, text(2000), |s| s["persona"]["soul"].clone(), |s, v| s["persona"]["soul"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row("manager_template", "Template for new manager rules", card, text(32_000), |s| s["manager_template"].clone(), |s, v| s["manager_template"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row(
            "permission_mode", "Permissions (Full or Ask)", direct, choice(list(&["full", "ask"]), ASSISTANT_MODE_LABELS),
            |s| s.get("permission_mode").cloned().unwrap_or(Value::Null), |s, v| s["permission_mode"] = v.clone(),
        )
        .when(|_, after| after == &json!("full"), "when it switches to Full")
        .reason(ASSISTANT_PERMISSIONS),
        assistant_row(
            "rule_changes_need_approval", "AI rule changes wait for my approval", direct, BOOL(),
            |s| s["rule_changes_need_approval"].clone(), |s, v| s["rule_changes_need_approval"] = v.clone(),
        )
        .when(|_, after| after == &json!(false), "when it stops asking")
        .reason("It decides whether an AI can change rules without you"),
        assistant_row("act_on_own", "Let the Assistant act on its own", direct, BOOL(), |s| s["act_on_own"].clone(), |s, v| s["act_on_own"] = v.clone())
            .when(|_, after| after == &json!(true), "when it switches it on")
            .reason(ASSISTANT_PERMISSIONS),
        assistant_row("auto_readonly_commands", "Run read-only commands without asking", direct, BOOL(), |s| s["auto_readonly_commands"].clone(), |s, v| s["auto_readonly_commands"] = v.clone())
            .when(|_, after| after == &json!(true), "when it switches it on")
            .reason(ASSISTANT_PERMISSIONS),
        assistant_row(
            "db_write_connections", "Connections it writes to without a card", direct, Spec::IdList { max_items: 100 }, |s| s["db_write_connections"].clone(),
            |s, v| s["db_write_connections"] = v.clone(),
        )
        .when(added_to_list, "when it adds a connection")
        .reason(ASSISTANT_PERMISSIONS),
        assistant_row(
            "manager_default_mode", "Mode new manager chats run in", direct, choice(list(&MANAGER_MODES), MODE_LABELS), |s| s["manager_default_mode"].clone(),
            |s, v| s["manager_default_mode"] = v.clone(),
        )
        .when(looser_mode, "when it moves to a mode that asks less")
        .reason(PERMISSIONS),
    ]
}

fn assistant_provider_rows() -> Vec<Entry> {
    let mut out = vec![];
    for id in ["claude", "codex"] {
        out.push(
            Base::direct(format!("assistant.providers.{id}.model"), "assistant", format!("PPM Assistant → {} model", provider_name(id)), Spec::Text { max_length: 120, multiline: false }).with(
                move |db| assistant_settings(db).unwrap_or(Value::Null)["providers"][id]["model"].clone(),
                move |db, v| {
                    write_assistant(db, |s| {
                        let mut p = s["providers"][id].as_object().cloned().unwrap_or_default();
                        match v.as_str().filter(|m| !m.is_empty()) {
                            Some(m) => p.insert("model".into(), json!(m)),
                            None => p.remove("model"),
                        };
                        s["providers"][id] = Value::Object(p);
                    })
                },
            ),
        );
        out.push(
            Base::direct(format!("assistant.providers.{id}.effort"), "assistant", format!("PPM Assistant → {} effort", provider_name(id)), choice(list(&EFFORTS), &[])).with(
                move |db| assistant_settings(db).unwrap_or(Value::Null)["providers"][id]["effort"].clone(),
                move |db, v| write_assistant(db, |s| s["providers"][id]["effort"] = v.clone()),
            ),
        );
    }
    out
}

fn telegram_rows() -> Vec<Entry> {
    fn clawbot(db: &Connection) -> Value {
        super::telegram::settings::config(db)
    }
    fn put_clawbot(field: &'static str) -> impl Fn(&Connection, &Value) -> WriteCall + Send + Sync {
        move |_, v| put("/api/settings/clawbot", json!({field:v}))
    }
    vec![
        Base::card("assistant.telegram.enabled", "assistant", "PPM Assistant → Telegram bridge", BOOL())
            .with(|db| json!(clawbot(db)["enabled"] == true), put_clawbot("enabled"))
            .reason("Turning it off can cut the conversation you may be having on Telegram")
            .warns(|v| (v == &json!(false)).then(|| "The Assistant stops answering on Telegram until it is switched back on in PPM.".into())),
        Base::direct("assistant.telegram.show_tool_calls", "assistant", "PPM Assistant → Telegram → Name the tools it ran", BOOL())
            .with(|db| json!(clawbot(db)["show_tool_calls"] != false), put_clawbot("show_tool_calls")),
        Base::direct("assistant.telegram.debounce_ms", "assistant", "PPM Assistant → Telegram → Join messages sent within", int(0, 30_000, "ms"))
            .with(|db| clawbot(db)["debounce_ms"].clone(), put_clawbot("debounce_ms")),
        Base::direct("assistant.telegram.quiet_while_in_ppm", "assistant", "PPM Assistant → Telegram → Quiet while I'm at PPM", BOOL())
            .with(|db| json!(clawbot(db)["quiet_while_in_ppm"] != false), put_clawbot("quiet_while_in_ppm")),
        Base::direct("assistant.telegram.card_reminders", "assistant", "PPM Assistant → Telegram → Remind me about unanswered cards", BOOL())
            .with(|db| json!(clawbot(db)["card_reminders"] != false), put_clawbot("card_reminders")),
        Base::direct("assistant.telegram.card_reminder_minutes", "assistant", "PPM Assistant → Telegram → Remind after", int(1, 240, "minutes"))
            .with(|db| clawbot(db)["card_reminder_minutes"].clone(), put_clawbot("card_reminder_minutes")),
        Base::direct("assistant.telegram.card_desk", "assistant", "PPM Assistant → Telegram → Pinned list of cards waiting for you", BOOL())
            .with(|db| json!(clawbot(db)["card_desk"] == true), put_clawbot("card_desk")),
    ]
}

fn provider_rows(db: &Connection) -> Vec<Entry> {
    let mut out = vec![];
    let providers: Vec<String> = ai(db)["providers"].as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
    for id in providers {
        let at = |id: String, field: &'static str| move |db: &Connection| ai(db)["providers"][&id][field].clone();
        let set = |id: String, field: &'static str| move |_: &Connection, v: &Value| put("/api/settings/ai", json!({"providers":{id.clone():{field:v}}}));
        let name = provider_name(&id);
        out.push(Base::direct(format!("ai.providers.{id}.model"), "ai-provider", format!("AI Provider → {name} → Model"), Spec::Text { max_length: 120, multiline: false }).with(at(id.clone(), "model"), set(id.clone(), "model")));
        out.push(Base::direct(format!("ai.providers.{id}.effort"), "ai-provider", format!("AI Provider → {name} → Effort"), choice(list(&EFFORTS), &[])).with(at(id.clone(), "effort"), set(id.clone(), "effort")));
        let moded = id.clone();
        out.push(
            Base::direct(format!("ai.providers.{id}.permission_mode"), "ai-provider", format!("AI Provider → {name} → Execution mode"), choice(list(&PERMISSION_MODES), MODE_LABELS))
                .with(
                    move |db| ai(db)["providers"][&moded]["permission_mode"].clone().as_str().map(|s| json!(s)).unwrap_or(json!("default")),
                    set(id.clone(), "permission_mode"),
                )
                .when(looser_mode, "when it moves to a mode that asks less")
                .reason(PERMISSIONS)
                .warns(|v| (v == &json!("bypassPermissions")).then(|| "New chats of this provider will run every tool without asking.".into())),
        );
    }
    out
}

const ASSISTANT_PROJECT: &str = "__assistant__";
const VOICE_LEARNED_NOTE: &str = "Items read \"heard → meant\". Taking one out is the pane's Undo: the word is no longer used and is never learned again until put back. Put one back only by restoring an earlier list (settings_undo).";
const VOICE_LEARNING_NOTE: &str = "Pairs still being counted, \"heard → meant\". Taking one out is the pane's \"Don't learn\": it stops being counted and is never learned until put back.";

fn voice_pair_item(from: &str, word: &str) -> String {
    format!("{from} → {word}")
}

fn unique_strings(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

pub(super) fn voice_projects(db: &Connection) -> Vec<String> {
    let mut out = vec![ASSISTANT_PROJECT.to_string()];
    if let Ok(mut stmt) = db.prepare("SELECT name FROM projects ORDER BY sort_order, rowid") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for name in rows.flatten() {
                if name != ASSISTANT_PROJECT && !out.contains(&name) {
                    out.push(name);
                }
            }
        }
    }
    out
}

fn learned_items(cfg: &Value, project: &str) -> Vec<(String, String)> {
    let now = jiff::Timestamp::now().as_millisecond();
    let own = crate::voice_settings::project_words(cfg, project);
    own["learned"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| !crate::voice_settings::is_faded(l, now))
        .filter_map(|l| {
            let from = l["from"].as_str()?;
            let word = l["word"].as_str()?;
            Some((voice_pair_item(from, word), word.to_string()))
        })
        .collect()
}

fn learning_items(cfg: &Value, project: &str) -> Vec<(String, String)> {
    let own = crate::voice_settings::project_words(cfg, project);
    own["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let from = c["from"].as_str()?;
            let to = c["to"].as_str()?;
            Some((voice_pair_item(from, to), to.to_string()))
        })
        .collect()
}

fn restorable_items(cfg: &Value, project: &str, learning: bool) -> Vec<(String, String)> {
    let own = crate::voice_settings::project_words(cfg, project);
    let mut out = Vec::new();
    for b in own["blocked"].as_array().into_iter().flatten() {
        let Some(word) = b["word"].as_str() else { continue };
        let cands = b["learning"].as_array().filter(|a| !a.is_empty());
        if learning {
            if let Some(arr) = cands {
                for c in arr {
                    if let (Some(from), Some(to)) = (c["from"].as_str(), c["to"].as_str()) {
                        out.push((voice_pair_item(from, to), word.to_string()));
                    }
                }
            }
        } else if cands.is_none() {
            if let Some(from) = b["from"].as_str() {
                out.push((voice_pair_item(from, word), word.to_string()));
            }
        }
    }
    out
}

fn value_string_list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn voice_list_diff(before: &[String], after: &[String]) -> (Vec<String>, Vec<String>) {
    let removed = before.iter().filter(|i| !after.contains(i)).cloned().collect();
    let added = after.iter().filter(|i| !before.contains(i)).cloned().collect();
    (removed, added)
}

fn voice_list_refusal(db: &Connection, project: &str, learning: bool, before: &Value, after: &Value) -> Option<String> {
    let cfg = crate::voice_settings::read_config(db);
    let current = if learning { learning_items(&cfg, project) } else { learned_items(&cfg, project) };
    let back = restorable_items(&cfg, project, learning);
    let b = value_string_list(before);
    let a = value_string_list(after);
    let (removed, added) = voice_list_diff(&b, &a);
    for item in &removed {
        let Some((_, word)) = current.iter().find(|(it, _)| it == item) else {
            return Some(format!("\"{item}\" is not in the list."));
        };
        let wl = word.to_lowercase();
        if let Some((sib_item, _)) = current.iter().find(|(it, w)| it != item && w.to_lowercase() == wl && a.contains(it)) {
            return Some(format!("\"{item}\" and \"{sib_item}\" both teach \"{word}\"; take out both or neither."));
        }
    }
    for item in &added {
        if !back.iter().any(|(it, _)| it == item) {
            return Some(format!(
                "\"{item}\" was not taken out of this list before, so it cannot be put back; a word to listen for goes in voice.words."
            ));
        }
    }
    None
}

fn voice_word_rows(db: &Connection) -> Vec<Entry> {
    let mut out = Vec::new();
    for project in voice_projects(db) {
        let label = if project == ASSISTANT_PROJECT { "PPM Assistant".to_string() } else { project.clone() };
        let spec = || Spec::StringList { max_items: 300, max_length: 130 };

        let p_read = project.clone();
        let p_val = project.clone();
        let p_write = project.clone();
        out.push(
            Base::direct(format!("voice.learned.{project}"), "voice", format!("Voice Input → Learned words · {label}"), spec())
                .with(
                    move |db| {
                        let cfg = crate::voice_settings::read_config(db);
                        json!(unique_strings(learned_items(&cfg, &p_read).into_iter().map(|(it, _)| it).collect()))
                    },
                    move |db, v| {
                        let cfg = crate::voice_settings::read_config(db);
                        let cur = learned_items(&cfg, &p_write);
                        let cur_list = unique_strings(cur.iter().map(|(it, _)| it.clone()).collect());
                        let next_list = value_string_list(v);
                        let (removed, added) = voice_list_diff(&cur_list, &next_list);
                        let mut words: std::collections::HashMap<String, String> = cur.into_iter().collect();
                        for (it, w) in restorable_items(&cfg, &p_write, false) {
                            words.insert(it, w);
                        }
                        let rm: Vec<String> = removed.iter().filter_map(|i| words.get(i).cloned()).collect();
                        let add: Vec<String> = added.iter().filter_map(|i| words.get(i).cloned()).collect();
                        put("/api/speech/voice-settings", json!({"project": p_write, "removeLearned": rm, "restoreBlocked": add}))
                    },
                )
                .validates(move |db, value, before| voice_list_refusal(db, &p_val, false, before, value))
                .noted(VOICE_LEARNED_NOTE),
        );

        let p_read = project.clone();
        let p_val = project.clone();
        let p_write = project.clone();
        out.push(
            Base::direct(format!("voice.learning.{project}"), "voice", format!("Voice Input → Words being learned · {label}"), spec())
                .with(
                    move |db| {
                        let cfg = crate::voice_settings::read_config(db);
                        json!(unique_strings(learning_items(&cfg, &p_read).into_iter().map(|(it, _)| it).collect()))
                    },
                    move |db, v| {
                        let cfg = crate::voice_settings::read_config(db);
                        let cur = learning_items(&cfg, &p_write);
                        let cur_list = unique_strings(cur.iter().map(|(it, _)| it.clone()).collect());
                        let next_list = value_string_list(v);
                        let (removed, added) = voice_list_diff(&cur_list, &next_list);
                        let mut words: std::collections::HashMap<String, String> = cur.into_iter().collect();
                        for (it, w) in restorable_items(&cfg, &p_write, true) {
                            words.insert(it, w);
                        }
                        let skip: Vec<String> = removed.iter().filter_map(|i| words.get(i).cloned()).collect();
                        let add: Vec<String> = added.iter().filter_map(|i| words.get(i).cloned()).collect();
                        put("/api/speech/voice-settings", json!({"project": p_write, "skipLearning": skip, "restoreBlocked": add}))
                    },
                )
                .validates(move |db, value, before| voice_list_refusal(db, &p_val, true, before, value))
                .noted(VOICE_LEARNING_NOTE),
        );
    }
    out
}

fn ppm_tool_names() -> &'static [String] {
    static TOOLS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| serde_json::from_str(include_str!("../chat/tool-names.json")).unwrap_or_default())
}

fn intro_tool_groups() -> &'static [Vec<String>] {
    static GROUPS: std::sync::OnceLock<Vec<Vec<String>>> = std::sync::OnceLock::new();
    GROUPS.get_or_init(|| {
        let intros: Vec<Value> = serde_json::from_str(include_str!("../bootstrap/intros.json")).unwrap_or_default();
        intros
            .into_iter()
            .filter_map(|row| {
                let list: Vec<String> = row["tools"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                (!list.is_empty()).then_some(list)
            })
            .collect()
    })
}

pub(crate) fn ppm_tool_on(ai: &Value, tool: &str) -> bool {
    if let Some(b) = ai["ppm_tools"][tool].as_bool() {
        return b;
    }
    if let Some(group) = intro_tool_groups().iter().find(|g| g.iter().any(|t| t == tool)) {
        return group.iter().any(|t| ai["ppm_tools"][t] == true);
    }
    if matches!(tool, "vault_list" | "vault_read" | "vault_propose") {
        return false;
    }
    if matches!(tool, "open_file" | "open_preview") {
        return ai["tab_tools"] == true;
    }
    true
}

fn ai_rows(db: &Connection) -> Vec<Entry> {
    let providers: Vec<String> = ai(db)["providers"].as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
    let mut out = vec![
        Base::direct("ai.default_provider", "ai-provider", "AI Provider → Default provider for new chats", choice(providers, &[])).with(
            |db| ai(db)["default_provider"].clone(),
            |_, v| put("/api/settings/ai", json!({"default_provider":v})),
        ),
        Base::direct("ai.share_provider_context", "ai-provider", "AI Provider → Share instructions and memory between providers", BOOL()).with(
            |db| json!(ai(db)["share_provider_context"] == true),
            |_, v| put("/api/settings/ai", json!({"share_provider_context":v})),
        ),
        // Guidance only (which PPM features a chat is told it has), never a permission: changed without a card.
        Base::direct("ai.feature_hints", "tools", "Tools → Tell every chat which PPM features it has", BOOL()).with(
            |db| json!(crate::chat::feature_hints::switched_on(&ai(db))),
            |_, v| put("/api/settings/ai", json!({"feature_hints":v})),
        ),
    ];
    for tool in ppm_tool_names() {
        let t_read = tool.clone();
        let t_write = tool.clone();
        out.push(
            Base::direct(format!("ai.ppm_tools.{tool}"), "tools", format!("Tools → {tool}"), BOOL())
                .with(
                    move |db| json!(ppm_tool_on(&ai(db), &t_read)),
                    move |_, v| put("/api/settings/ai", json!({"ppm_tools":{t_write.clone():v}})),
                )
                .when(|_, after| after == &json!(true), "when it switches a tool on")
                .reason(PERMISSIONS),
        );
    }
    out.push(
        Base::card(
            "accounts.strategy",
            "accounts",
            "Accounts → Which Claude account a chat uses",
            Spec::Enum {
                values: ["round-robin", "fill-first", "lowest-usage"].map(String::from).to_vec(),
                labels: &[("round-robin", "Take turns"), ("fill-first", "Use one until it is full"), ("lowest-usage", "The least used")],
            },
        )
        .with(
            |db| crate::basic::settings_store::get(db, "account_strategy").ok().flatten().unwrap_or_else(|| json!("round-robin")),
            |_, v| put("/api/accounts/settings", json!({"strategy":v})),
        )
        .reason("It changes which account is charged"),
    );
    out.extend(assistant_rows());
    out.extend(telegram_rows());
    out.push(
        Base::card("design.instructions", "design", "Design → Instructions for design chats", Spec::Text { max_length: 16_000, multiline: true })
            .with(
                |db| row(db, "design.instructions").as_str().map(|s| json!(s)).unwrap_or(json!("")),
                |_, v| put("/api/settings/design", json!({"instructions":v})),
            )
            .reason("It is text every design chat trusts as the user's own"),
    );
    out.extend(provider_rows(db));
    out.extend(assistant_provider_rows());
    out
}

/// Every changeable setting, provider rows built from the providers configured now.
pub fn all_settings(db: &Connection) -> Vec<Entry> {
    let mut out = core();
    out.extend(voice_word_rows(db));
    out.extend(ai_rows(db));
    out.extend(super::settings_collab::collab_rows(db));
    out.extend(super::settings_ai_more::ai_more_rows(db));
    out.extend(super::settings_voice::voice_more_rows(db));
    out.extend(super::settings_voice_gpu::gpu_rows());
    out.extend(super::settings_accounts::account_rows(db));
    out.extend(super::settings_assistant_more::assistant_more_rows(db));
    out.extend(super::settings_misc::misc_rows(db));
    out.extend(super::settings_learn_and_update_channel::rows(db));
    out.extend(super::settings_autostart::rows(db));
    out.extend(super::settings_overnight::overnight_rows(db));
    out.extend(super::settings_approval_rules::approval_rule_rows(db));
    out
}

/// A refused key wins even if an entry elsewhere would match it: refusing is the safe answer.
pub fn lookup(db: &Connection, key: &str) -> Lookup {
    if let Some(refused) = refused_setting(key) {
        return Lookup::Refused(refused);
    }
    match all_settings(db).into_iter().find(|e| e.key == key) {
        Some(entry) => Lookup::Setting(Box::new(entry)),
        None => Lookup::Unknown,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_execution_modes_are_named_as_the_reference_names_them() {
        let names: Vec<_> = MODE_LABELS.iter().map(|(_, label)| *label).collect();
        assert_eq!(names, ["Ask before risky tools", "Smart", "Plan first", "Bypass permissions — every tool runs unasked"]);
    }

    use super::*;
    use crate::assistant::settings_catalog::{change_tier, check_value};

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        db
    }
    fn store(db: &Connection, key: &str, value: Value) {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)", rusqlite::params![key, value.to_string()]).unwrap();
    }
    fn entry(db: &Connection, key: &str) -> Entry {
        match lookup(db, key) {
            Lookup::Setting(e) => *e,
            _ => panic!("{key} is not in the catalog"),
        }
    }

    #[test]
    fn keys_are_unique_and_refused_keys_are_never_entries() {
        let db = scratch();
        let all = all_settings(&db);
        let mut keys: Vec<&str> = all.iter().map(|e| e.key.as_str()).collect();
        let total = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), total, "a key is listed twice");
        for e in &all {
            assert!(refused_setting(&e.key).is_none(), "{} is both an entry and refused", e.key);
            assert!(e.tier == Tier::Direct || e.card_reason.is_some(), "{} asks without saying why", e.key);
            assert!(e.card_when.is_none() || e.card_reason.is_some(), "{} asks in one direction without saying why", e.key);
        }
        assert!(matches!(lookup(&db, "auth.token"), Lookup::Refused(_)));
        assert!(matches!(lookup(&db, "no.such.thing"), Lookup::Unknown));
    }

    #[test]
    fn reads_follow_the_rows_and_their_defaults() {
        let db = scratch();
        assert_eq!((entry(&db, "device_name").read)(&db), json!(""));
        assert_eq!((entry(&db, "log_level").read)(&db), json!("info"));
        assert_eq!((entry(&db, "auth.enabled").read)(&db), json!(true));
        assert_eq!((entry(&db, "theme.mode").read)(&db), json!("system"));
        assert_eq!((entry(&db, "notifications.delay_seconds").read)(&db), json!(60));
        assert_eq!((entry(&db, "session_trace.max_size_mb").read)(&db), json!(500));
        assert_eq!((entry(&db, "files.use_ignore_files").read)(&db), json!(true));
        assert_eq!((entry(&db, "assistant.quiet_hours.start").read)(&db), json!("22:00"));
        assert_eq!((entry(&db, "assistant.permission_mode").read)(&db), Value::Null);
        assert_eq!((entry(&db, "assistant.telegram.debounce_ms").read)(&db), json!(2000));
        store(&db, "auth", json!({"enabled":false,"token":"t"}));
        store(&db, "notifications", json!({"events":{"approval_request":false},"delay_seconds":5}));
        store(&db, "files.exclude", json!(["a"]));
        assert_eq!((entry(&db, "auth.enabled").read)(&db), json!(false));
        assert_eq!((entry(&db, "notifications.events.approval_request").read)(&db), json!(false));
        assert_eq!((entry(&db, "notifications.delay_seconds").read)(&db), json!(5));
        assert_eq!((entry(&db, "files.exclude").read)(&db), json!(["a"]));
    }

    #[test]
    fn a_write_is_the_panes_own_route_call() {
        let db = scratch();
        let call = |key: &str, value: Value| (entry(&db, key).write)(&db, &value);
        assert_eq!(call("device_name", json!("Desk")), WriteCall { method: "PUT", path: "/api/settings/device-name".into(), body: json!({"device_name":"Desk"}) });
        assert_eq!(call("auth.enabled", json!(false)).body, json!({"key":"auth.enabled","value":false}));
        assert_eq!(call("notifications.events.done", json!(false)).body, json!({"events":{"done":false}}));
        assert_eq!(call("files.exclude", json!(["x"])), WriteCall { method: "PATCH", path: "/api/settings/files".into(), body: json!({"filesExclude":["x"]}) });
        store(&db, "theme", json!({"style":"slate","mode":"dark","customThemeId":"c1"}));
        assert_eq!(call("theme.style", json!("aurora")).body, json!({"style":"aurora","mode":"dark"}));
        assert_eq!(call("theme.mode", json!("light")).body, json!({"style":"slate","mode":"light","customThemeId":"c1"}));
        assert_eq!(call("assistant.telegram.card_desk", json!(true)).body, json!({"card_desk":true}));
        assert_eq!(call("query_audit.retention_days", json!(7)), WriteCall { method: "PUT", path: "/api/settings/query-audit".into(), body: json!({"retention_days":7}) });
        assert_eq!(call("query_audit.max_size_mb", json!(20)).body, json!({"max_size_mb":20}));
        assert_eq!(call("accounts.strategy", json!("fill-first")), WriteCall { method: "PUT", path: "/api/accounts/settings".into(), body: json!({"strategy":"fill-first"}) });
    }

    #[test]
    fn the_waiting_task_reminder_is_a_direct_switch_on_by_default() {
        let db = scratch();
        let e = entry(&db, "assistant.waiting_task_reminders");
        assert_eq!(e.tier, Tier::Direct);
        assert_eq!((e.read)(&db), json!(true));
        store(&db, "assistant", json!({"instructions":"hi","waiting_task_reminders":false}));
        assert_eq!((entry(&db, "assistant.waiting_task_reminders").read)(&db), json!(false));
        let body = (entry(&db, "assistant.waiting_task_reminders").write)(&db, &json!(true)).body;
        assert_eq!(body["waiting_task_reminders"], true);
    }

    /// The duplicate guard is on until switched off, and switching it off is the change that asks. Its threshold is a
    /// direct number held to a range whose ceiling cannot be used to switch the guard off.
    #[test]
    fn the_duplicate_guard_asks_only_when_switched_off_and_its_threshold_is_bounded() {
        let db = scratch();
        let guard = entry(&db, "assistant.duplicate_card_guard");
        assert_eq!(guard.tier, Tier::Direct);
        assert_eq!((guard.read)(&db), json!(true), "on unless switched off");
        assert_eq!(change_tier(&guard, &json!(true), &json!(false)), Tier::Card, "switching it off asks");
        assert_eq!(change_tier(&guard, &json!(false), &json!(true)), Tier::Direct, "switching it on does not");
        let percent = entry(&db, "assistant.duplicate_title_percent");
        assert_eq!(percent.tier, Tier::Direct);
        assert_eq!((percent.read)(&db), json!(25));
        for ok in [15, 25, 60] {
            assert!(check_value(&percent, &json!(ok)).is_ok(), "{ok}");
        }
        for bad in [json!(14), json!(61), json!(100), json!(25.5), json!("40")] {
            assert!(check_value(&percent, &bad).is_err(), "{bad}");
        }
        store(&db, "assistant", json!({"instructions":"hi","duplicate_title_percent":40,"duplicate_card_guard":false}));
        assert_eq!((entry(&db, "assistant.duplicate_title_percent").read)(&db), json!(40));
        assert_eq!((entry(&db, "assistant.duplicate_card_guard").read)(&db), json!(false));
        let body = (entry(&db, "assistant.duplicate_title_percent").write)(&db, &json!(30)).body;
        assert_eq!(body["duplicate_title_percent"], 30);
    }

    /// AI messages ship at "managers may message me"; a step up asks the user, a step down does not. The hourly cap asks
    /// only when raised.
    #[test]
    fn ai_messaging_level_ships_at_assistant_and_only_a_step_up_asks() {
        let db = scratch();
        let level = entry(&db, "assistant.ai_messaging_level");
        assert_eq!((level.read)(&db), json!("assistant"));
        assert_eq!(change_tier(&level, &json!("assistant"), &json!("managers")), Tier::Card);
        assert_eq!(change_tier(&level, &json!("off"), &json!("assistant")), Tier::Card);
        assert_eq!(change_tier(&level, &json!("managers"), &json!("off")), Tier::Direct);
        assert_eq!(change_tier(&level, &json!("assistant"), &json!("off")), Tier::Direct);
        let cap = entry(&db, "assistant.ai_messaging_per_hour");
        assert_eq!((cap.read)(&db), json!(8));
        assert_eq!(change_tier(&cap, &json!(8), &json!(12)), Tier::Card);
        assert_eq!(change_tier(&cap, &json!(8), &json!(4)), Tier::Direct);
        store(&db, "assistant", json!({"instructions":"hi","ai_messaging_level":"off"}));
        assert_eq!((level.read)(&db), json!("off"));
        let body = (level.write)(&db, &json!("managers")).body;
        assert_eq!(body["ai_messaging_level"], "managers");
    }

    /// The loop guard between two AI chats (ppm/504): letting them talk longer, or go on sooner, asks on a card; holding
    /// them sooner, or only on the user's word, is done at once. Each reads its default when unset.
    #[test]
    fn ai_pair_limits_ask_only_when_loosened() {
        let db = scratch();
        for (key, default) in [("assistant.ai_pair_cap", 8), ("assistant.ai_pair_cap_assistant", 16)] {
            let cap = entry(&db, key);
            assert_eq!((cap.read)(&db), json!(default), "{key}");
            assert_eq!(change_tier(&cap, &json!(default), &json!(default + 4)), Tier::Card, "{key} raised");
            assert_eq!(change_tier(&cap, &json!(default), &json!(4)), Tier::Direct, "{key} lowered");
        }
        let reopen = entry(&db, "assistant.ai_pair_reopen_minutes");
        assert_eq!((reopen.read)(&db), json!(60));
        assert_eq!(change_tier(&reopen, &json!(60), &json!(15)), Tier::Card, "sooner");
        assert_eq!(change_tier(&reopen, &json!(0), &json!(60)), Tier::Card, "from only-the-user to a time");
        assert_eq!(change_tier(&reopen, &json!(60), &json!(0)), Tier::Direct, "only the user");
        assert_eq!(change_tier(&reopen, &json!(60), &json!(240)), Tier::Direct, "later");
        let body = (reopen.write)(&db, &json!(0)).body;
        assert_eq!(body["ai_pair_reopen_minutes"], 0);
    }

    /// The unattended-send budget is on for everyone until someone switches it off; switching it off asks.
    #[test]
    fn the_unattended_budget_is_on_by_default_and_lifting_it_asks() {
        let db = scratch();
        let budget = entry(&db, "assistant.unattended_budget");
        assert_eq!(budget.tier, Tier::Direct);
        assert_eq!((budget.read)(&db), json!(true), "on unless switched off");
        assert_eq!(change_tier(&budget, &json!(true), &json!(false)), Tier::Card, "lifting the limit asks");
        assert_eq!(change_tier(&budget, &json!(false), &json!(true)), Tier::Direct, "turning it back on does not");
        store(&db, "assistant", json!({"instructions":"hi","unattended_budget":false}));
        assert_eq!((entry(&db, "assistant.unattended_budget").read)(&db), json!(false));
        assert_eq!(crate::collab::assistant_guards::budget_enforced(&json!({"unattended_budget": false})), false);
        let body = (entry(&db, "assistant.unattended_budget").write)(&db, &json!(true)).body;
        assert_eq!(body["unattended_budget"], true);
        assert_eq!(body["instructions"], "hi", "the rest of the row travels with the change");
    }

    /// The three switches that let Full mode ask less are off until the user turns one on, and every change of them, on
    /// or off, waits for a card (they touch approvals and permissions).
    #[test]
    fn full_mode_switches_are_off_by_default_and_every_change_asks() {
        let db = scratch();
        for key in ["full_mode_uncapped", "full_mode_escalation", "telegram_script_approval"] {
            let e = entry(&db, &format!("assistant.{key}"));
            assert_eq!(e.tier, Tier::Card, "{key}");
            assert!(e.card_reason.is_some(), "{key}");
            assert_eq!((e.read)(&db), json!(false), "{key}: off unless switched on");
            assert_eq!(change_tier(&e, &json!(false), &json!(true)), Tier::Card, "{key}: on asks");
            assert_eq!(change_tier(&e, &json!(true), &json!(false)), Tier::Card, "{key}: off asks too");
            store(&db, "assistant", json!({"instructions":"hi"}));
            let body = (e.write)(&db, &json!(true)).body;
            assert_eq!(body[key], true, "{key}");
            assert_eq!(body["instructions"], "hi", "{key}: the rest of the row travels with the change");
        }
    }

    #[test]
    fn the_query_log_limits_and_the_account_strategy_are_entries_with_the_references_reads_and_tiers() {
        let db = scratch();
        assert_eq!((entry(&db, "query_audit.retention_days").read)(&db), json!(30));
        assert_eq!((entry(&db, "query_audit.max_size_mb").read)(&db), json!(500));
        assert_eq!((entry(&db, "accounts.strategy").read)(&db), json!("round-robin"));
        store(&db, "query_audit", json!({"retention_days":9,"max_size_mb":40}));
        store(&db, "account_strategy", json!("lowest-usage"));
        assert_eq!((entry(&db, "query_audit.retention_days").read)(&db), json!(9));
        assert_eq!((entry(&db, "query_audit.max_size_mb").read)(&db), json!(40));
        assert_eq!((entry(&db, "accounts.strategy").read)(&db), json!("lowest-usage"));
        let days = entry(&db, "query_audit.retention_days");
        assert_eq!(days.tier, Tier::Direct);
        assert_eq!(days.card_reason, Some(PRUNES));
        assert!(check_value(&days, &json!(3650)).is_ok() && check_value(&days, &json!(3651)).is_err() && check_value(&days, &json!(0)).is_err() && check_value(&days, &json!(1.5)).is_err());
        let size = entry(&db, "query_audit.max_size_mb");
        assert!(check_value(&size, &json!(10)).is_ok() && check_value(&size, &json!(9)).is_err() && check_value(&size, &json!(102_400)).is_ok() && check_value(&size, &json!(102_401)).is_err());
        let strategy = entry(&db, "accounts.strategy");
        assert_eq!(strategy.tier, Tier::Card);
        assert_eq!(strategy.card_reason, Some("It changes which account is charged"));
        assert!(check_value(&strategy, &json!("fill-first")).is_ok() && check_value(&strategy, &json!("random")).is_err());
    }

    #[test]
    fn an_assistant_row_sends_the_required_fields_and_only_the_changed_kept_ones() {
        let db = scratch();
        store(&db, "assistant", json!({
            "instructions":"hi","digest":{"enabled":true,"time":"09:00"},"act_on_own":true,"permission_mode":"ask",
            "mcp_servers":[{"id":"abc","name":"t","transport":"stdio","command":"run","env":{"K":"secret"}}],
        }));
        let body = (entry(&db, "assistant.digest.time").write)(&db, &json!("06:00")).body;
        assert_eq!(body["digest"], json!({"enabled":true,"time":"06:00"}));
        assert_eq!(body["instructions"], "hi", "required fields are sent as stored");
        assert_eq!(body["mcp_servers"][0]["env"]["K"], "secret", "a saved secret goes back in-process so it is kept");
        for kept in ["act_on_own", "permission_mode", "quiet_hours", "persona", "restart_news", "waiting_task_reminders", "rule_changes_need_approval"] {
            assert!(body.get(kept).is_none(), "{kept} is left out so a switch flipped elsewhere is not put back");
        }
        let body = (entry(&db, "assistant.act_on_own").write)(&db, &json!(false)).body;
        assert_eq!(body["act_on_own"], false);
        assert!(body.get("digest").is_none());
        // A model left empty takes it out; naming one sets it.
        let set = (entry(&db, "assistant.providers.claude.model").write)(&db, &json!("opus")).body;
        assert_eq!(set["providers"]["claude"]["model"], "opus");
        store(&db, "assistant", json!({"providers":{"claude":{"model":"opus","effort":"high"}}}));
        let cleared = (entry(&db, "assistant.providers.claude.model").write)(&db, &json!("")).body;
        assert_eq!(cleared["providers"]["claude"], json!({"effort":"high"}));
    }

    /// `settings_get` / `settings_set` reach the PPM Assistant's Codex model and effort: the newest Codex model
    /// (codex-cli 0.163.0's default, `gpt-6.1-sol`) is set and read back like any other.
    #[test]
    fn the_assistants_codex_model_and_effort_are_read_and_set() {
        let db = scratch();
        let model = entry(&db, "assistant.providers.codex.model");
        assert!(check_value(&model, &json!("gpt-6.1-sol")).is_ok());
        let body = (model.write)(&db, &json!("gpt-6.1-sol")).body;
        assert_eq!(body["providers"]["codex"]["model"], "gpt-6.1-sol");
        store(&db, "assistant", body.clone());
        assert_eq!((entry(&db, "assistant.providers.codex.model").read)(&db), json!("gpt-6.1-sol"));

        let effort = entry(&db, "assistant.providers.codex.effort");
        assert!(check_value(&effort, &json!("max")).is_ok());
        assert!(check_value(&effort, &json!("ultra")).is_err(), "a level PPM cannot send is refused");
        let body = (effort.write)(&db, &json!("max")).body;
        assert_eq!(body["providers"]["codex"], json!({"model": "gpt-6.1-sol", "effort": "max"}));
        store(&db, "assistant", body);
        assert_eq!((entry(&db, "assistant.providers.codex.effort").read)(&db), json!("max"));
    }

    #[test]
    fn tiers_follow_the_reference() {
        let db = scratch();
        let tier = |key: &str, before: Value, after: Value| change_tier(&entry(&db, key), &before, &after);
        assert_eq!(tier("auth.enabled", json!(false), json!(true)), Tier::Card);
        assert_eq!(tier("assistant.instructions", json!(""), json!("x")), Tier::Card);
        assert_eq!(tier("assistant.digest.time", json!("08:00"), json!("09:00")), Tier::Direct);
        assert_eq!(tier("notifications.events.approval_request", json!(true), json!(false)), Tier::Card);
        assert_eq!(tier("notifications.events.approval_request", json!(false), json!(true)), Tier::Direct);
        assert_eq!(tier("notifications.events.done", json!(true), json!(false)), Tier::Direct);
        assert_eq!(tier("session_trace.retention_days", json!(30), json!(10)), Tier::Card);
        assert_eq!(tier("session_trace.retention_days", json!(30), json!(60)), Tier::Direct);
        assert_eq!(tier("assistant.telegram.enabled", json!(true), json!(false)), Tier::Card);
        assert!(check_value(&entry(&db, "session_trace.max_size_mb"), &json!(49)).is_err());
        assert!(check_value(&entry(&db, "assistant.quiet_hours.start"), &json!("25:00")).is_err());
    }

    #[test]
    fn the_card_file_and_file_review_limits_read_their_defaults_and_ask_only_when_lowered() {
        let db = scratch();
        let read = |key: &str| (entry(&db, key).read)(&db);
        assert_eq!(read("card_files.retention_days"), json!(30));
        assert_eq!(read("card_files.max_size_mb"), json!(5120));
        assert_eq!(read("session_baselines.retention_days"), json!(30));
        assert_eq!(read("session_baselines.max_size_mb"), Value::Null);
        store(&db, "card_files", json!({"retention_days": 14, "max_size_mb": 3072}));
        store(&db, "session_baselines", json!({"retention_days": 45, "max_size_mb": 2048}));
        assert_eq!((read("card_files.retention_days"), read("card_files.max_size_mb")), (json!(14), json!(3072)));
        assert_eq!((read("session_baselines.retention_days"), read("session_baselines.max_size_mb")), (json!(45), json!(2048)));

        let tier = |key: &str, before: Value, after: Value| change_tier(&entry(&db, key), &before, &after);
        assert_eq!(tier("card_files.retention_days", json!(30), json!(14)), Tier::Card);
        assert_eq!(tier("card_files.retention_days", json!(14), json!(30)), Tier::Direct);
        assert_eq!(tier("card_files.max_size_mb", json!(5120), json!(3072)), Tier::Card);
        assert_eq!(tier("session_baselines.retention_days", json!(30), json!(10)), Tier::Card);
        assert_eq!(tier("session_baselines.max_size_mb", Value::Null, json!(2048)), Tier::Card, "setting a limit where there was none deletes");
        assert_eq!(tier("session_baselines.max_size_mb", json!(2048), json!(1024)), Tier::Card);
        assert_eq!(tier("session_baselines.max_size_mb", json!(2048), json!(4096)), Tier::Direct);
        assert_eq!(tier("session_baselines.max_size_mb", json!(2048), Value::Null), Tier::Direct, "taking the limit off keeps everything");
    }

    #[test]
    fn the_card_file_and_file_review_limits_have_floors_the_assistant_cannot_go_under() {
        let db = scratch();
        assert!(check_value(&entry(&db, "card_files.retention_days"), &json!(2)).is_err());
        assert!(check_value(&entry(&db, "card_files.retention_days"), &json!(3)).is_ok());
        assert!(check_value(&entry(&db, "card_files.max_size_mb"), &json!(500)).is_err());
        assert!(check_value(&entry(&db, "session_baselines.retention_days"), &json!(6)).is_err());
        assert!(check_value(&entry(&db, "session_baselines.max_size_mb"), &json!(100)).is_err());
        assert!(check_value(&entry(&db, "session_baselines.max_size_mb"), &Value::Null).is_ok(), "null is the limit taken off");
        let write = (entry(&db, "session_baselines.max_size_mb").write)(&db, &Value::Null);
        assert_eq!((write.method, write.path.as_str(), write.body), ("PUT", "/api/settings/session-baselines", json!({"max_size_mb": null})));
        let write = (entry(&db, "card_files.max_size_mb").write)(&db, &json!(2048));
        assert_eq!((write.path.as_str(), write.body), ("/api/settings/card-files", json!({"max_size_mb": 2048})));
    }

    /// The user's decisions of 12/12/2026 (card 31960288): what loosens asks with a card, what tightens does not.
    #[test]
    fn loosening_asks_and_tightening_does_not_for_tools_permissions_and_channels() {
        let db = scratch();
        store(&db, "ai", json!({"providers":{"claude":{"type":"agent-sdk"}}}));
        let tier = |key: &str, before: Value, after: Value| change_tier(&entry(&db, key), &before, &after);
        // (a) tools and permissions
        assert_eq!(tier("ai.ppm_tools.open_file", json!(false), json!(true)), Tier::Card);
        assert_eq!(tier("ai.ppm_tools.open_file", json!(true), json!(false)), Tier::Direct);
        assert_eq!(tier("ai.providers.claude.permission_mode", json!("default"), json!("bypassPermissions")), Tier::Card);
        assert_eq!(tier("ai.providers.claude.permission_mode", json!("acceptEdits"), json!("plan")), Tier::Direct);
        assert_eq!(tier("assistant.permission_mode", json!("ask"), json!("full")), Tier::Card);
        assert_eq!(tier("assistant.permission_mode", json!("full"), json!("ask")), Tier::Direct);
        for key in ["assistant.act_on_own", "assistant.auto_readonly_commands"] {
            assert_eq!(tier(key, json!(false), json!(true)), Tier::Card, "{key}");
            assert_eq!(tier(key, json!(true), json!(false)), Tier::Direct, "{key}");
        }
        assert_eq!(tier("assistant.rule_changes_need_approval", json!(true), json!(false)), Tier::Card);
        assert_eq!(tier("assistant.rule_changes_need_approval", json!(false), json!(true)), Tier::Direct);
        assert_eq!(tier("assistant.db_write_connections", json!([1]), json!([1, 2])), Tier::Card);
        assert_eq!(tier("assistant.db_write_connections", json!([1, 2]), json!([1])), Tier::Direct);
        assert_eq!(tier("assistant.manager_default_mode", json!("default"), json!("bypassPermissions")), Tier::Card);
        assert_eq!(tier("assistant.manager_default_mode", json!("bypassPermissions"), json!("default")), Tier::Direct);
        // (b) notification channels
        for key in ["notifications.telegram", "notifications.ntfy"] {
            assert_eq!(tier(key, json!(true), json!(false)), Tier::Card, "{key}");
            assert_eq!(tier(key, json!(false), json!(true)), Tier::Direct, "{key}");
        }
        // (c) PPM's login: switching it on still asks; switching it off is never the Assistant's.
        let auth = entry(&db, "auth.enabled");
        assert_eq!(tier("auth.enabled", json!(false), json!(true)), Tier::Card);
        assert!(auth.never.unwrap()(&json!(false)).is_some());
        assert!(auth.never.unwrap()(&json!(true)).is_none());
    }

    #[test]
    fn provider_rows_follow_the_providers_configured_now() {
        let db = scratch();
        assert!(matches!(lookup(&db, "ai.providers.claude.model"), Lookup::Setting(_)));
        assert!(matches!(lookup(&db, "ai.providers.mine.model"), Lookup::Unknown));
        store(&db, "ai", json!({"providers":{"mine":{"type":"cli","model":"m"}}}));
        let e = entry(&db, "ai.providers.mine.permission_mode");
        assert_eq!((e.read)(&db), json!("default"));
        assert_eq!(change_tier(&e, &json!("default"), &json!("acceptEdits")), Tier::Card, "a mode that asks less asks with a card");
        assert_eq!(change_tier(&e, &json!("default"), &json!("plan")), Tier::Direct);
        assert_eq!((e.write)(&db, &json!("plan")).body, json!({"providers":{"mine":{"permission_mode":"plan"}}}));
        assert!(matches!(entry(&db, "ai.default_provider").spec, Spec::Enum { ref values, .. } if values.contains(&"mine".to_owned())));
    }

    #[test]
    fn voice_cleanup_expansion_voice_words_validation_and_ppm_tools_match_reference() {
        let db = scratch();
        db.execute_batch("CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL, sort_order INTEGER NOT NULL);").unwrap();
        db.execute("INSERT INTO projects VALUES('demo', '/tmp/demo', 0)", []).unwrap();

        // voice.cleanup_enabled expands to both surfaces
        let clean = entry(&db, "voice.cleanup_enabled");
        assert_eq!((clean.read)(&db), json!(false));
        let expanded = (clean.expand.unwrap())(&json!(true));
        assert_eq!(
            expanded,
            vec![
                ("voice.transcript_fix.composer".into(), json!("haiku")),
                ("voice.transcript_fix.telegram".into(), json!("haiku")),
            ]
        );

        // voice.learned.<project> & voice.learning.<project>
        store(&db, "voice_message", json!({
            "projects": {
                "demo": {
                    "words": [],
                    "learned": [
                        {"word": "Hono", "from": "hồ nô", "at": "2099-01-01T00:00:00.000Z", "source": "edit"},
                        {"word": "PPM", "from": "BPM", "at": "2099-01-01T00:00:00.000Z", "source": "edit"}
                    ],
                    "candidates": [
                        {"from": "clot", "to": "Claude", "hits": 1, "at": "2099-01-01T00:00:00.000Z"},
                        {"from": "clod", "to": "Claude", "hits": 1, "at": "2099-01-01T00:00:00.000Z"}
                    ],
                    "blocked": [
                        {"word": "Rust", "from": "rớt", "at": "2099-01-01T00:00:00.000Z"}
                    ]
                }
            }
        }));
        let learned = entry(&db, "voice.learned.demo");
        let cur = (learned.read)(&db);
        assert_eq!(cur, json!(["hồ nô → Hono", "BPM → PPM"]));
        let validate = learned.validate.as_ref().unwrap();
        // Adding a brand new pair not in blocked is refused
        let add_err = validate(&db, &json!(["hồ nô → Hono", "BPM → PPM", "foo → Bar"]), &cur).unwrap();
        assert!(add_err.contains("was not taken out of this list before"), "unexpected: {add_err}");
        // Removing "BPM → PPM" and restoring blocked "rớt → Rust" is allowed
        let next = json!(["hồ nô → Hono", "rớt → Rust"]);
        assert!(validate(&db, &next, &cur).is_none());
        let w = (learned.write)(&db, &next);
        assert_eq!(w.path, "/api/speech/voice-settings");
        assert_eq!(w.body, json!({"project": "demo", "removeLearned": ["PPM"], "restoreBlocked": ["Rust"]}));

        // voice.learning.<project>: removing only one sibling teaching "Claude" is refused
        let learning = entry(&db, "voice.learning.demo");
        let cur_l = (learning.read)(&db);
        assert_eq!(cur_l, json!(["clot → Claude", "clod → Claude"]));
        let l_val = learning.validate.as_ref().unwrap();
        let sib_err = l_val(&db, &json!(["clod → Claude"]), &cur_l).unwrap();
        assert!(sib_err.contains("both teach \"Claude\""), "unexpected: {sib_err}");
        assert!(l_val(&db, &json!([]), &cur_l).is_none());
        assert_eq!(
            (learning.write)(&db, &json!([])).body,
            json!({"project": "demo", "skipLearning": ["Claude", "Claude"], "restoreBlocked": []})
        );

        // ai.ppm_tools.* defaults and writes
        assert_eq!((entry(&db, "ai.ppm_tools.open_file").read)(&db), json!(false));
        assert_eq!((entry(&db, "ai.ppm_tools.vault_list").read)(&db), json!(false));
        assert_eq!((entry(&db, "ai.ppm_tools.memory_search").read)(&db), json!(false));
        assert_eq!((entry(&db, "ai.ppm_tools.db_query").read)(&db), json!(true));
        assert_eq!(change_tier(&entry(&db, "ai.ppm_tools.db_query"), &json!(false), &json!(true)), Tier::Card);
        assert_eq!(change_tier(&entry(&db, "ai.ppm_tools.db_query"), &json!(true), &json!(false)), Tier::Direct);
        assert_eq!(
            (entry(&db, "ai.ppm_tools.db_query").write)(&db, &json!(false)),
            WriteCall { method: "PUT", path: "/api/settings/ai".into(), body: json!({"ppm_tools": {"db_query": false}}) }
        );
        // Feature intro sibling propagation: turning on one memory tool makes unset siblings read true
        store(&db, "ai", json!({"tab_tools": true, "ppm_tools": {"memory_search": true}}));
        assert_eq!((entry(&db, "ai.ppm_tools.open_file").read)(&db), json!(true));
        assert_eq!((entry(&db, "ai.ppm_tools.memory_read").read)(&db), json!(true));
    }
}
