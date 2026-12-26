//! The narrow token an AI chat's provider process carries in `PPM_CHAT_TOKEN`, so the `ppm` command its shell runs can
//! reach the few routes a chat still needs (`chat_cli_token_routes`) without ever holding the user's own token.
//!
//! A token names one chat session and the project it runs in. It lives in memory only (a restart revokes every token),
//! is looked up by its SHA-256, and exists only while a provider process carries it: the process's `ChatCliToken` holds
//! it, and when the last holder is dropped (the process ended) the token is revoked. While a process holds it the
//! session's token stays the same, so a kept CLI and the turn that reuses it present one token. Deleting the chat
//! revokes it at once, whoever still holds it. The server never accepts it on a socket.

use axum::http::{Extensions, HeaderMap};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

/// The variable a chat's provider process (and so every shell it starts) finds its token in.
pub(crate) const ENV: &str = "PPM_CHAT_TOKEN";
/// What marks a chat's shell: its token and the AI-chat flag. A process the server starts for the user (a terminal, a
/// Run, a schedule's script, an extension) drops both whatever the server inherited: a server started from a chat's
/// shell carries them, and a `ppm` that found them would speak with a chat's token (likely revoked) instead of the user's.
pub(crate) const SHELL_MARKS: [&str; 2] = [ENV, "PPM_AI_CHAT"];
/// Longer than any token minted here; a longer value is not looked up at all.
const MAX_TOKEN_CHARS: usize = 200;
/// The header the `ppm` CLI sends from a shell marked `PPM_AI_CHAT=1`. Still honoured, for a CLI older than the chat
/// token, but a shell can leave it out; the `Caller` extension it cannot.
pub(crate) const AI_CHAT_HEADER: &str = "x-ppm-ai-chat";

/// Who made a request that `api::protect` let through on a chat token, as a request extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    Chat { session: String, project: String },
}

/// Whether a request comes from an AI chat: it came in on a chat token (`Caller::Chat`), or it carries the
/// `x-ppm-ai-chat: 1` header the CLI adds in a chat's shell. Either one is enough; checks that refuse a chat use this
/// rather than reading the header alone.
pub(crate) fn from_ai_chat(headers: &HeaderMap, extensions: &Extensions) -> bool {
    extensions.get::<Caller>().is_some() || headers.get(AI_CHAT_HEADER).and_then(|v| v.to_str().ok()) == Some("1")
}

/// The name a chat's CLI gives its token when it asks `/api/cli/hello` to prove the server holds it: a hash of the
/// token under its own label, so what travels is neither the token nor the digest the store looks tokens up by.
pub(crate) fn hello_id(token: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"ppm-chat-cli-hello\0");
    hash.update(token.as_bytes());
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

struct Entry {
    digest: [u8; 32],
    /// `hello_id` of the token, kept so the hello finds it without hashing every token per request.
    hello_id: String,
    token: String,
    session: String,
    project: String,
    /// Provider processes that carry the token now; at zero it is revoked.
    holds: usize,
}

/// Every live chat token of the server.
#[derive(Clone, Default)]
pub(crate) struct ChatCliTokens(Arc<Mutex<Vec<Entry>>>);

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn fresh_token() -> String {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

impl ChatCliTokens {
    /// The token a provider process of `session` (in `project`) carries, held until the returned value is dropped.
    /// A session that already has a live token in the same project is given that one again.
    pub(crate) fn open(&self, session: &str, project: &str) -> ChatCliToken {
        let mut entries = self.lock();
        let token = if let Some(at) = entries.iter().position(|e| e.session == session && e.project == project) {
            entries[at].holds += 1;
            entries[at].token.clone()
        } else {
            let token = fresh_token();
            entries.push(Entry {
                digest: digest(&token),
                hello_id: hello_id(&token),
                token: token.clone(),
                session: session.to_owned(),
                project: project.to_owned(),
                holds: 1,
            });
            token
        };
        drop(entries);
        ChatCliToken { tokens: self.clone(), token }
    }

    /// The chat a presented token belongs to, or `None`.
    pub(crate) fn resolve(&self, token: &str) -> Option<Caller> {
        if token.is_empty() || token.encode_utf16().count() > MAX_TOKEN_CHARS {
            return None;
        }
        let wanted = digest(token);
        self.lock()
            .iter()
            .find(|e| e.digest == wanted)
            .map(|e| Caller::Chat { session: e.session.clone(), project: e.project.clone() })
    }

    /// The live token a chat's CLI names by `hello_id`, which `/api/cli/hello` signs its proof with; `None` once the
    /// chat is deleted, its process ended, or the server restarted.
    pub(crate) fn hello_key(&self, id: &str) -> Option<String> {
        if id.len() != 64 {
            return None;
        }
        self.lock().iter().find(|e| e.hello_id == id).map(|e| e.token.clone())
    }

    /// The chat was deleted: its tokens stop working now, even in a process still running.
    pub(crate) fn revoke(&self, session: &str) {
        self.lock().retain(|e| e.session != session);
    }

    /// The provider renamed the session (an Antigravity ACP id): its token follows, so a call after the rename names
    /// the chat by its new id.
    pub(crate) fn rekey(&self, old: &str, new: &str) {
        if old == new {
            return;
        }
        for entry in self.lock().iter_mut().filter(|e| e.session == old) {
            entry.session = new.to_owned();
        }
    }

    fn release(&self, token: &str) {
        let mut entries = self.lock();
        if let Some(at) = entries.iter().position(|e| e.token == token) {
            entries[at].holds = entries[at].holds.saturating_sub(1);
            if entries[at].holds == 0 {
                entries.remove(at);
            }
        }
    }

    /// A poisoned lock still holds a consistent list (every change above is a single step), so it is used as it is.
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }
}

/// One provider process's hold on its chat token; dropping it (the process ended) gives the hold back.
pub(crate) struct ChatCliToken {
    tokens: ChatCliTokens,
    token: String,
}

impl ChatCliToken {
    /// The environment entry the provider process is started with.
    pub(crate) fn env(&self) -> (&'static str, String) {
        (ENV, self.token.clone())
    }

    /// The chat was renamed by its provider; `old` is the id the token was opened for.
    pub(crate) fn rekey_session(&self, new: &str, old: &str) {
        self.tokens.rekey(old, new);
    }

    #[cfg(test)]
    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for ChatCliToken {
    fn drop(&mut self) {
        self.tokens.release(&self.token);
    }
}

#[cfg(test)]
#[path = "chat_cli_token_tests.rs"]
mod tests;
