//! Slice (d) Family 2a — the notification channels (`b22b8718`):
//! - `ppm notify` (`settings-notify-cmd.ts`): `get`, `set`, `delay`, `ntfy set|remove|test`,
//!   `telegram chats|remove|connect`, `push test`
//! - `ppm telegram-bot` (`settings-telegram-bot-cmd.ts`): `get`, `set`, `remove`, `test`
//! - `ppm ppmbot` (`settings-ppmbot-cmd.ts`): `get`, `set`, `token`, `chats`, `revoke`, `connect`
//!
//! Each command reaches the running PPM through the same routes Settings calls; only the
//! `serverOnly` ones refuse to write when no PPM holds the database.

use super::{
    encode_uri_component, fail, js_field, js_truthy, js_value_string, pretty_json, ppm_api_request,
    refuse_in_ai_chat, secret::prompt_secret, settings_request, C_DIM, C_GREEN, C_RESET, C_YELLOW,
    DEFAULT_TIMEOUT,
};
use crate::cli::client::CliClient;
use super::cmdr::{Cmd, Matches};
use chrono::TimeZone;
use serde_json::{json, Map, Value};

const NOTIFY_WHERE: &str = "Settings → Notifications";
const BOT_WHERE: &str = "Settings → Notifications → Telegram";
const PPMBOT_WHERE: &str = "Settings → PPM Assistant → Telegram";
const PPMBOT_SERVER_ONLY: &str = "The Assistant's Telegram bridge runs inside the running PPM.";
const CONNECT_SERVER_ONLY: &str = "A connect link waits for its chat inside the running PPM.";
const MAX_NOTIFICATION_DELAY_SECONDS: u32 = 3600;
const CHANNELS: [&str; 2] = ["telegram", "ntfy"];

