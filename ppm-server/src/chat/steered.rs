//! A message pushed into a running Claude CLI, until the CLI begins its turn (`chat/socket.rs`).

use serde_json::Value;

pub(crate) struct Steered {
    /// Its queue entry's id, which its turn takes.
    pub(crate) id: String,
    /// The uuid its frame went in under: `id`, or one of its own after the CLI was replaced.
    pub(crate) sent_as: String,
    pub(crate) msg: Value,
    pub(crate) frame: Value,
}

impl Steered {
    pub(crate) fn client(&self) -> String {
        self.msg["clientMessageId"].as_str().unwrap_or("").to_owned()
    }
}

/// How much of a transcript's end is read for messages pushed moments ago. One that is not found is sent again.
const TAIL: u64 = 4 * 1024 * 1024;

/// How far the replaced CLI got with the messages that waited in it. It takes them in order.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Gone {
    /// It answered this many of the first ones.
    pub(crate) answered: usize,
    /// It took this many into turns that were refused or cut short, `answered` included: they stand unanswered at the end
    /// of the chat, where the next turn reads them. Never fewer than `answered`.
    pub(crate) taken: usize,
}

/// What the chat's transcript says of `sent`, the uuids the messages went in under. Read once its CLI is gone.
pub(crate) fn gone(cwd: &str, id: &str, sent: &[String]) -> Gone {
    let Ok(path) = super::history::transcript_path(cwd, id) else { return Gone::default() };
    let Ok(size) = path.metadata().map(|m| m.len()) else { return Gone::default() };
    let start = size.saturating_sub(TAIL);
    match crate::agent_transcript::tail::read_range(&path, start, size - start) {
        Ok(bytes) => gone_in(&String::from_utf8_lossy(&bytes), sent),
        Err(_) => Gone::default(),
    }
}

fn gone_in(tail: &str, sent: &[String]) -> Gone {
    let (mut read, mut answered, mut open) = (0, 0, 0);
    for row in tail.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        if let Some(at) = row["uuid"].as_str().and_then(|u| sent.iter().position(|s| s == u)) {
            // The CLI reads the messages that wait together as one, under the last one's uuid.
            read = at + 1;
        } else if row["type"] == "assistant" && row["isSidechain"] != true && read > answered {
            let (refused, stop) = (row["isApiErrorMessage"] == true || !row["error"].is_null(), &row["message"]["stop_reason"]);
            let thinking = |b: &Value| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"));
            if !refused && row["message"]["content"].as_array().is_some_and(|c| !c.is_empty() && c.iter().all(thinking)) {
                // No answer yet: each block is a row of its own, all with the message's stop reason.
                continue;
            }
            if refused || stop.is_null() || stop == "tool_use" {
                open = read;
            } else {
                answered = read;
            }
        }
    }
    // Read with nothing after it: the CLI went before the API had answered. A resumed CLI closes such a message with "No
    // response requested.", so it and whatever was refused before it have to be sent again.
    Gone { answered, taken: if open == read { read } else { answered } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_message_is_answered_taken_or_to_be_sent_again_by_what_follows_it() {
        let sent = ["a", "b", "c"].map(str::to_owned);
        let user = |uuid: &str| json!({"type":"user","uuid":uuid,"message":{"role":"user","content":"x"}});
        let said = |extra: Value| {
            let mut row = json!({"type":"assistant","uuid":"s","message":{"role":"assistant","stop_reason":"end_turn","content":[]}});
            row.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            row
        };
        let (answer, refusal) = (said(json!({})), said(json!({"isApiErrorMessage":true,"error":"authentication_failed"})));
        let block = |kind: &str, stop: Value| said(json!({"message":{"stop_reason":stop,"content":[{"type":kind}]}}));
        let tool = block("tool_use", json!("tool_use"));
        let of = |rows: &[&Value]| {
            let gone = gone_in(&rows.iter().map(|r| format!("{r}\n")).collect::<String>(), &sent);
            (gone.answered, gone.taken)
        };
        let (p, a, b, c) = (user("p"), user("a"), user("b"), user("c"));
        assert_eq!(of(&[&p, &answer]), (0, 0), "the turn before them");
        assert_eq!(of(&[&a]), (0, 0), "it went before the API answered");
        assert_eq!(of(&[&a, &said(json!({"isSidechain":true}))]), (0, 0), "a subagent's words");
        assert_eq!(of(&[&a, &refusal]), (0, 1));
        assert_eq!(of(&[&a, &refusal, &b]), (0, 0), "the one read last hides the one before it");
        assert_eq!(of(&[&a, &refusal, &b, &answer]), (2, 2), "answered with the one after it");
        assert_eq!(of(&[&a, &answer, &answer, &b]), (1, 1));
        assert_eq!(of(&[&a, &answer, &b, &refusal]), (1, 2));
        assert_eq!(of(&[&b, &answer]), (2, 2), "`a` and `b` read as one message, under the last one's uuid");
        assert_eq!(of(&[&b, &refusal]), (0, 2));
        assert_eq!(of(&[&a, &tool, &p]), (0, 1), "cut short at a tool call");
        assert_eq!(of(&[&a, &tool, &p, &answer]), (1, 1));
        let thought = block("thinking", json!("end_turn"));
        assert_eq!(of(&[&a, &thought]), (0, 0), "it went before it wrote the answer it had thought of");
        assert_eq!(of(&[&a, &block("thinking", Value::Null)]), (0, 0));
        assert_eq!(of(&[&a, &thought, &block("text", json!("end_turn"))]), (1, 1));
        assert_eq!(of(&[&a, &thought, &tool]), (0, 1));
        assert_eq!(of(&[&a, &block("text", Value::Null)]), (0, 1), "a reply cut short is carried on");
        assert_eq!(of(&[&a, &block("tool_use", Value::Null)]), (0, 1));
        let gone = gone_in(&format!("half a row\"}}}}\n{c}\n{answer}\n"), &sent);
        assert_eq!(gone, Gone { answered: 3, taken: 3 });
    }
}
