//! The bot's commands: `/start`, `/new [claude|codex]`, `/sessions`, `/status`, `/tasks`, `/cards`, `/team` (only
//! while the agent org chart is on), `/stop`, `/quiet [on|off]`, `/help` (`assistant-telegram-commands.ts`).
//! There is no `/restart`: restarting PPM is a change, and a change goes through an approval card.
//! Commands only reach here from a chat that passed the access checks.
use super::{
    approval_cards::Relayed,
    backend::Backend,
    ports,
    redact::redact_for_telegram,
};
use crate::notifications::escape_html;
use serde_json::{json, Value};

pub const BOT_COMMANDS: [(&str, &str); 9] = [
    ("reports", "Unread reports with OK (read) buttons (optionally: a project)"),
    ("new", "Start a new conversation (optionally: claude or codex)"),
    ("sessions", "Switch to another conversation"),
    ("status", "Which chats need you today"),
    ("tasks", "What to do first, across projects (optionally: a project)"),
    ("cards", "The list of cards waiting for you, at the bottom"),
    ("stop", "Stop the answer in progress"),
    ("quiet", "Silence the phone while you are at PPM (on/off)"),
    ("help", "What this bot can do"),
];

/// The commands Telegram's menu lists now: `/team` joins them once the agent org chart is on.
pub fn bot_commands(org_on: bool) -> Vec<(&'static str, &'static str)> {
    let mut all = BOT_COMMANDS.to_vec();
    if org_on {
        let at = all.iter().position(|(c, _)| *c == "cards").unwrap() + 1;
        all.insert(at, ("team", "Your agents and what each is doing"));
    }
    all
}

const SESSIONS_SHOWN: usize = 8;

#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub name: String,
    pub args: String,
}

/// `/name@bot args` → name and args; None for anything that is not a command.
pub fn parse_command(text: Option<&str>) -> Option<Parsed> {
    let text = text?.trim();
    let rest = text.strip_prefix('/')?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() || name.len() > 32 || !name.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let mut tail = &rest[end..];
    if let Some(at) = tail.strip_prefix('@') {
        let n = at.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(at.len());
        if n == 0 {
            return None;
        }
        tail = &at[n..];
    }
    if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
        return None;
    }
    Some(Parsed { name: name.to_ascii_lowercase(), args: tail.trim().to_owned() })
}

pub fn help_text(name: &str, org_on: bool) -> String {
    let head = if name == "PPM Assistant" {
        "<b>PPM Assistant</b> — the AI that works on your PPM.".to_owned()
    } else {
        format!("<b>{}</b> — PPM Assistant, the AI that works on your PPM.", escape_html(name))
    };
    let mut lines = vec![
        "/reports — unread reports by project, with OK (read) and Open in PPM".into(),
        "".to_owned(),
        "Just write a message: it answers here and in PPM's Assistant window, which share one conversation.".into(),
        "Anything that changes something (sending a message into a chat, running a command…) shows a card first; answer it here or in PPM.".into(),
        "".into(),
        "/new — start a new conversation (<code>/new claude</code> or <code>/new codex</code>)".into(),
        "/sessions — switch to another conversation".into(),
        "/status — which chats need you today, with the cards they wait on".into(),
        "/tasks — what to do first across your projects, one task at a time, with buttons to change its status (<code>/tasks &lt;project&gt;</code> for one project)".into(),
        "/cards — every card still waiting for you in one pinned list, sent again at the bottom of the chat".into(),
    ];
    if org_on {
        lines.push("/team — your agents by project and what each is doing now, one message you can page through (<code>/team &lt;project&gt;</code> for one project)".into());
    }
    lines.extend([
        "/stop — stop the answer in progress".to_owned(),
        "/quiet — while you are at PPM, messages here arrive without a sound (<code>/quiet on</code>, <code>/quiet off</code>)".into(),
        "/help — this message".into(),
    ]);
    std::iter::once(head).chain(lines).collect::<Vec<_>>().join("\n")
}