/// `NOTIFICATION_EVENTS` and the label of `NOTIFICATION_EVENT_COPY` (`notification-settings.ts`).
const EVENTS: [(&str, &str); 11] = [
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

pub(super) fn family(name: &str) -> Cmd {
    match name {
        "notify" => notify_family(),
        "telegram-bot" => Cmd::new("telegram-bot", "The Telegram bot notifications are sent through")
            .sub(
                Cmd::new("get", "Show the bot (its token only as the first characters)")
                    .opt("--json", "Print JSON"),
            )
            .sub(
                Cmd::new(
                    "set",
                    "Replace the bot's token, typed at the terminal; Telegram is asked whether it is real first",
                )
                .required_opt("--token-prompt", "Type the token from @BotFather at the terminal"),
            )
            .sub(Cmd::new(
                "remove",
                "Forget the bot; no Telegram notification is sent until another is set",
            ))
            .sub(Cmd::new("test", "Send a test notification to every connected chat")),
        "ppmbot" => Cmd::new("ppmbot", "PPM Assistant on Telegram: its switch, bot and connected chats")
            .sub(
                Cmd::new("get", "Show the switch, the bot and whether the bridge is running")
                    .opt("--json", "Print JSON"),
            )
            .sub(Cmd::new(
                "set <setting> <value>",
                "enabled true|false, show-tool-calls true|false, or debounce <0-30000 ms>",
            ))
            .sub(
                Cmd::new(
                    "token",
                    "Set the Assistant's bot token (typed at the terminal) or remove it",
                )
                .opt("--token-prompt", "Type the token from @BotFather at the terminal")
                .opt("--remove", "Remove the bot; the bridge stops"),
            )
            .sub(
                Cmd::new("chats", "List the chats that may talk to the Assistant")
                    .opt("--json", "Print JSON"),
            )
            .sub(Cmd::new(
                "revoke <chatId>",
                "Disconnect a chat: not one more message from it reaches the Assistant",
            ))
            .sub(
                Cmd::new(
                    "connect",
                    "Make a one-time link: the chat that opens it may talk to the Assistant",
                )
                .opt("--cancel", "Withdraw the open link"),
            ),
        other => unreachable!("not a notify family: {other}"),
    }
}

fn notify_family() -> Cmd {
    let events = EVENTS.map(|(e, _)| e).join(", ");
    Cmd::new("notify", "What PPM notifies you about, and through which channels")
        .sub(
            Cmd::new("get", "Show the events, the delay and the channels").opt("--json", "Print JSON"),
        )
        .sub(Cmd::new(
            "set <event> <state>",
            &format!("Switch an event ({events}) or a channel (telegram, ntfy) on or off"),
        ))
        .sub(Cmd::new(
            "delay <seconds>",
            &format!(
                "Wait this long, and send only if nobody has looked by then (0 sends at once; at most {MAX_NOTIFICATION_DELAY_SECONDS})"
            ),
        ))
        .sub(
            Cmd::new("ntfy", "The ntfy server and topic notifications are published to")
                .sub(
                    Cmd::new(
                        "set",
                        "Set the server and topic; the server is checked first. A new server drops the old server's token",
                    )
                    .opt("--server <url>", "e.g. https://ntfy.sh (default: the current one)")
                    .opt(
                        "--topic <topic>",
                        "1 to 64 letters, digits, - or _ (default: the current one)",
                    )
                    .opt("--token-prompt", "Type an access token at the terminal"),
                )
                .sub(Cmd::new(
                    "remove",
                    "Stop publishing to ntfy and forget the server, topic and token",
                ))
                .sub(Cmd::new("test", "Publish a test notification")),
        )
        .sub(
            Cmd::new(
                "telegram",
                "The Telegram chats notifications go to (the bot: `ppm telegram-bot`)",
            )
            .sub(
                Cmd::new("chats", "List the chats receiving notifications").opt("--json", "Print JSON"),
            )
            .sub(Cmd::new("remove <chatId>", "Stop sending notifications to a chat"))
            .sub(
                Cmd::new(
                    "connect",
                    "Make a one-time link: the chat that opens it receives notifications",
                )
                .opt("--cancel", "Withdraw the open link"),
            ),
        )
        .sub(
            Cmd::new("push", "Browser push (subscribing is done in each browser)").sub(
                Cmd::new("test", "Send a test push to every subscribed browser, or one")
                    .opt("--device <id>", "Only this browser (see `ppm notify get --json`)"),
            ),
        )
        .sub(
            Cmd::new("feed", "Show the notifications PPM sent, newest first, secrets masked")
                .opt_default("-n, --limit <n>", "How many (at most 200)", "\"20\"")
                .opt("--unread", "Only the ones not read yet")
                .opt("-p, --project <name>", "Only this project's (an AI chat sees only the project it runs in)")
                .opt("--json", "Print JSON"),
        )
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    let path: Vec<&str> = m.path.iter().map(String::as_str).collect();
    match path.as_slice() {
        ["notify", "get"] => notify_get(client, &m).await,
        ["notify", "set"] => notify_set(client, &m).await,
        ["notify", "delay"] => notify_delay(client, &m).await,
        ["notify", "ntfy", "set"] => ntfy_set(client, &m).await,
        ["notify", "ntfy", "remove"] => ntfy_remove(client).await,
        ["notify", "ntfy", "test"] => ntfy_test(client).await,
        ["notify", "telegram", "chats"] => tg_chats(client, &m).await,
        ["notify", "telegram", "remove"] => tg_remove(client, &m).await,
        ["notify", "telegram", "connect"] => tg_connect(client, &m).await,
        ["notify", "push", "test"] => push_test(client, &m).await,
        ["notify", "feed"] => notify_feed(client, &m),
        ["telegram-bot", "get"] => bot_get(client, &m).await,
        ["telegram-bot", "set"] => bot_set(client).await,
        ["telegram-bot", "remove"] => bot_remove(client).await,
        ["telegram-bot", "test"] => bot_test(client).await,
        ["ppmbot", "get"] => ppmbot_get(client, &m).await,
        ["ppmbot", "set"] => ppmbot_set(client, &m).await,
        ["ppmbot", "token"] => ppmbot_token(client, &m).await,
        ["ppmbot", "chats"] => ppmbot_chats(client, &m).await,
        ["ppmbot", "revoke"] => ppmbot_revoke(client, &m).await,
        ["ppmbot", "connect"] => ppmbot_connect(client, &m).await,
        other => unreachable!("cmdr matched a path no handler owns: {other:?}"),
    }
}

fn arg<'a>(m: &'a Matches, i: usize) -> &'a str {
    m.arg(i).expect("cmdr checked the required operands")
}

/// An option value that is set and not empty (`opts.x` in a JS condition).
fn truthy_value<'a>(m: &'a Matches, long: &str) -> Option<&'a str> {
    m.value(long).filter(|v| !v.is_empty())
}

async fn notifications(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    server_only: Option<&str>,
) -> Value {
    ppm_api_request(
        client,
        method,
        &format!("/notifications{sub}"),
        body,
        DEFAULT_TIMEOUT,
        server_only,
    )
    .await
    .unwrap_or_else(|e| fail(&e))
}

async fn settings(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    server_only: Option<&str>,
) -> Value {
    settings_request(client, method, sub, body, DEFAULT_TIMEOUT, server_only)
        .await
        .unwrap_or_else(|e| fail(&e))
}

