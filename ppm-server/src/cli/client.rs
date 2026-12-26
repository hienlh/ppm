//! Authenticated loopback HTTP client for the `ppm` CLI
//! (`b22b8718:src/cli/utils/ppm-server-client.ts`).
//!
//! Resolves the target server via [`super::discovery::discover_server`] once, prints the stderr
//! target line, sends the Bearer token only after the HMAC hello proof succeeds, and refuses
//! cross-DB writes from AI chats (`PPM_ASSISTANT_DB`). In an AI chat's shell the token is the
//! chat's own (`PPM_CHAT_TOKEN`, `ai_chat_shell`) and the user's is never read.

use super::{
    ai_chat_shell::{self, CliBearer},
    discovery::{discover_server, Discovery, DiscoveryInput},
    http_loopback::{self, parse_loopback_url, LoopbackError, LoopbackTarget},
    profile_argv::INSTANCE_ENV,
};
use crate::{
    ops::{
        endpoint_file::{db_basename, ServerEndpoint},
        upgrade::VERSION,
    },
    storage,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Debug)]
pub enum ClientError {
    ServerDown(String),
    ServerRefused(String),
    ServerTimeout(String),
    ServerHttp(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ServerDown(m)
            | Self::ServerRefused(m)
            | Self::ServerTimeout(m)
            | Self::ServerHttp(m) => f.write_str(m),
        }
    }
}

/// What an error answer carried besides its message (`ServerHttpError.status` / `.code`), for the
/// callers that act on it (`ppm ext run`'s exit codes). Plain `request_raw` drops it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpErrorDetail {
    pub status: u16,
    /// The route's own `code` field, when it sent a string.
    pub code: Option<String>,
}

pub fn in_ai_chat() -> bool {
    env::var("PPM_AI_CHAT").ok().as_deref() == Some("1")
}

