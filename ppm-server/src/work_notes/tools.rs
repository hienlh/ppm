//! `work_note_add` and `work_notes_read` on `/api/sessions-mcp`. No card: a note is information, not an action, and
//! the server takes the caller from the chat's token.

use super::Who;
use crate::{api::Failure, Server};
use serde_json::{json, Value};

pub(crate) const ADD_TOOL: &str = "work_note_add";
pub(crate) const READ_TOOL: &str = "work_notes_read";

pub(crate) fn is_tool(name: &str) -> bool {
    name == ADD_TOOL || name == READ_TOOL
}

pub(crate) async fn call(s: Server, project: String, session: String, tool: &str, args: Value) -> Result<Value, Failure> {
    let adding = tool == ADD_TOOL;
    let scrubbed = s.clone();
    let result = crate::api::db(s, move |db| {
        let who = Who { project, session };
        if adding {
            // Vault values first, then anything shaped like a credential.
            let scrub = |text: &str| crate::memory::redact_secrets(&scrubbed.vault.scrubber.scrub(text, None));
            super::add(db, &scrub, &who, &args, super::now_ms())
        } else {
            super::read(db, &who, &args)
        }
    })
    .await?;
    Ok(json!({"content":[{"type":"text","text":serde_json::to_string_pretty(&result)?}],"isError":false}))
}