/// `a.b.length` of a parsed answer: the number of elements of an array, else 0 (the commands only
/// read lists the server always sends).
fn len_of(v: &Value, key: &str) -> usize {
    v.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

/// `JSON.stringify(status.chats, null, 2)`: a missing field prints as `undefined`.
fn print_json_field(v: &Value, key: &str) {
    match v.get(key) {
        Some(inner) => println!("{}", pretty_json(inner)),
        None => println!("undefined"),
    }
}

/// `${x ? "on " : "off"}`
fn on_off(v: &Value) -> &'static str {
    if js_truthy(v) {
        "on "
    } else {
        "off"
    }
}

// =========================================================================
// `ppm notify`
// =========================================================================

fn print_notify_settings(s: &Value, ntfy: &Value, tg: &Value, push: &Value) {
    for (event, label) in EVENTS {
        println!(
            "{:<17} {}  {C_DIM}{label}{C_RESET}",
            event,
            on_off(&s["events"][event])
        );
    }
    println!("delay             {}s", js_field(s, "delay_seconds"));
    let tg_note = if js_truthy(&tg["configured"]) {
        let name = tg
            .get("botUsername")
            .filter(|v| !v.is_null())
            .map(js_value_string)
            .unwrap_or_else(|| "bot".into());
        format!("@{name}, {} chat(s)", len_of(tg, "chats"))
    } else {
        "no bot (ppm telegram-bot set)".into()
    };
    println!("telegram          {}  {C_DIM}{tg_note}{C_RESET}", on_off(&s["telegram"]));
    let ntfy_note = if js_truthy(&ntfy["configured"]) {
        format!(
            "{}/{}{}",
            js_field(ntfy, "server"),
            js_field(ntfy, "topic"),
            if js_truthy(&ntfy["tokenSet"]) { " (token set)" } else { "" }
        )
    } else {
        "not set up".into()
    };
    println!("ntfy              {}  {C_DIM}{ntfy_note}{C_RESET}", on_off(&s["ntfy"]));
    println!(
        "push              {C_DIM}{} browser(s); turned on in each browser{C_RESET}",
        len_of(push, "devices")
    );
}

async fn notify_get(client: &mut CliClient, m: &Matches) {
    let settings = notifications(client, "GET", "/settings", None, None).await;
    let ntfy = notifications(client, "GET", "/ntfy", None, None).await;
    let mut telegram = notifications(client, "GET", "/telegram", None, None).await;
    let push = notifications(client, "GET", "/push", None, None).await;
    if m.flag("--json") {
        // `{ ...telegram, connect: undefined }`: JSON.stringify leaves `connect` out.
        if let Some(obj) = telegram.as_object_mut() {
            obj.shift_remove("connect");
        }
        let out = json!({
            "settings": settings,
            "ntfy": ntfy,
            "telegram": telegram,
            "pushDevices": len_of(&push, "devices"),
        });
        println!("{}", pretty_json(&out));
    } else {
        print_notify_settings(&settings, &ntfy, &telegram, &push);
    }
}

async fn notify_set(client: &mut CliClient, m: &Matches) {
    let (event, state) = (arg(m, 0), arg(m, 1));
    if state != "on" && state != "off" {
        fail("Give on or off");
    }
    let is_channel = CHANNELS.contains(&event);
    if !is_channel && !EVENTS.iter().any(|(e, _)| *e == event) {
        let all: Vec<&str> = EVENTS.iter().map(|(e, _)| *e).chain(CHANNELS).collect();
        fail(&format!("\"{event}\" is not an event or channel: {}", all.join(", ")));
    }
    if state == "off" {
        refuse_in_ai_chat("Switching a notification off", NOTIFY_WHERE);
    }
    let on = state == "on";
    let body = if is_channel {
        json!({ event: on })
    } else {
        json!({ "events": { event: on } })
    };
    notifications(client, "PUT", "/settings", Some(body), None).await;
    println!("{C_GREEN}Notifications:{C_RESET} {event} {state}");
}

/// `/^\d+$/.test(raw)` and its `Number(raw)`.
fn whole_seconds(raw: &str) -> Option<f64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<f64>().ok()
}

async fn notify_delay(client: &mut CliClient, m: &Matches) {
    let raw = arg(m, 0);
    let n = match whole_seconds(raw) {
        Some(n) if n <= f64::from(MAX_NOTIFICATION_DELAY_SECONDS) => n as u32,
        _ => fail(&format!(
            "Give a whole number of seconds from 0 to {MAX_NOTIFICATION_DELAY_SECONDS}"
        )),
    };
    notifications(client, "PUT", "/settings", Some(json!({ "delay_seconds": n })), None).await;
    println!("{C_GREEN}Delay:{C_RESET} {n}s");
}