fn normalize_db_path(p: &Path) -> String {
    let abs = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = abs.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

/// Advisory refusal when an AI chat attempts to write a different PPM database than its own
/// (`aiChatWriteRefusal`).
pub fn ai_chat_write_refusal(db_path: &Path) -> Option<String> {
    if !in_ai_chat() {
        return None;
    }
    let expected = env::var("PPM_ASSISTANT_DB").ok().filter(|s| !s.is_empty())?;
    ai_chat_write_refusal_with(db_path, Path::new(&expected), true)
}

pub(crate) fn ai_chat_write_refusal_with(
    db_path: &Path,
    expected_db: &Path,
    ai_chat: bool,
) -> Option<String> {
    if !ai_chat {
        return None;
    }
    if normalize_db_path(db_path) == normalize_db_path(expected_db) {
        return None;
    }
    let exp_name = db_basename(&expected_db.to_string_lossy()).to_owned();
    let cur_name = db_basename(&db_path.to_string_lossy()).to_owned();
    Some(format!(
        "This chat belongs to the PPM on {exp_name}; this command would change {cur_name}. Run it from that PPM, or give the user the command."
    ))
}

/// Prints the direct-write notice to stderr after verifying AI-chat DB scoping (`noteDirectWrite`).
pub fn note_direct_write(db_path: &Path) -> Result<(), ClientError> {
    if let Some(why) = ai_chat_write_refusal(db_path) {
        return Err(ClientError::ServerRefused(why));
    }
    let raw = db_path.to_string_lossy();
    let name = db_basename(&raw);
    eprintln!("→ No PPM is running on {name}; written directly");
    Ok(())
}

/// Whether the supervisor is waiting on data too old to take over (`supervisor::too_old` writes `state: "waiting"`).
fn waits_on_old_data(home: &Path) -> bool {
    crate::supervisor::state::read_status(home)["state"].as_str() == Some("waiting")
}

pub struct CliContext {
    pub home: PathBuf,
    pub profile: Option<String>,
    pub db_file: String,
    pub db_path: PathBuf,
    pub strict_instance: Option<String>,
}

impl CliContext {
    /// The context of any command but `ppm start`. 0.27's data not yet moved stops it (ppm/262): a read-only command
    /// would answer from nothing, and only `ppm start` may import. Not while 0.27 still runs, so `ppm stop` and
    /// `ppm status` work then; a command that opens the database is refused by that open instead.
    pub fn from_profile(profile: Option<String>, strict_instance: Option<String>) -> Result<Self, String> {
        Self::build(profile, strict_instance, false, false)
    }

    /// `from_profile` for `status`, `stop`, `down`, `restart` and `logs`, which read status.json and the log rather
    /// than the database: data too old to take over is not an error for them, since the supervisor waits on it and
    /// they say so (`supervisor::too_old`). They still never import (ppm/262).
    pub fn for_lifecycle(profile: Option<String>, strict_instance: Option<String>) -> Result<Self, String> {
        Self::build(profile, strict_instance, false, true)
    }

    /// `ppm start`'s context: the one command that imports 0.27's data, before anything reads this version's
    /// database. Not while 0.27 still runs: the supervisor imports once its takeover has stopped it.
    pub fn from_profile_importing(profile: Option<String>, strict_instance: Option<String>) -> Result<Self, String> {
        Self::build(profile, strict_instance, true, true)
    }

    fn build(
        profile: Option<String>,
        strict_instance: Option<String>,
        may_import: bool,
        too_old_ok: bool,
    ) -> Result<Self, String> {
        let home = storage::data_home_path().map_err(|e| e.to_string())?;
        let db_file = storage::db_file_name(profile.as_deref()).map_err(|e| e.to_string())?;
        let db_path = home.join(&db_file);
        if storage::ts_adopt::ts_still_running(&home).is_none() {
            let done = if may_import {
                storage::ts_adopt::adopt_if_needed(&home, &db_file).map(|_| ())
            } else {
                storage::ts_adopt::refuse_unless_adopted(&home, &db_file)
            };
            match done {
                Ok(()) => {}
                // Data too old to take over (ppm/95): the supervisor waits on it (`supervisor::too_old`, `state:
                // "waiting"` in status.json), and `ppm status`, `start`, `stop`, `down` and `restart` read status.json and
                // say what to do. Every other command is refused, or it would answer from an empty database.
                Err(e) if too_old_ok && (e.downcast_ref::<storage::ts_adopt::TooOld>().is_some() || waits_on_old_data(&home)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(Self {
            home,
            profile,
            db_file,
            db_path,
            strict_instance,
        })
    }

    /// Reads auth token, auth.enabled, and configured port from SQLite strictly read-only without
    /// initializing or migrating the database. Real read/corruption/safety failures are propagated.
    pub(crate) fn read_db_auth_and_port(&self) -> Result<(String, bool, u16), String> {
        self.read_db_settings(true)
    }

    /// The configured port alone, read the same way, without touching the `auth` table or `settings('auth')`: for the
    /// commands that need nothing else (`ppm start`, `ppm open`), so they never read the token in an AI chat's shell.
    pub(crate) fn read_db_port(&self) -> Result<u16, String> {
        self.read_db_settings(false).map(|(_, _, port)| port)
    }

    /// `(token, auth.enabled, port)`; with `with_auth` false the first two are not read (empty and true).
    fn read_db_settings(&self, with_auth: bool) -> Result<(String, bool, u16), String> {
        match fs::symlink_metadata(&self.db_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok((String::new(), true, 8080));
            }
            Err(e) => {
                return Err(format!("Failed to inspect {}: {e}", self.db_path.display()));
            }
            Ok(_) => {}
        }
        let db = storage::open_db_file_readonly(&self.home, &self.db_file)
            .map_err(|e| format!("Failed to read {}: {e}", self.db_path.display()))?;
        let has_table = |name: &str| -> Result<bool, String> {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [name],
                |r| r.get::<_, bool>(0),
            )
            .map_err(|e| format!("Failed to read {}: {e}", self.db_path.display()))
        };

        let token: String = if with_auth && has_table("auth")? {
            #[cfg(test)]
            AUTH_TABLE_READS.with(|n| n.set(n.get() + 1));
            db.query_row("SELECT token FROM auth", [], |r| r.get(0))
                .optional()
                .map_err(|e| format!("Failed to read {}: {e}", self.db_path.display()))?
                .unwrap_or_default()
        } else {
            String::new()
        };

        let (auth_enabled, port) = if has_table("settings")? {
            let auth_enabled = if with_auth {
                db.query_row("SELECT value FROM settings WHERE key='auth'", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .map_err(|e| format!("Failed to read {}: {e}", self.db_path.display()))?
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| v["enabled"].as_bool())
                .unwrap_or(true)
            } else {
                true
            };
            let port = db
                .query_row("SELECT value FROM settings WHERE key='port'", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .map_err(|e| format!("Failed to read {}: {e}", self.db_path.display()))?
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| v.as_u64())
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p > 0)
                .unwrap_or(8080);
            (auth_enabled, port)
        } else {
            (true, 8080)
        };
        Ok((token, auth_enabled, port))
    }

    pub fn read_supervisor_status(&self) -> Option<Value> {
        let raw = fs::read_to_string(self.home.join("status.json")).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread read the user's token from an `auth` table: a chat's CLI must never.
    pub(crate) static AUTH_TABLE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct ResolvedTarget {
    discovery: Discovery,
    bearer: CliBearer,
}

/// The verified server a request goes to, with what to present.
struct Verified {
    ep: ServerEndpoint,
    lb: LoopbackTarget,
    /// The `Authorization: Bearer` token, if one is sent.
    bearer: Option<String>,
    /// The token is an AI chat's own.
    chat: bool,
}

/// See [`CliClient::socket_endpoint`].
pub struct SocketEndpoint {
    pub connect_host: String,
    pub url_host: String,
    pub port: u16,
    pub token: Option<String>,
}

pub struct CliClient {
    ctx: CliContext,
    resolved: Option<ResolvedTarget>,
    target_printed: AtomicBool,
    /// The AI chat's own token (`PPM_CHAT_TOKEN`): presented instead of the user's, which is then never read.
    chat_token: Option<String>,
    /// The shell carries the AI-chat mark: holding no chat token, it then gets no credential at all.
    ai_chat: bool,
}

impl CliClient {
    pub fn new(ctx: CliContext) -> Self {
        Self::with_marks(ctx, ai_chat_shell::chat_token_from_env(), ai_chat_shell::ai_chat_mark_from_env())
    }

    /// A client presenting `chat_token` when given one (an AI chat's shell), else the user's token from the database.
    #[cfg(test)]
    pub(crate) fn with_chat_token(ctx: CliContext, chat_token: Option<String>) -> Self {
        Self::with_marks(ctx, chat_token, false)
    }

    /// `with_chat_token` for a shell that may carry the AI-chat mark: marked and holding no chat token, the client is
    /// refused instead of reading the user's token.
    pub(crate) fn with_marks(ctx: CliContext, chat_token: Option<String>, ai_chat: bool) -> Self {
        Self {
            ctx,
            resolved: None,
            target_printed: AtomicBool::new(false),
            chat_token: chat_token.filter(|t| !t.is_empty()),
            ai_chat,
        }
    }

    pub fn context(&self) -> &CliContext {
        &self.ctx
    }

    /// Why a command that needs the chat socket cannot run here: a chat token never opens a socket, so such a command
    /// refuses before it does anything else.
    pub(crate) fn socket_refusal(&self) -> Option<&'static str> {
        self.chat_token.is_some().then_some(ai_chat_shell::SOCKET_REFUSAL)
    }

    async fn resolve(&mut self) -> Result<&ResolvedTarget, ClientError> {
        if self.resolved.is_none() {
            let (bearer, config_port) = ai_chat_shell::credential_for(&self.ctx, self.chat_token.as_deref(), self.ai_chat)
                .map_err(ClientError::ServerRefused)?;
            let preferred = env::var(INSTANCE_ENV).ok().filter(|s| !s.is_empty());
            let supervisor_status = self.ctx.read_supervisor_status();
            let discovery = discover_server(&DiscoveryInput {
                db_file: &self.ctx.db_file,
                profile: self.ctx.profile.as_deref(),
                token: bearer.hello_token(),
                chat: bearer.is_chat(),
                config_port,
                strict_instance: self.ctx.strict_instance.as_deref(),
                preferred_instance: preferred.as_deref(),
                dir: &self.ctx.home,
                supervisor_status,
            })
            .await;
            self.resolved = Some(ResolvedTarget { discovery, bearer });
        }
        Ok(self.resolved.as_ref().expect("just initialized"))
    }

    /// The verified server and what to present to it. No server is `ServerDown` with the user's token (a caller may then
    /// work on the database itself), but a refusal with a chat's: a chat never falls back to the database.
    async fn verified(&mut self) -> Result<Verified, ClientError> {
        let db_file = self.ctx.db_file.clone();
        let (ep, bearer, chat) = {
            let target = self.resolve().await?;
            let chat = target.bearer.is_chat();
            match &target.discovery {
                Discovery::None if chat => {
                    return Err(ClientError::ServerRefused(ai_chat_shell::no_server_for_chat(&db_file)));
                }
                Discovery::None => {
                    return Err(ClientError::ServerDown(format!(
                        "No PPM is running on {db_file} — start it with 'ppm start'"
                    )));
                }
                Discovery::Refused(reason) => return Err(ClientError::ServerRefused(reason.clone())),
                Discovery::Server(ep) => (ep.clone(), target.bearer.header_token().map(str::to_owned), chat),
            }
        };
        self.print_target(&ep);
        let Some(lb) = parse_loopback_url(&ep.base_url) else {
            return Err(ClientError::ServerRefused(format!(
                "The PPM on {db_file} (pid {}) is not on a loopback address ({})",
                ep.pid, ep.base_url
            )));
        };
        Ok(Verified { ep, lb, bearer, chat })
    }

    fn print_target(&self, ep: &ServerEndpoint) {
        if !self.target_printed.swap(true, Ordering::SeqCst) {
            let prof = self.ctx.profile.as_deref().unwrap_or("default");
            let addr = ep.base_url.strip_prefix("http://").unwrap_or(&ep.base_url);
            eprintln!("→ PPM {prof} ({}) at {addr}", self.ctx.db_file);
        }
    }

    /// Where a chat socket opens (`serverSocketUrl`): the verified server's loopback address and,
    /// when sign-in is on, the token its sockets are signed with. The same checks as a write: an AI
    /// chat bound to another database is refused, no server is `ServerDown`, an unproven one refused.
    pub async fn socket_endpoint(&mut self) -> Result<SocketEndpoint, ClientError> {
        if let Some(why) = self.socket_refusal() {
            return Err(ClientError::ServerRefused(why.to_owned()));
        }
        if let Some(why) = ai_chat_write_refusal(&self.ctx.db_path) {
            return Err(ClientError::ServerRefused(why));
        }
        let v = self.verified().await?;
        Ok(SocketEndpoint {
            connect_host: v.lb.connect_host,
            url_host: v.lb.url_host,
            port: v.lb.port,
            token: v.bearer,
        })
    }

    /// Calls `/api<path>` on the verified running PPM server (`serverRequest`).
    pub async fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        let payload_bytes = if method == "GET" {
            None
        } else {
            let val = body.unwrap_or_else(|| json!({}));
            Some(serde_json::to_vec(&val).unwrap_or_else(|_| b"{}".to_vec()))
        };
        let ct = if method == "GET" {
            None
        } else {
            Some("application/json")
        };
        self.request_raw(method, path, ct, payload_bytes.as_deref(), timeout)
            .await
    }

    /// Calls `/api<path>` on the verified running PPM server with an arbitrary raw body & content type
    /// (used for `multipart/form-data` uploads such as `ppm projects icon`).
    pub async fn request_raw(
        &mut self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        self.request_raw_detailed(method, path, content_type, body, timeout)
            .await
            .map_err(|(e, _)| e)
    }

    /// `request_raw`, and for a [`ClientError::ServerHttp`] the answer's status and `code`.
    pub async fn request_raw_detailed(
        &mut self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Value, (ClientError, Option<HttpErrorDetail>)> {
        self.request_raw_inner(method, path, content_type, body, timeout)
            .await
    }

    async fn request_raw_inner(
        &mut self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Value, (ClientError, Option<HttpErrorDetail>)> {
        if method != "GET" {
            if let Some(why) = ai_chat_write_refusal(&self.ctx.db_path) {
                return Err((ClientError::ServerRefused(why), None));
            }
        }
        let Verified { ep, lb, bearer, chat } = self.verified().await.map_err(|e| (e, None))?;

        let ua = format!("ppm-cli/{VERSION}");
        let auth_hdr = bearer.map(|t| format!("Bearer {t}"));
        let mut headers: Vec<(&str, &str)> = vec![("X-PPM-Request", "1"), ("User-Agent", &ua)];
        if let Some(auth) = &auth_hdr {
            headers.push(("Authorization", auth.as_str()));
        }
        if in_ai_chat() || chat {
            headers.push(("X-PPM-AI-Chat", "1"));
        }
        if let Some(ct) = content_type {
            headers.push(("Content-Type", ct));
        }

        let full_path = format!("/api{path}");
        let reply = http_loopback::request(&lb, method, &full_path, &headers, body, timeout)
            .await
            .map_err(|e| {
                let err = match e {
                    LoopbackError::Timeout(_) => ClientError::ServerTimeout(format!(
                        "The PPM at {} did not answer within {}s",
                        ep.base_url,
                        timeout.as_secs().max(1)
                    )),
                    other => ClientError::ServerRefused(format!(
                        "The PPM at {} did not answer ({other})",
                        ep.base_url
                    )),
                };
                (err, None)
            })?;

        let parsed: Option<Value> = serde_json::from_slice(&reply.body).ok();
        let ok_flag = parsed.as_ref().is_some_and(|v| v["ok"] == true);
        if !ok_flag {
            let msg = parsed
                .as_ref()
                .and_then(|v| v["error"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("HTTP {}", reply.status));
            let code = parsed
                .as_ref()
                .and_then(|v| v["code"].as_str())
                .map(str::to_owned);
            let detail = Some(HttpErrorDetail { status: reply.status, code });
            // A chat's token turned away: said as such, and the user's token is not tried instead.
            if chat && reply.status == 401 {
                return Err((
                    ClientError::ServerRefused(format!(
                        "PPM did not accept this chat's token ({msg}). The chat may have been deleted, or PPM restarted \
                         after it started; the user's own token is never tried from a chat."
                    )),
                    detail,
                ));
            }
            return Err((ClientError::ServerHttp(msg), detail));
        }
        Ok(parsed
            .and_then(|mut v| v.get_mut("data").map(Value::take))
            .unwrap_or(Value::Null))
    }
    /// `serverStream`: `GET /api<path>` on the verified running PPM, answered as soon as its head
    /// arrives so the caller reads the body (server-sent events) itself. Never writes, so an AI
    /// chat bound to another database is not refused here; never falls back to this process.
    pub async fn open_stream(
        &mut self,
        path: &str,
        head_timeout: Duration,
    ) -> Result<(http_loopback::StreamHead, http_loopback::LoopbackStream), ClientError> {
        let Verified { ep, lb, bearer, chat } = self.verified().await?;
        let ua = format!("ppm-cli/{VERSION}");
        let auth_hdr = bearer.map(|t| format!("Bearer {t}"));
        let mut headers: Vec<(&str, &str)> = vec![("X-PPM-Request", "1"), ("User-Agent", &ua)];
        if let Some(auth) = &auth_hdr {
            headers.push(("Authorization", auth.as_str()));
        }
        if in_ai_chat() || chat {
            headers.push(("X-PPM-AI-Chat", "1"));
        }
        http_loopback::open_stream(&lb, &format!("/api{path}"), &headers, head_timeout)
            .await
            .map_err(|e| match e {
                LoopbackError::Timeout(_) => ClientError::ServerTimeout(format!(
                    "The PPM at {} did not answer within {}s",
                    ep.base_url,
                    head_timeout.as_secs().max(1)
                )),
                other => ClientError::ServerRefused(format!(
                    "The PPM at {} did not answer ({other})",
                    ep.base_url
                )),
            })
    }
}

/// Builds a `multipart/form-data` body holding a single uploaded file part.
pub fn build_multipart_file(
    field_name: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    let mut rnd = [0u8; 16];
    let _ = crate::platform::fill_random_bytes(&mut rnd);
    let boundary: String = format!(
        "----ppmcli{}",
        rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let safe_name: String = filename
        .chars()
        .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
        .collect();
    let safe_name = if safe_name.is_empty() {
        "file".to_owned()
    } else {
        safe_name
    };
    let mut out = Vec::with_capacity(bytes.len() + 256);
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{field_name}\"; filename=\"{safe_name}\"\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(format!("Content-Type: {mime}\r\n\r\n").as_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_chat_write_refusal_blocks_cross_db_and_allows_same_db() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("ppm-rs.db");
        let b = dir.path().join("ppm.dev.db");
        assert!(ai_chat_write_refusal_with(&a, &a, true).is_none());
        assert!(ai_chat_write_refusal_with(&a, &b, false).is_none());
        let msg = ai_chat_write_refusal_with(&a, &b, true).unwrap();
        assert!(msg.contains("ppm.dev.db") && msg.contains("ppm-rs.db"));
    }

    #[tokio::test]
    async fn refused_instance_leaves_older_db_untouched_and_corrupt_db_propagates_error() {
        let dir = tempfile::tempdir().unwrap();
        let old_path = dir.path().join("ppm.legacy.db");
        {
            let seed = rusqlite::Connection::open(&old_path).unwrap();
            seed.execute_batch(
                "CREATE TABLE legacy(note TEXT);
                 INSERT INTO legacy VALUES('v0');
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        }
        let ctx = CliContext {
            home: dir.path().to_path_buf(),
            profile: Some("legacy".into()),
            db_file: "ppm.legacy.db".into(),
            db_path: old_path.clone(),
            strict_instance: Some("999999".into()),
        };
        let mut cli = CliClient::new(ctx);
        let err = cli
            .request(
                "PUT",
                "/settings/config-key",
                Some(json!({"key": "device_name", "value": "nope"})),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ClientError::ServerRefused(ref m) if m.contains("is instance 999999")));

        // Verify older DB was NOT migrated, NOT switched to WAL, and had NO auth/settings created.
        assert!(!dir.path().join("ppm.legacy.db-wal").exists());
        let check = storage::open_db_file_readonly(dir.path(), "ppm.legacy.db").unwrap();
        let uv: i64 = check.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        let jm: String = check.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let tables: Vec<String> = check
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(uv, 0);
        assert_eq!(jm.to_ascii_lowercase(), "delete");
        assert_eq!(tables, vec!["legacy"]);

        // Corrupt DB propagates a real read failure (ServerRefused, never ServerDown).
        let corrupt_path = dir.path().join("ppm.corrupt.db");
        fs::write(&corrupt_path, b"not a sqlite database").unwrap();
        let corrupt_ctx = CliContext {
            home: dir.path().to_path_buf(),
            profile: Some("corrupt".into()),
            db_file: "ppm.corrupt.db".into(),
            db_path: corrupt_path,
            strict_instance: None,
        };
        let mut corrupt_cli = CliClient::new(corrupt_ctx);
        let err = corrupt_cli
            .request(
                "PUT",
                "/settings/config-key",
                Some(json!({"key": "device_name", "value": "nope"})),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ClientError::ServerRefused(ref m) if m.contains("Failed to read")));
    }
}
