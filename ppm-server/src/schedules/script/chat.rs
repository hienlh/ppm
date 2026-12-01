//! `ctx.ai.chat` and `ctx.ai.finished`: one PPM chat per key of a schedule (`chat-bridge.ts`).
use super::ctx::ChatOptions;
use crate::Server;
use serde_json::Value;

pub async fn chat(_s: &Server, _schedule: &Value, _key: &str, _prompt: &str, _opts: &ChatOptions) -> Result<Value, String> {
    Err("ctx.ai.chat is not available in this build yet".into())
}

pub async fn finished(_s: &Server, _id: i64) -> Result<Value, String> {
    Ok(Value::Array(vec![]))
}