async fn ntfy_set(client: &mut CliClient, m: &Matches) {
    refuse_in_ai_chat("Where notifications are published", NOTIFY_WHERE);
    let current = notifications(client, "GET", "/ntfy", None, None).await;
    let held = |key: &str| current.get(key).and_then(Value::as_str).unwrap_or("");
    // `opts.server ?? current.server`: only an option that was not given falls back.
    let server = m.value("--server").unwrap_or_else(|| held("server"));
    let topic = m.value("--topic").unwrap_or_else(|| held("topic"));
    if server.is_empty() || topic.is_empty() {
        fail("Give --server and --topic");
    }
    let mut body = Map::new();
    body.insert("server".into(), json!(server));
    body.insert("topic".into(), json!(topic));
    let token_prompt = m.flag("--token-prompt");
    if token_prompt {
        let token = prompt_secret(
            "ntfy access token (blank for none): ",
            "An ntfy access token",
            NOTIFY_WHERE,
        );
        body.insert("token".into(), json!(token));
    }
    let next = notifications(client, "PUT", "/ntfy", Some(Value::Object(body)), None).await;
    println!(
        "{C_GREEN}ntfy:{C_RESET} {}/{}{}",
        js_field(&next, "server"),
        js_field(&next, "topic"),
        if js_truthy(&next["tokenSet"]) { " (token set)" } else { "" }
    );
    if js_truthy(&current["tokenSet"]) && !js_truthy(&next["tokenSet"]) && !token_prompt {
        println!(
            "{C_YELLOW}The old server's token was dropped:{C_RESET} it is never sent to another server."
        );
    }
}

async fn ntfy_remove(client: &mut CliClient) {
    refuse_in_ai_chat("Removing a notification channel", NOTIFY_WHERE);
    notifications(client, "DELETE", "/ntfy", None, None).await;
    println!("{C_GREEN}ntfy removed.{C_RESET}");
}

async fn ntfy_test(client: &mut CliClient) {
    notifications(client, "POST", "/ntfy/test", Some(json!({})), None).await;
    println!("{C_GREEN}Sent.{C_RESET}");
}

async fn tg_chats(client: &mut CliClient, m: &Matches) {
    let status = notifications(client, "GET", "/telegram", None, None).await;
    if m.flag("--json") {
        return print_json_field(&status, "chats");
    }
    if !js_truthy(&status["configured"]) {
        println!("{C_DIM}No bot yet: ppm telegram-bot set --token-prompt{C_RESET}");
    } else if len_of(&status, "chats") == 0 {
        println!("{C_DIM}No chat connected: ppm notify telegram connect{C_RESET}");
    }
    print_chats(&status);
}

fn print_chats(status: &Value) {
    for chat in status["chats"].as_array().into_iter().flatten() {
        println!("{}  {}", js_field(chat, "chatId"), js_field(chat, "name"));
    }
}

async fn tg_remove(client: &mut CliClient, m: &Matches) {
    let chat_id = arg(m, 0);
    refuse_in_ai_chat("Removing a notification chat", NOTIFY_WHERE);
    notifications(
        client,
        "DELETE",
        &format!("/telegram/chats/{}", encode_uri_component(chat_id)),
        None,
        None,
    )
    .await;
    println!("{C_GREEN}Removed:{C_RESET} {chat_id}");
}

/// `new Date(ms).toLocaleTimeString()` in the `en-US` locale Bun answers with: `7:20:00 AM`,
/// in the machine's time zone. A value that is no valid time is `Invalid Date`.
fn locale_time(ms: &Value) -> String {
    let Some(ms) = ms.as_f64().filter(|f| f.is_finite() && f.abs() <= 8.64e15) else {
        return "Invalid Date".into();
    };
    match chrono::Local.timestamp_millis_opt(ms.trunc() as i64) {
        chrono::LocalResult::Single(t) => t.format("%-I:%M:%S %p").to_string(),
        _ => "Invalid Date".into(),
    }
}

/// A one-time Telegram link: whoever opens it first is connected, so it is shown to a person only.
fn print_connect_link(link: &Value) {
    println!("{C_GREEN}Open this in Telegram:{C_RESET} {}", js_field(link, "url"));
    println!(
        "{C_DIM}Works once, until {}{C_RESET}",
        locale_time(link.get("expiresAt").unwrap_or(&Value::Null))
    );
}