/// What the command may do in the chat it came from.
pub struct Ctx<'a> {
    pub chat_id: &'a str,
    pub reply: &'a (dyn Fn(String, Option<Value>) + Sync),
    /// A button code that switches the chat to a session when pressed.
    pub switch_code: &'a (dyn Fn(&str) -> String + Sync),
    /// A button code that turns "quiet while at PPM" on or off when pressed.
    pub quiet_code: &'a (dyn Fn(bool) -> String + Sync),
    /// Shows a waiting chat's approval or question card right after `/status`.
    pub relay_card: &'a (dyn Fn(Relayed) + Sync),
    /// Sends the pinned card desk again at the bottom of the chat; returns a note if it is off.
    pub cards: Option<&'a (dyn Fn() -> Option<String> + Sync)>,
    /// Shows `/tasks` (the task deck) in this chat when available.
    pub tasks: Option<&'a (dyn Fn(&str) + Sync)>,
    /// Shows `/team` (the agent org chart deck) in this chat when available.
    pub team: Option<&'a (dyn Fn(&str) + Sync)>,
}

/// What "quiet while at PPM" is, said the same way by `/quiet` and its button.
pub fn quiet_status_html(on: bool, reminder: &str) -> String {
    if on {
        format!("🔕 <b>Quiet while you are at PPM: on.</b>\nWhile you are using PPM (or typed there in the last 5 minutes), messages here arrive without a sound. {reminder} Send /quiet off to turn it off.")
    } else {
        "🔔 <b>Quiet while you are at PPM: off.</b>\nEvery message here arrives with a sound, as before. Send /quiet on to turn it on.".into()
    }
}

pub async fn run_command(cmd: &Parsed, ctx: &Ctx<'_>, backend: &dyn Backend) {
    log_info!("telegram", "/{} from Telegram chat {}", cmd.name, ctx.chat_id);
    let reply = |html: String| (ctx.reply)(html, None);
    match cmd.name.as_str() {
        "start" | "help" => reply(help_text(&backend.assistant_name(), backend.org_enabled())),
        "new" => new_session(&cmd.args, ctx, backend).await,
        "sessions" => list_sessions(ctx, backend),
        "status" => {
            let status = backend.status_reply().await;
            reply(status.html);
            for mut card in status.cards {
                card.asked_on_phone = true;
                (ctx.relay_card)(card);
            }
        }
        "tasks" => match ctx.tasks {
            Some(show) => show(&cmd.args),
            None => reply("Tasks are not available here.".into()),
        },
        "team" => match ctx.team {
            Some(show) => show(&cmd.args),
            None => reply("The team view is not available here.".into()),
        },
        "cards" => match ctx.cards {
            Some(cards) => {
                if let Some(said) = cards() {
                    reply(said);
                }
            }
            None => reply("The card list is not available here.".into()),
        },
        "stop" => stop_turn(ctx, backend),
        "quiet" => quiet(&cmd.args, ctx, backend),
        other => reply(format!("Unknown command /{}. Send /help for the list.", escape_html(other))),
    }
}

async fn new_session(args: &str, ctx: &Ctx<'_>, backend: &dyn Backend) {
    let asked = args.split_whitespace().next().map(str::to_ascii_lowercase);
    let known = backend.provider_ids();
    if let Some(a) = &asked {
        if !known.contains(a) {
            let list = known.iter().map(|id| format!("<code>{}</code>", escape_html(id))).collect::<Vec<_>>().join(", ");
            let list = if list.is_empty() { "none available".to_owned() } else { list };
            return (ctx.reply)(format!("PPM Assistant cannot run on \"{}\". Try: {list}.", escape_html(a)), None);
        }
    }
    match backend.new_session(ctx.chat_id, asked.as_deref()).await {
        Ok(b) => (ctx.reply)(format!("🆕 New conversation on <b>{}</b>. Send a message to begin.", escape_html(&backend.provider_name(&b.provider_id))), None),
        Err(e) => (ctx.reply)(format!("⚠️ {}", escape_html(&e)), None),
    }
}

