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
    ("acceptEdits", "Accept edits"),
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

/// Keys the Assistant's settings route keeps as stored when a body leaves them out. The rest — instructions,
/// providers, MCP servers — must always be sent.
const KEPT_WHEN_UNNAMED: [&str; 14] = [
    "digest", "quiet_hours", "timezone", "manager_default_mode", "manager_template", "restart_news", "persona", "auto_readonly_commands", "act_on_own",
    "permission_mode", "db_write_connections", "settings_tools", "main_session", "report_file_dirs",
];

fn row(db: &Connection, key: &str) -> Value {
    crate::notifications::read(db, key).unwrap_or(Value::Null)
}
fn ai(db: &Connection) -> Value {
    crate::chat::prepare::config(db).unwrap_or(Value::Null)
}
fn put(path: &str, body: Value) -> WriteCall {
    WriteCall { method: "PUT", path: path.into(), body }
}
fn lowered(before: &Value, after: &Value) -> bool {
    matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if a < b)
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

struct Base {
    key: String,
    category: &'static str,
    label: String,
    tier: Tier,
    spec: Spec,
}
impl Base {
    fn direct(key: impl Into<String>, category: &'static str, label: impl Into<String>, spec: Spec) -> Self {
        Self { key: key.into(), category, label: label.into(), tier: Tier::Direct, spec }
    }
    fn card(key: impl Into<String>, category: &'static str, label: impl Into<String>, spec: Spec) -> Self {
        Self { tier: Tier::Card, ..Self::direct(key, category, label, spec) }
    }
    fn with(self, read: impl Fn(&Connection) -> Value + Send + Sync + 'static, write: impl Fn(&Connection, &Value) -> WriteCall + Send + Sync + 'static) -> Entry {
        Entry {
            key: self.key, category: self.category, label: self.label, tier: self.tier, card_reason: None, card_when: None, card_when_text: None, spec: self.spec,
            read: Box::new(read), write: Box::new(write), warn: None, note: None,
        }
    }
}
impl Entry {
    fn reason(mut self, why: &'static str) -> Self {
        self.card_reason = Some(why);
        self
    }
    fn warns(mut self, f: fn(&Value) -> Option<String>) -> Self {
        self.warn = Some(f);
        self
    }
    fn noted(mut self, note: &'static str) -> Self {
        self.note = Some(note);
        self
    }
    fn when(mut self, f: fn(&Value, &Value) -> bool, text: &'static str) -> Self {
        self.card_when = Some(f);
        self.card_when_text = Some(text);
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
            .warns(|v| (v == &json!(false)).then(|| "Anyone who can reach this PPM's address can use it, with no password.".into())),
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
        out.push(Base::direct(format!("notifications.{field}"), "notifications", label, spec).with(
            move |db| crate::notifications::settings::resolve(Some(&row(db, "notifications")))[field].clone(),
            move |_, v| put("/api/notifications/settings", json!({field:v})),
        ));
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
fn write_assistant(db: &Connection, change: impl FnOnce(&mut Value)) -> WriteCall {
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
        assistant_row("restart_news", "Tell me what happened while PPM restarted", direct, BOOL(), |s| s["restart_news"].clone(), |s, v| s["restart_news"] = v.clone()),
        assistant_row("instructions", "Instructions", card, text(INSTRUCTIONS_MAX_CHARS), |s| s["instructions"].clone(), |s, v| s["instructions"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row("persona.name", "Persona → Name", card, Spec::Text { max_length: 32, multiline: false }, |s| s["persona"]["name"].clone(), |s, v| s["persona"]["name"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row("persona.soul", "Persona → Personality", card, text(2000), |s| s["persona"]["soul"].clone(), |s, v| s["persona"]["soul"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row("manager_template", "Template for new manager rules", card, text(32_000), |s| s["manager_template"].clone(), |s, v| s["manager_template"] = v.clone()).reason(TRUSTED_TEXT),
        assistant_row(
            "permission_mode", "Permissions (Full or Ask)", card, choice(list(&["full", "ask"]), ASSISTANT_MODE_LABELS),
            |s| s.get("permission_mode").cloned().unwrap_or(Value::Null), |s, v| s["permission_mode"] = v.clone(),
        )
        .reason(ASSISTANT_PERMISSIONS),
        assistant_row("act_on_own", "Let the Assistant act on its own", card, BOOL(), |s| s["act_on_own"].clone(), |s, v| s["act_on_own"] = v.clone()).reason(ASSISTANT_PERMISSIONS),
        assistant_row("auto_readonly_commands", "Run read-only commands without asking", card, BOOL(), |s| s["auto_readonly_commands"].clone(), |s, v| s["auto_readonly_commands"] = v.clone())
            .reason(ASSISTANT_PERMISSIONS),
        assistant_row(
            "db_write_connections", "Connections it writes to without a card", card, Spec::IdList { max_items: 100 }, |s| s["db_write_connections"].clone(),
            |s, v| s["db_write_connections"] = v.clone(),
        )
        .reason(ASSISTANT_PERMISSIONS),
        assistant_row(
            "manager_default_mode", "Mode new manager chats run in", card, choice(list(&MANAGER_MODES), MODE_LABELS), |s| s["manager_default_mode"].clone(),
            |s, v| s["manager_default_mode"] = v.clone(),
        )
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
            Base::card(format!("ai.providers.{id}.permission_mode"), "ai-provider", format!("AI Provider → {name} → Execution mode"), choice(list(&PERMISSION_MODES), MODE_LABELS))
                .with(
                    move |db| ai(db)["providers"][&moded]["permission_mode"].clone().as_str().map(|s| json!(s)).unwrap_or(json!("default")),
                    set(id.clone(), "permission_mode"),
                )
                .reason(PERMISSIONS)
                .warns(|v| (v == &json!("bypassPermissions")).then(|| "New chats of this provider will run every tool without asking.".into())),
        );
    }
    out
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
    ];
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
            |db| {
                let stored: Option<String> = db.query_row("SELECT value FROM config WHERE key='account_strategy'", [], |r| r.get(0)).ok();
                json!(stored.unwrap_or_else(|| "round-robin".into()))
            },
            |_, v| put("/api/accounts/settings", json!({"strategy":v})),
        )
        .reason("It changes which account is charged"),
    );
    out.extend(assistant_rows());
    out.extend(telegram_rows());
    out.push(
        Base::card("design.instructions", "design", "Design → Instructions for design chats", Spec::Text { max_length: 8192, multiline: true })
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
    out.extend(ai_rows(db));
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
    fn the_query_log_limits_and_the_account_strategy_are_entries_with_the_references_reads_and_tiers() {
        let db = scratch();
        db.execute_batch("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        assert_eq!((entry(&db, "query_audit.retention_days").read)(&db), json!(30));
        assert_eq!((entry(&db, "query_audit.max_size_mb").read)(&db), json!(500));
        assert_eq!((entry(&db, "accounts.strategy").read)(&db), json!("round-robin"));
        store(&db, "query_audit", json!({"retention_days":9,"max_size_mb":40}));
        db.execute("INSERT INTO config(key,value) VALUES('account_strategy','lowest-usage')", []).unwrap();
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
        for kept in ["act_on_own", "permission_mode", "quiet_hours", "persona", "restart_news"] {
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
    fn provider_rows_follow_the_providers_configured_now() {
        let db = scratch();
        assert!(matches!(lookup(&db, "ai.providers.claude.model"), Lookup::Setting(_)));
        assert!(matches!(lookup(&db, "ai.providers.mine.model"), Lookup::Unknown));
        store(&db, "ai", json!({"providers":{"mine":{"type":"cli","model":"m"}}}));
        let e = entry(&db, "ai.providers.mine.permission_mode");
        assert_eq!((e.read)(&db), json!("default"));
        assert_eq!(e.tier, Tier::Card);
        assert_eq!((e.write)(&db, &json!("plan")).body, json!({"providers":{"mine":{"permission_mode":"plan"}}}));
        assert!(matches!(entry(&db, "ai.default_provider").spec, Spec::Enum { ref values, .. } if values.contains(&"mine".to_owned())));
    }
}
