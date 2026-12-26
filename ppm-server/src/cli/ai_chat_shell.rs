//! What the `ppm` CLI does differently when it runs in an AI chat's shell.
//!
//! A chat's provider process carries the chat's own narrow token in `PPM_CHAT_TOKEN` (`chat_cli_token`). With it the
//! CLI presents that token and never opens the database to read the user's token: a refusal from the server is the
//! answer, with no second try on the user's token. A shell marked `PPM_AI_CHAT=1` without a token gets no credential at
//! all. Without either mark (the user's own terminal) nothing changes.
//!
//! The refusals here (`ppm token`, `ppm init`, the chat socket commands) are advisory: they key on `PPM_AI_CHAT` and
//! `PPM_CHAT_TOKEN`, which a shell can drop, and the database file stays readable by the same OS user. What holds
//! regardless is server-side: the chat token reaches only its few routes (`chat_cli_token_routes`) and never a socket.

use super::client::CliContext;
use crate::chat_cli_token;

/// Why `ppm token` and `ppm init` refuse in an AI chat.
pub(crate) const ACCESS_TOKEN_REFUSAL: &str =
    "This changes or shows PPM's access token, which only the user may do from their own terminal.";

/// Why the commands that talk to a running chat through its socket (`ppm chat send`, `resume`, `stop`) refuse in a chat.
pub(crate) const SOCKET_REFUSAL: &str = "An AI chat's PPM token opens no chat socket, so `ppm chat send`, `resume` and \
     `stop` do not work from a chat. Use the PPM tools instead: send_to_session, create_session, session_status, session_stop.";

/// The AI-chat marks a shell's environment carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AiShellMarks {
    /// `PPM_AI_CHAT=1`.
    pub ai_chat: bool,
    /// A non-empty `PPM_CHAT_TOKEN`.
    pub chat_token: bool,
}

impl AiShellMarks {
    /// The marks as `get` (an environment lookup) reports them.
    pub(crate) fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self { ai_chat: get("PPM_AI_CHAT").as_deref() == Some("1"), chat_token: chat_token_in(&get).is_some() }
    }

    /// The marks of this process's environment.
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Either mark: the shell belongs to an AI chat.
    pub(crate) fn in_ai_chat(self) -> bool {
        self.ai_chat || self.chat_token
    }
}

/// The chat token `get` (an environment lookup) holds, trimmed; `None` when unset or blank.
pub(crate) fn chat_token_in(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    get(chat_cli_token::ENV).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

/// The chat token the CLI presents, from this process's environment. A test build never reads it: the suite itself runs
/// in AI chats' shells, which carry a token, and every client test would then speak as that chat. Tests hand a token
/// over explicitly (`CliClient::with_chat_token`).
pub(crate) fn chat_token_from_env() -> Option<String> {
    if cfg!(test) {
        return None;
    }
    chat_token_in(|k| std::env::var(k).ok())
}

/// `ppm token` (the developer door that prints the token) refuses in an AI chat.
pub(crate) fn dev_door_refusal(door: &str, marks: AiShellMarks) -> Option<&'static str> {
    (door == "token" && marks.in_ai_chat()).then_some(ACCESS_TOKEN_REFUSAL)
}

/// Why a shell marked as an AI chat's (`PPM_AI_CHAT=1`) but holding no chat token gets no credential at all.
pub(crate) const NO_CHAT_TOKEN_REFUSAL: &str = "This chat has no PPM chat token, so the `ppm` CLI does not work from it \
     (it never falls back to the user's token). Use the PPM tools, or ask the user.";

/// Whether this process's environment marks it as an AI chat's shell (`PPM_AI_CHAT=1`). A test build never reads it,
/// for the same reason as `chat_token_from_env`: the suite runs in AI chats' shells, and every client test would then
/// be refused. Tests mark a client explicitly (`CliClient::with_marks`).
pub(crate) fn ai_chat_mark_from_env() -> bool {
    if cfg!(test) {
        return false;
    }
    AiShellMarks::from_env().ai_chat
}

/// The credential the CLI sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CliBearer {
    /// The user's token, read from the database, sent only while sign-in is on.
    User { token: String, auth_enabled: bool },
    /// An AI chat's own token, always sent: the server limits it to the chat's routes whether or not sign-in is on.
    Chat(String),
}

impl CliBearer {
    /// What goes in `Authorization: Bearer`, if anything.
    pub(crate) fn header_token(&self) -> Option<&str> {
        match self {
            Self::User { token, auth_enabled } => auth_enabled.then_some(token.as_str()),
            Self::Chat(token) => Some(token.as_str()),
        }
    }

    /// The key the server's hello proof is checked with.
    pub(crate) fn hello_token(&self) -> &str {
        match self {
            Self::User { token, .. } | Self::Chat(token) => token.as_str(),
        }
    }

    pub(crate) fn is_chat(&self) -> bool {
        matches!(self, Self::Chat(_))
    }
}

/// The credential to send and the database's configured port. With a chat token the database is not opened at all, so
/// the user's token is never read; the port is then unknown (0) and discovery relies on the endpoint files alone.
///
/// A shell still marked `PPM_AI_CHAT=1` but without a chat token (the token dropped with `env -u`, or a provider that
/// was never given one) is refused rather than handed the user's token: otherwise dropping one variable would undo the
/// whole narrowing. Like everything in this module this is advisory (a shell can drop both marks, and the machine
/// guard only watches the command text); the server's limits on the chat token are what holds.
pub(crate) fn credential_for(
    ctx: &CliContext,
    chat_token: Option<&str>,
    ai_chat: bool,
) -> Result<(CliBearer, u16), String> {
    if let Some(token) = chat_token {
        return Ok((CliBearer::Chat(token.to_owned()), 0));
    }
    if ai_chat {
        return Err(NO_CHAT_TOKEN_REFUSAL.to_owned());
    }
    let (token, auth_enabled, port) = ctx.read_db_auth_and_port()?;
    Ok((CliBearer::User { token, auth_enabled }, port))
}

/// What a chat's CLI says when no PPM answers for its database: it never falls back to running the request itself
/// against the database, which would bypass the server's limits on the chat token.
pub(crate) fn no_server_for_chat(db_file: &str) -> String {
    format!(
        "No PPM answers for {db_file}, and an AI chat's PPM token works only through the PPM that started the chat; \
         nothing was written directly. Ask the user."
    )
}

#[cfg(test)]
#[path = "ai_chat_shell_tests.rs"]
mod tests;