async fn tg_connect(client: &mut CliClient, m: &Matches) {
    if m.flag("--cancel") {
        notifications(client, "DELETE", "/telegram/connect", None, Some(CONNECT_SERVER_ONLY)).await;
        return println!("{C_GREEN}Link withdrawn.{C_RESET}");
    }
    refuse_in_ai_chat("A link that connects a chat to notifications", NOTIFY_WHERE);
    let link = notifications(
        client,
        "POST",
        "/telegram/connect",
        Some(json!({})),
        Some(CONNECT_SERVER_ONLY),
    )
    .await;
    print_connect_link(&link);
}

async fn push_test(client: &mut CliClient, m: &Matches) {
    let body = match truthy_value(m, "--device") {
        Some(id) => json!({ "id": id }),
        None => json!({}),
    };
    let r = notifications(client, "POST", "/push/test", Some(body), None).await;
    println!("{C_GREEN}Sent:{C_RESET} {} browser(s)", js_field(&r, "sent"));
}

// =========================================================================
// `ppm telegram-bot`
// =========================================================================

fn print_bot(bot: &Value) {
    if !js_truthy(&bot["bot_token"]) {
        return println!(
            "{C_DIM}No notification bot. Set one with: ppm telegram-bot set --token-prompt{C_RESET}"
        );
    }
    let name = if js_truthy(&bot["bot_username"]) {
        format!("@{}", js_field(bot, "bot_username"))
    } else {
        "(name not known yet)".into()
    };
    println!("Bot:   {name}");
    println!("Token: {}", js_field(bot, "bot_token"));
}

async fn bot_get(client: &mut CliClient, m: &Matches) {
    let current = settings(client, "GET", "/telegram", None, None).await;
    if m.flag("--json") {
        println!("{}", pretty_json(&current));
    } else {
        print_bot(&current);
    }
}

async fn bot_set(client: &mut CliClient) {
    let token = prompt_secret(
        "Bot token from @BotFather: ",
        "The notification bot's token",
        BOT_WHERE,
    );
    if token.is_empty() {
        fail("No token typed; nothing was changed. Remove the bot with `ppm telegram-bot remove`.");
    }
    let saved = settings(client, "PUT", "/telegram", Some(json!({ "bot_token": token })), None).await;
    let who = if js_truthy(&saved["bot_username"]) {
        format!("@{}", js_field(&saved, "bot_username"))
    } else {
        "bot".into()
    };
    println!("{C_GREEN}Saved:{C_RESET} {who}. Connect a chat with `ppm notify telegram connect`.");
}

async fn bot_remove(client: &mut CliClient) {
    refuse_in_ai_chat("Removing the notification bot", BOT_WHERE);
    settings(client, "PUT", "/telegram", Some(json!({ "bot_token": "" })), None).await;
    println!("{C_GREEN}Notification bot removed.{C_RESET}");
}

async fn bot_test(client: &mut CliClient) {
    settings(client, "POST", "/telegram/test", Some(json!({})), None).await;
    println!("{C_GREEN}Sent.{C_RESET}");
}

// =========================================================================
// `ppm ppmbot`
// =========================================================================

/// The write routes of PPMBot's `clawbot` family: the running PPM only.
async fn clawbot_write(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
) -> Value {
    settings(client, method, &format!("/clawbot{sub}"), body, Some(PPMBOT_SERVER_ONLY)).await
}

async fn ppmbot_get(client: &mut CliClient, m: &Matches) {
    let options = settings(client, "GET", "/clawbot", None, None).await;
    let status = settings(client, "GET", "/clawbot/telegram", None, None).await;
    if m.flag("--json") {
        // `{ ...options, ...status, connect: { active: status.connect.active } }`: a later
        // spread overwrites a key in the place the first one gave it.
        let mut out = options.as_object().cloned().unwrap_or_default();
        for (k, v) in status.as_object().into_iter().flatten() {
            out.insert(k.clone(), v.clone());
        }
        let mut connect = Map::new();
        if let Some(active) = status.get("connect").and_then(|c| c.get("active")) {
            connect.insert("active".into(), active.clone());
        }
        out.insert("connect".into(), Value::Object(connect));
        return println!("{}", pretty_json(&Value::Object(out)));
    }
    println!(
        "Enabled:         {}{}",
        yes_no(&options["enabled"]),
        if js_truthy(&status["running"]) { " (running)" } else { "" }
    );
    let bot = if js_truthy(&status["configured"]) {
        let name = status
            .get("botUsername")
            .filter(|v| !v.is_null())
            .map(js_value_string)
            .unwrap_or_else(|| "bot".into());
        format!("@{name}")
    } else {
        "(none: ppm ppmbot token --token-prompt)".into()
    };
    println!("Bot:             {bot}");
    println!("Show tool calls: {}", yes_no(&options["show_tool_calls"]));
    println!("Debounce:        {} ms", js_field(&options, "debounce_ms"));
    println!("Chats:           {}", len_of(&status, "chats"));
    if js_truthy(&status["sharedWithNotifications"]) {
        println!(
            "{C_YELLOW}Notifications use this same bot, so their alerts land in these chats.{C_RESET}"
        );
    }
}

