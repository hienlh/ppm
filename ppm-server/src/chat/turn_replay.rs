//! TS `entry.turnEvents`: the running turn's numbered events, replayed to a socket that reconnects or asks to `resync`
//! mid-turn (`sendTurnEvents`). Kept under a chat's `cards` lock, because a card is numbered and kept here when it is
//! shown, which can happen whenever another card ends.
use serde_json::{json, Value};

/// TS `BUFFERABLE_TYPES`: the frames numbered with `streamSeq` and kept for the replay.
pub(super) fn bufferable(event: &Value) -> bool {
    matches!(
        event["type"].as_str(),
        Some(
            "text"
                | "thinking"
                | "tool_use"
                | "tool_result"
                | "auto_approved"
                | "approval_request"
                | "approval_resolved"
                | "error"
                | "done"
                | "account_info"
                | "account_retry"
                | "team_detected"
                | "session_recovered"
        )
    )
}

#[derive(Default)]
pub(super) struct TurnReplay {
    events: Vec<Value>,
    /// TS `entry.nestedBuffered`: how many of them a nested agent's children took.
    nested_buffered: usize,
    /// TS `entry.currentUserMessage` / `currentClientMessageId`: the message the running turn answers.
    pub(super) user_message: Option<Value>,
    pub(super) client_message_id: Option<String>,
}

impl TurnReplay {
    /// TS `emitNestedChild`'s budget: whether a nested agent's child still has room in the running turn's replay.
    pub(super) fn take_nested_slot(&mut self) -> bool {
        const MAX_NESTED_TURN_EVENTS: usize = 2_000;
        let room = self.nested_buffered < MAX_NESTED_TURN_EVENTS;
        if room {
            self.nested_buffered += 1;
        }
        room
    }

    /// TS `bufferAndBroadcast`: a bufferable frame takes the chat's next `streamSeq` and is kept up to
    /// `MAX_TURN_EVENTS`, a `tool_result` also written onto its `tool_use` so a replay that lost it still shows it; a
    /// `done` empties the buffer for the next turn. Anything else goes out as it is.
    pub(super) fn number(&mut self, state: &mut Value, event: &mut Value) {
        if !bufferable(event) {
            return;
        }
        let seq = state["streamSeq"].as_u64().unwrap_or(0) + 1;
        state["streamSeq"] = json!(seq);
        event["streamSeq"] = json!(seq);
        const MAX_TURN_EVENTS: usize = 10_000;
        if self.events.len() < MAX_TURN_EVENTS {
            self.events.push(event.clone());
        }
        if event["type"] == "tool_result" {
            if let Some(id) = event["toolUseId"].as_str() {
                if let Some(used) = self.events.iter_mut().rev().find(|e| e["type"] == "tool_use" && e["toolUseId"] == id) {
                    let mut result = json!({"output":event["output"],"isError":event["isError"],"exitCode":event["exitCode"]});
                    if crate::assistant::card_store::truthy(&event["autoApproved"]) {
                        result["autoApproved"] = event["autoApproved"].clone();
                    }
                    // `undefined` fields are left out of TS's JSON.
                    result.as_object_mut().unwrap().retain(|_, v| !v.is_null());
                    used["result"] = result;
                }
            }
        }
        if event["type"] == "done" {
            self.clear();
        }
    }

    pub(super) fn clear(&mut self) {
        self.events.clear();
        self.nested_buffered = 0;
    }

    /// TS `sendTurnEvents`: the running turn so far, as one authoritative snapshot; `None` with nothing buffered.
    pub(super) fn frame(&self, stream_seq: u64) -> Option<Value> {
        let last = self.events.last()?["streamSeq"].as_u64().unwrap_or(0);
        let mut frame = json!({"type":"turn_events","events":self.events,"userMessage":self.user_message.clone().unwrap_or(Value::Null)});
        if let Some(id) = &self.client_message_id {
            frame["clientMessageId"] = json!(id);
        }
        frame["streamSeq"] = json!(stream_seq);
        if last < stream_seq {
            frame["truncated"] = json!(true);
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bufferable_frame_is_numbered_and_kept_and_others_are_not() {
        let mut replay = TurnReplay::default();
        let mut state = json!({"streamSeq": 4});
        for kind in ["text", "approval_request", "auto_approved", "error", "account_retry", "session_recovered", "phase_changed"] {
            let mut ev = json!({"type": kind});
            replay.number(&mut state, &mut ev);
            assert_eq!(ev.get("streamSeq").is_some(), kind != "phase_changed", "{kind}");
        }
        assert_eq!(state["streamSeq"], 10);
        let frame = replay.frame(10).unwrap();
        let kinds: Vec<_> = frame["events"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["text", "approval_request", "auto_approved", "error", "account_retry", "session_recovered"]);
        let mut done = json!({"type": "done"});
        replay.number(&mut state, &mut done);
        assert!(replay.frame(11).is_none());
    }
}