fn truncate(text: &str, max: usize) -> String {
    let clean = text.trim();
    if clean.chars().count() <= max {
        clean.to_owned()
    } else {
        format!("{}…", clean.chars().take(max - 1).collect::<String>().trim_end())
    }
}

fn list_sessions(ctx: &Ctx<'_>, backend: &dyn Backend) {
    let sessions = backend.recent_sessions(SESSIONS_SHOWN);
    if sessions.is_empty() {
        return (ctx.reply)("No conversations yet. Send a message to start one.".into(), None);
    }
    let current = backend.bound(ctx.chat_id).map(|b| b.session_id);
    let rows: Vec<Value> = sessions
        .iter()
        .map(|s| {
            let title = truncate(&redact_for_telegram(if s.title.is_empty() { "Untitled" } else { &s.title }), 40);
            let mark = if current.as_deref() == Some(&s.id) { "● " } else { "" };
            json!([{"text":format!("{mark}{title} · {}", backend.provider_name(&s.provider_id)),"callback_data":(ctx.switch_code)(&s.id)}])
        })
        .collect();
    (ctx.reply)("Pick the conversation to continue here (● is the current one):".into(), Some(json!({"inline_keyboard":rows})));
}

fn quiet(args: &str, ctx: &Ctx<'_>, backend: &dyn Backend) {
    let asked = args.to_ascii_lowercase();
    let say = |html: String, markup| (ctx.reply)(html, markup);
    if asked == "on" || asked == "off" {
        return match backend.set_quiet(asked == "on") {
            Ok(on) => say(quiet_status_html(on, &backend.reminder_sentence()), None),
            Err(_) => say("⚠️ Something went wrong; see PPM's log.".into(), None),
        };
    }
    if !asked.is_empty() {
        return say("Send <code>/quiet</code>, <code>/quiet on</code> or <code>/quiet off</code>.".into(), None);
    }
    let on = backend.quiet();
    let markup = json!({"inline_keyboard":[[{"text":if on {"Turn off"} else {"Turn on"},"callback_data":(ctx.quiet_code)(!on)}]]});
    say(quiet_status_html(on, &backend.reminder_sentence()), Some(markup));
}

fn stop_turn(ctx: &Ctx<'_>, backend: &dyn Backend) {
    let bound = backend.bound(ctx.chat_id);
    let control = ports::get().map(|p| p.control);
    match (bound, control) {
        (Some(b), Some(c)) if c.is_running(&b.session_id) => {
            let session = b.session_id;
            tokio::spawn(async move {
                c.cancel_turn(&session, "telegram").await;
            });
            (ctx.reply)("⏹ Stopping…".into(), None)
        }
        _ => (ctx.reply)("Nothing is running.".into(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_parsed_with_its_bot_name_and_arguments() {
        let p = |t| parse_command(Some(t));
        assert_eq!(p("/new codex"), Some(Parsed { name: "new".into(), args: "codex".into() }));
        assert_eq!(p("/Help@my_bot"), Some(Parsed { name: "help".into(), args: "".into() }));
        assert_eq!(p("  /quiet   on  "), Some(Parsed { name: "quiet".into(), args: "on".into() }));
        assert_eq!(p("/tasks a b\nc"), Some(Parsed { name: "tasks".into(), args: "a b\nc".into() }));
        assert_eq!(p("hello /new"), None);
        assert_eq!(p("/1abc"), None);
        assert_eq!(p("/new!"), None);
        assert_eq!(parse_command(None), None);
    }
    #[test]
    fn the_menu_gains_team_after_cards_only_while_the_org_chart_is_on() {
        let names = |on| bot_commands(on).into_iter().map(|(c, _)| c).collect::<Vec<_>>();
        assert!(!names(false).contains(&"team"));
        let on = names(true);
        assert_eq!(on[on.iter().position(|c| *c == "cards").unwrap() + 1], "team");
        assert!(help_text("PPM Assistant", true).contains("/team"));
        assert!(!help_text("PPM Assistant", false).contains("/team"));
        assert!(help_text("Mi <3", false).starts_with("<b>Mi &lt;3</b> — PPM Assistant,"));
    }
}