fn yes_no(v: &Value) -> &'static str {
    if js_truthy(v) {
        "yes"
    } else {
        "no"
    }
}

/// What `SETTINGS[setting]` finds: the three settings, or (for a name every JS object inherits)
/// the `TypeError` Bun raises when `spec.parse` is then called on it.
enum Spec {
    Enabled,
    ShowToolCalls,
    Debounce,
    Inherited,
}

/// The property names an empty JS object answers (`Object.prototype`), whose lookup is truthy.
const OBJECT_PROTOTYPE: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

fn spec_for(setting: &str) -> Option<Spec> {
    match setting {
        "enabled" => Some(Spec::Enabled),
        "show-tool-calls" => Some(Spec::ShowToolCalls),
        "debounce" => Some(Spec::Debounce),
        s if OBJECT_PROTOTYPE.contains(&s) => Some(Spec::Inherited),
        _ => None,
    }
}

async fn ppmbot_set(client: &mut CliClient, m: &Matches) {
    let (setting, value) = (arg(m, 0), arg(m, 1));
    let Some(spec) = spec_for(setting) else {
        fail(&format!(
            "\"{setting}\" is not a setting: enabled, show-tool-calls, debounce"
        ));
    };
    let (key, parsed): (&str, Option<Value>) = match spec {
        Spec::Enabled => ("enabled", parse_bool(value)),
        Spec::ShowToolCalls => ("show_tool_calls", parse_bool(value)),
        Spec::Debounce => (
            "debounce_ms",
            whole_seconds(value).filter(|n| *n <= 30_000.0).map(|n| json!(n as u32)),
        ),
        Spec::Inherited => fail("spec.parse is not a function. (In 'spec.parse(value)', 'spec.parse' is undefined)"),
    };
    let Some(parsed) = parsed else {
        fail(&if key == "debounce_ms" {
            "debounce takes a whole number of ms from 0 to 30000".to_owned()
        } else {
            format!("{setting} takes true or false")
        });
    };
    if key == "enabled" && parsed == Value::Bool(true) {
        refuse_in_ai_chat("Switching on the Assistant's Telegram bridge", PPMBOT_WHERE);
    }
    let saved = clawbot_write(client, "PUT", "", Some(json!({ key: parsed }))).await;
    println!("{C_GREEN}PPMBot:{C_RESET} {setting} {}", js_field(&saved, key));
}

fn parse_bool(v: &str) -> Option<Value> {
    match v {
        "true" => Some(Value::Bool(true)),
        "false" => Some(Value::Bool(false)),
        _ => None,
    }
}

async fn ppmbot_token(client: &mut CliClient, m: &Matches) {
    let prompt = m.flag("--token-prompt");
    let remove = m.flag("--remove");
    if prompt == remove {
        fail("Give --token-prompt or --remove");
    }
    let token = if remove {
        String::new()
    } else {
        prompt_secret(
            "Bot token from @BotFather: ",
            "The Assistant's bot token",
            PPMBOT_WHERE,
        )
    };
    if !remove && token.is_empty() {
        fail("No token typed; nothing was changed.");
    }
    let saved = clawbot_write(client, "PUT", "/telegram", Some(json!({ "bot_token": token }))).await;
    if remove {
        println!("{C_GREEN}Assistant bot removed.{C_RESET}");
    } else {
        let who = if js_truthy(&saved["bot_username"]) {
            format!("@{}", js_field(&saved, "bot_username"))
        } else {
            "bot".into()
        };
        println!("{C_GREEN}Saved:{C_RESET} {who}");
    }
}

async fn ppmbot_chats(client: &mut CliClient, m: &Matches) {
    let status = settings(client, "GET", "/clawbot/telegram", None, None).await;
    if m.flag("--json") {
        return print_json_field(&status, "chats");
    }
    if len_of(&status, "chats") == 0 {
        println!("{C_DIM}No chat is connected.{C_RESET}");
    }
    print_chats(&status);
}

