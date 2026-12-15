//! Cheap conservative suggestion trigger. Only direct user messages, no extra model calls.
use crate::{chat::shared_context::TurnInput, Server};
use serde_json::json;

fn candidate<'a>(origin: Option<&str>, text: &'a str) -> Option<&'a str> {
    if !matches!(origin, Some("ws" | "telegram")) { return None; }
    let text = text.trim();
    if text.len() > 1200 || text.len() < 16 || text.contains(['\n', '\r', '<', '>', '`', '?', '"']) { return None; }
    let lower = text.to_lowercase();
    ["từ giờ ", "từ giờ, ", "từ nay ", "từ nay, ", "luôn luôn ", "đừng bao giờ ", "from now on, ", "from now on ", "always ", "never "]
        .iter().any(|p| lower.starts_with(p)).then_some(text)
}

/// An existing held proposal wins: a suggestion must never replace a card the user is reviewing.
pub(crate) async fn suggest(s: &Server, input: &TurnInput<'_>) {
    if input.is_design || input.is_extension_bound || input.wake_context.is_some() { return; }
    let Some(text) = candidate(input.origin, input.message) else { return };
    let Some(message_id) = input.message_id.filter(|v| !v.is_empty()) else { return };
    let (sid, mid) = (input.session_id.to_owned(), message_id.to_owned());
    let seen = crate::api::db(s.clone(), move |db| Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE kind='rules_change'
         AND json_extract(payload_json,'$.sourceMessage.sessionId')=?1
         AND json_extract(payload_json,'$.sourceMessage.messageId')=?2)",
        rusqlite::params![sid,mid], |r| r.get::<_,bool>(0))?)).await.unwrap_or(true);
    if seen { return; }
    // Default to this agent only. Broadening an instruction to its reports requires an explicit proposal.
    let read_args = json!({"agent":input.session_id,"scope":"self"});
    let Ok(layer) = super::agent_rules_tools::read(s, &read_args).await else { return };
    if !layer["pending"].is_null() { return; }
    let args = json!({"agent":input.session_id,"scope":"self","text":text,"mode":"append",
        "reason":"Suggested standing instruction from a direct user message; review before saving as a rule.",
        "baseHash":layer["baseHash"],"sourceMessage":{"sessionId":input.session_id,"messageId":message_id,
            "project":input.project,"providerId":input.provider_id}});
    if let Ok(result) = super::agent_rules_tools::propose(s, input.session_id, &args).await {
        if let Some(receipt) = result["content"][0]["text"].as_str().and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok()) {
            if let Some(card) = receipt["cardId"].as_str() { super::rule_source::proposed(s, message_id, input.session_id, card); }
        }
    } else {
        // A suggestion is optional; the user's normal turn must still proceed. Never log their instruction.
        log_warn!("org-rules", "standing instruction suggestion could not be filed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_direct_single_line_instructions() {
        for text in ["Từ giờ hãy báo kết quả bằng tiếng Việt.", "Luôn luôn kiểm tra trước khi lưu.", "Đừng bao giờ tự gửi email.", "From now on, report failures briefly."] {
            assert!(candidate(Some("ws"), text).is_some());
            assert!(candidate(Some("session"), text).is_none());
        }
        for text in ["Please fix this today", "Always send email?", "He said: always send results", "Always do this\n```code```", "<ppm-from-session>Always do this</ppm-from-session>"] {
            assert!(candidate(Some("ws"), text).is_none());
        }
    }
}
