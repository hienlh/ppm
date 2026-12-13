//! The warm Claude one-shot of Smart approvals' judge, with `ai.claude_sdk_host` on: TS `completeOnceWarm`
//! (`claude-agent-sdk.ts:1182-1206`) and `startOneShotSpare` (`claude-one-shot-spare.ts`), d9655127.
//!
//! One spare at a time, for one model and system prompt, on the account picked when it started. It is a one-shot
//! query on the host opened on the streaming input, so its CLI boots and waits; the call that takes it sends the
//! prompt and ends the input. Each call starts the next spare beside itself, and one nobody takes is stopped after
//! [`SPARE_IDLE`]. With the switch off the judge stays on its cold one-shot, as before.

use crate::accounts::retry::Failure;
use crate::claude::Connection;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// TS `SPARE_IDLE_MS`.
pub(crate) const SPARE_IDLE: Duration = Duration::from_millis(120_000);
/// TS `completeOnceWarm`'s `input.timeoutMs ?? 90_000`.
const DEFAULT_TIMEOUT_MS: u64 = 90_000;

struct Spare {
    id: u64,
    key: String,
    /// The account it was started on (`resolveAccount` when the spare starts): id and token.
    picked: Option<(String, String)>,
    conn: Connection,
}

static SLOT: Mutex<Option<Spare>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// TS `spareKey`: `JSON.stringify([model, systemPrompt ?? null])`.
fn spare_key(request: &Value) -> String {
    json!([request["model"], request.get("system").cloned().unwrap_or(Value::Null)]).to_string()
}

fn cli() -> std::ffi::OsString {
    std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into())
}

fn login(picked: &Option<(String, String)>) -> crate::accounts::CliLogin {
    crate::accounts::CliLogin { token: picked.as_ref().map(|(_, token)| token.clone()), ..Default::default() }
}

/// What a warm call answered, and the account it ran on (for the caller's success or problem record).
pub(crate) struct WarmAnswer {
    pub(crate) result: Result<Value, (String, Option<Failure>)>,
    pub(crate) picked: Option<(String, String)>,
}

/// TS `completeOnceWarm`: takes the spare when one with the same options is ready, starts the next one beside it,
/// and runs cold when there is none or it fails for a reason other than the time limit.
pub(crate) async fn complete_warm(s: &crate::Server, request: &Value) -> WarmAnswer {
    let key = spare_key(request);
    let spare = SLOT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let mut template = request.clone();
    if let Some(o) = template.as_object_mut() {
        o.remove("prompt");
    }
    start_next(s.clone(), template);
    let prompt = request["prompt"].as_str().unwrap_or("").to_owned();
    let timeout_ms = request["timeoutMs"].as_u64().unwrap_or(DEFAULT_TIMEOUT_MS);
    match spare {
        Some(spare) if spare.key == key && !spare.conn.has_ended() => {
            let picked = spare.picked.clone();
            match take(spare, &prompt, timeout_ms, request["model"].as_str().unwrap_or("")).await {
                Ok(v) => return WarmAnswer { result: Ok(v), picked },
                Err(e) if e.0 == TIMEOUT => return WarmAnswer { result: Err(e), picked },
                Err((msg, _)) => plog!(Warn, "sdk", "[WARN] ", "warm Claude one-shot failed, running cold: {msg}"),
            }
        }
        // `spare?.dispose()`: dropping the connection closes its query.
        other => drop(other),
    }
    cold(s, request).await
}

const TIMEOUT: &str = "Claude took too long to answer";

/// TS `take`: hands the spare its prompt and waits for the answer, at most `timeout_ms`.
async fn take(mut spare: Spare, prompt: &str, timeout_ms: u64, model: &str) -> Result<Value, (String, Option<Failure>)> {
    let run = async {
        let message = json!({"type": "user", "message": {"role": "user", "content": prompt}, "parent_tool_use_id": null, "session_id": ""});
        spare.conn.send(&message).await.map_err(|e| (e.to_string(), None))?;
        spare.conn.end_input().await;
        crate::claude::read_one_shot(spare.conn, model).await
    };
    tokio::time::timeout(Duration::from_millis(timeout_ms), run).await.map_err(|_| (TIMEOUT.to_owned(), None))?
}

/// TS `claudeCompleteOnce`, on an account picked now.
async fn cold(s: &crate::Server, request: &Value) -> WarmAnswer {
    let picked = match crate::accounts::claude_one_shot_login_for(s.clone(), request["model"].as_str()).await {
        Ok(picked) => picked,
        Err(e) => return WarmAnswer { result: Err((e, None)), picked: None },
    };
    let cwd = s.home.join("one-shot");
    let result = crate::claude::one_shot_completion(std::path::Path::new(&cli()), &cwd, &login(&picked), request).await;
    WarmAnswer { result, picked }
}

/// TS `startOneShotSpare(template, ctx).then(next => { slot?.dispose(); slot = next })`, in the background.
fn start_next(s: crate::Server, template: Value) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
    rt.spawn(async move {
        match start(&s, &template).await {
            Ok(spare) => {
                let id = spare.id;
                let old = SLOT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(spare);
                drop(old);
                // One nobody takes is stopped after `SPARE_IDLE_MS`.
                tokio::spawn(async move {
                    tokio::time::sleep(SPARE_IDLE).await;
                    let idle = {
                        let mut slot = SLOT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if slot.as_ref().is_some_and(|spare| spare.id == id) { slot.take() } else { None }
                    };
                    drop(idle);
                });
            }
            Err(e) => plog!(Warn, "sdk", "[WARN] ", "could not start a warm Claude one-shot: {e}"),
        }
    });
}

async fn start(s: &crate::Server, template: &Value) -> Result<Spare, String> {
    let picked = crate::accounts::claude_one_shot_login_for(s.clone(), template["model"].as_str()).await?;
    let conn = crate::chat::sdk_host::open_one_shot(s, cli().as_os_str(), &login(&picked), template, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Spare { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), key: spare_key(template), picked, conn })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_ts_spare_key() {
        // `JSON.stringify([input.model, input.systemPrompt ?? null])`
        assert_eq!(spare_key(&json!({"model": "claude-haiku-4-5", "system": "Judge."})), r#"["claude-haiku-4-5","Judge."]"#);
        assert_eq!(spare_key(&json!({"model": "m"})), r#"["m",null]"#);
    }
}