/// `/^-?\d{1,20}$/`
fn is_chat_id(raw: &str) -> bool {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    (1..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

async fn ppmbot_revoke(client: &mut CliClient, m: &Matches) {
    let chat_id = arg(m, 0);
    if !is_chat_id(chat_id) {
        fail("Give a Telegram chat id, as `ppm ppmbot chats` lists it");
    }
    clawbot_write(
        client,
        "DELETE",
        &format!("/paired/{}", encode_uri_component(chat_id)),
        None,
    )
    .await;
    println!("{C_GREEN}Revoked:{C_RESET} {chat_id}");
}

async fn ppmbot_connect(client: &mut CliClient, m: &Matches) {
    if m.flag("--cancel") {
        clawbot_write(client, "DELETE", "/telegram/connect", None).await;
        return println!("{C_GREEN}Link withdrawn.{C_RESET}");
    }
    refuse_in_ai_chat("A link that hands the Assistant to a Telegram chat", PPMBOT_WHERE);
    let link = clawbot_write(client, "POST", "/telegram/connect", Some(json!({}))).await;
    print_connect_link(&link);
}

// ---- feed (ppm-rs's own, docs/deviations.md)

const FEED_MAX: i64 = 200;

/// `ppm notify feed`: the notification feed (`notification_feed`, the list the bell shows), read from the database
/// read-only, so it works with or without a running PPM and an AI chat may run it.
fn notify_feed(client: &mut CliClient, m: &Matches) {
    let raw = m.value("--limit").unwrap_or("20");
    let n = crate::cli::slice_c::schedule::js_num(raw);
    if !(n.fract() == 0.0 && (1.0..=FEED_MAX as f64).contains(&n)) {
        fail(&format!("--limit takes a whole number from 1 to {FEED_MAX} (got \"{raw}\")"));
    }
    // An AI chat sees only the notifications of the project it runs in (its folder, or `-p`): another project's titles
    // and bodies are another project's chats. Advisory, like every AI-chat refusal in the CLI.
    let project = if crate::cli::client::in_ai_chat() || m.value("--project").is_some() {
        let name = crate::cli::slice_c::project_ctx::current_project_name(client.context(), m.value("--project"))
            .unwrap_or_else(|e| fail(&format!("{e}. From an AI chat, `ppm notify feed` shows only the notifications of the project it runs in.")));
        Some(name)
    } else {
        None
    };
    let db = crate::cli::slice_c::project_ctx::open_db_readonly_if_present(client.context()).unwrap_or_else(|e| fail(&e));
    let rows = match db {
        Some(db) => read_feed(&db, n as i64, m.flag("--unread"), project.as_deref()).unwrap_or_else(|e| fail(&e)),
        None => Vec::new(),
    };
    if m.flag("--json") {
        println!("{}", pretty_json(&Value::Array(rows)));
    } else {
        print!("{}", feed_text(&rows));
    }
}

/// The newest `limit` rows, title and body with their secrets masked; none when the table was never made.
pub(super) fn read_feed(db: &rusqlite::Connection, limit: i64, unread_only: bool, project: Option<&str>) -> Result<Vec<Value>, String> {
    if !crate::cli::slice_c::project_ctx::table_exists(db, "notification_feed")? {
        return Ok(Vec::new());
    }
    let unread = if unread_only { " AND read_at IS NULL" } else { "" };
    let mut st = db
        .prepare(&format!(
            "SELECT id, kind, project, session_id, schedule_id, title, body, created_at, read_at FROM notification_feed WHERE (?2 IS NULL OR project = ?2){unread} ORDER BY created_at DESC, id DESC LIMIT ?1"
        ))
        .map_err(|e| e.to_string())?;
    let redact = crate::logs::redact::redact_secrets_only;
    let rows = st
        .query_map(rusqlite::params![limit, project], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "kind": r.get::<_, String>(1)?,
                "project": r.get::<_, String>(2)?,
                "sessionId": r.get::<_, Option<String>>(3)?,
                "scheduleId": r.get::<_, Option<String>>(4)?,
                "title": redact(&r.get::<_, String>(5)?),
                "body": redact(&r.get::<_, String>(6)?),
                "createdAt": chrono::Utc.timestamp_millis_opt(r.get::<_, i64>(7)?).single().map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
                "read": r.get::<_, Option<i64>>(8)?.is_some(),
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

pub(super) fn feed_text(rows: &[Value]) -> String {
    use std::fmt::Write as _;
    if rows.is_empty() {
        return format!("{C_DIM}No notifications.{C_RESET}\n");
    }
    let mut out = String::new();
    for r in rows {
        let unread = if r["read"] == true { " " } else { "•" };
        let body: String = js_field(r, "body").split_whitespace().collect::<Vec<_>>().join(" ");
        let body = if body.chars().count() > 120 { format!("{}…", body.chars().take(120).collect::<String>()) } else { body };
        let project = js_field(r, "project");
        let project = if project.is_empty() { String::new() } else { format!(" [{project}]") };
        let sep = if body.is_empty() { "" } else { " — " };
        let _ = writeln!(out, "{unread} {C_DIM}{}{C_RESET} {:<8}{project} {}{sep}{body}", js_field(r, "createdAt"), js_field(r, "kind"), js_field(r, "title"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feed_reads_the_newest_rows_with_their_secrets_masked() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        assert!(read_feed(&db, 20, false, None).unwrap().is_empty(), "no table yet: nothing, and nothing created");
        crate::notifications::feed::ensure(&db).unwrap();
        for (kind, title, body, at, read) in [
            ("done", "Chat finished", "deploy ok", 1_765_252_800_000_i64, Some(1)),
            ("approval", "Needs approval", "Run: curl -H 'Authorization: Bearer abc.def' https://x", 1_765_252_860_000, None),
            ("schedule", "Nightly", "token=s3cr3tvalue9 rotated", 1_765_252_920_000, None),
        ] {
            db.execute(
                "INSERT INTO notification_feed(kind, project, title, body, created_at, read_at) VALUES(?1, 'ppm', ?2, ?3, ?4, ?5)",
                rusqlite::params![kind, title, body, at, read],
            )
            .unwrap();
        }
        let rows = read_feed(&db, 2, false, None).unwrap();
        assert_eq!(rows.iter().map(|r| r["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["schedule", "approval"]);
        assert_eq!(rows[0]["createdAt"], "2025-12-09T04:02:00Z");
        let text = feed_text(&read_feed(&db, 20, false, None).unwrap());
        assert!(!text.contains("abc.def") && !text.contains("s3cr3tvalue9"), "{text}");
        assert!(text.contains("• \x1b[2m2025-12-09T04:01:00Z\x1b[0m approval [ppm] Needs approval — Run: curl"), "{text}");
        assert!(text.ends_with("  \x1b[2m2025-12-09T04:00:00Z\x1b[0m done     [ppm] Chat finished — deploy ok\n"), "{text}");
        assert_eq!(read_feed(&db, 20, true, None).unwrap().len(), 2, "--unread leaves out the read one");
        db.execute("INSERT INTO notification_feed(kind, project, title, body, created_at) VALUES('done', 'other', 'Theirs', '', 1765252980000)", []).unwrap();
        assert_eq!(read_feed(&db, 20, false, None).unwrap().len(), 4);
        assert_eq!(read_feed(&db, 20, false, Some("ppm")).unwrap().len(), 3, "one project's rows only");
        assert_eq!(read_feed(&db, 20, true, Some("other")).unwrap().iter().map(|r| r["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Theirs"]);
        assert_eq!(feed_text(&[]), "\x1b[2mNo notifications.\x1b[0m\n");
    }

    #[test]
    fn delay_is_a_whole_number_of_ascii_digits() {
        assert_eq!(whole_seconds("0"), Some(0.0));
        assert_eq!(whole_seconds("0042"), Some(42.0));
        assert_eq!(whole_seconds(""), None);
        assert_eq!(whole_seconds("-1"), None);
        assert_eq!(whole_seconds("1.5"), None);
        assert_eq!(whole_seconds("١٢"), None); // Arabic-Indic digits: JS \d is ASCII only
        assert_eq!(whole_seconds("1e3"), None);
        assert!(whole_seconds(&"9".repeat(400)).is_some_and(f64::is_infinite));
    }

    #[test]
    fn chat_ids_are_signed_digits_up_to_twenty() {
        assert!(is_chat_id("123"));
        assert!(is_chat_id("-100123"));
        assert!(is_chat_id(&"1".repeat(20)));
        assert!(!is_chat_id(&"1".repeat(21)));
        assert!(!is_chat_id(""));
        assert!(!is_chat_id("-"));
        assert!(!is_chat_id("--1"));
        assert!(!is_chat_id("12a"));
    }

    #[test]
    fn a_time_that_is_not_a_date_is_invalid_date() {
        assert_eq!(locale_time(&json!("x")), "Invalid Date");
        assert_eq!(locale_time(&json!(9e15)), "Invalid Date");
        assert_eq!(locale_time(&Value::Null), "Invalid Date");
        let t = locale_time(&json!(1_796_343_600_000_i64));
        assert!(t.ends_with(" AM") || t.ends_with(" PM"), "{t}");
        assert!(!t.starts_with('0'), "hours are not padded: {t}");
    }

    #[test]
    fn the_inherited_names_of_an_object_are_settings_that_throw() {
        assert!(matches!(spec_for("constructor"), Some(Spec::Inherited)));
        assert!(matches!(spec_for("debounce"), Some(Spec::Debounce)));
        assert!(spec_for("nope").is_none());
    }
}
