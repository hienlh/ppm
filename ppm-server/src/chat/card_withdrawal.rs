//! A chat waiting on one of PPM's own cards (a session tool's card, a `db_execute` change, a vault unlock) reads nothing:
//! its tool call holds until the card is answered, for up to an hour. When the user writes to such a chat (today the one
//! door is the user's Telegram words about a task, `assistant::chat_control`), the card is withdrawn: settled as not
//! allowed with nothing done, the call returns, and the chat reads the words. It asks again if it still needs to (TS
//! `src/server/ws/chat-ppm-card-withdrawal.ts`, which still withdraws on any real message).
//!
//! Rules (03/12/2026 with the manager; narrowed 23/12/2026 with the user's OK):
//! - Only the user's own words withdraw. A message from an AI (another chat, another project's manager, the PPM
//!   Assistant) waits behind the card instead, and its sender is told the user must answer the card first: a manager gets
//!   messages from many sources, and each one took a card away before the user could answer it. The chat stays blocked
//!   until the user answers or the card times out (a database change 30 minutes, a session tool's card 60). The waiting
//!   message sits in that chat's queue: a restart before then drops it unread (`chat::messages_behind_cards`
//!   keeps a list of them on disk and tells their senders after any restart).
//! - The user's answer to another card, forwarded into the chat, is not words typed for it: it waits behind the card too
//!   (`assistant::chat_control`).
//! - PPM's own messages (news, a schedule, restart news, the digest) never withdraw either. Callers pass only real doors.
//! - Withdrawing is never answering: nothing runs, the result tells the AI so in those words, and the card's end is
//!   recorded as withdrawn ([`CardEnd`]), never as the user's Deny.
//! - A late press on a withdrawn card (in PPM or on Telegram) does nothing and says the card was replaced, naming the card
//!   that replaced it when the same request is waiting again.
//!
//! A provider's own card (a Bash approval, a question) is never withdrawn: answering it either way would be deciding for
//! the user. Neither is a deferred card (`collab::deferred`): it holds no call.

use crate::Server;
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

/// Withdrawn cards remembered for a late press; the oldest go first.
const MAX_REMEMBERED: usize = 500;

/// Why an AI's message waits behind a card of PPM's own, said back to its sender.
const AN_AI_MESSAGE_WAITS: &str = "a message from another chat or the PPM Assistant never withdraws a card of PPM's own, so your message waits in that chat's queue until the user answers that card or it times out, and is read then. A PPM restart before then drops it unread, and PPM tells you after the restart so you can send it again. Tell the user which card holds that chat and that it needs their answer";

/// How one of PPM's own cards ended, for the record its mirror keeps (the Assistant's card, `card_lookup`, Telegram).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardEnd {
    /// The user answered it: allowed or denied.
    Answered { approved: bool },
    /// The user wrote to the chat while it waited, so it was withdrawn and nothing was done.
    Withdrawn,
    /// Nobody answered within its wait.
    Expired,
    /// Anything else: the call went away, its chat stopped or was deleted, or the request failed after it was shown.
    Ended,
}
impl CardEnd {
    /// The lifecycle reason listeners read (`ApprovalResolved`): only an answer is "answered".
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Answered { .. } => "answered",
            Self::Withdrawn => "withdrawn",
            Self::Expired => "expired",
            Self::Ended => "request_ended",
        }
    }
}

/// Who sent the message that withdraws a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    User,
    Assistant,
    Session,
}
impl By {
    fn sender(self) -> &'static str {
        match self {
            Self::User => "The user wrote to this chat",
            Self::Assistant => "The PPM Assistant sent this chat a message",
            Self::Session => "Another chat sent this chat a message",
        }
    }
}

/// What the AI reads in place of an answer. `queued`: the message joins only once this turn is over, so the turn has to
/// end for it to be read.
pub(crate) fn interrupted_message(by: By, queued: bool) -> String {
    let then = if queued {
        "the message is delivered when this turn ends. End this turn now (say briefly what you were about to do), read it, "
    } else {
        "read that message first (it is next in this chat), "
    };
    format!(
        "Interrupted: {} while this card waited, so the card was withdrawn and NOTHING was done — {then}then, if this is still needed, ask again with exactly the same request.",
        by.sender()
    )
}

/// Fields that change between two asks of the same request: the AI's own words for why (reworded each time) and the
/// card's countdowns. Left out of a request's identity, so a late press on a withdrawn card finds the same request asked
/// again in other words.
const VOLATILE_FIELDS: [&str; 7] = ["reason", "purpose", "attemptsLeft", "lockedUntil", "retryAfterMs", "expiresAt", "shownAt"];

fn stable_input(value: &Value, depth: usize) -> Value {
    if depth > 8 {
        return value.clone();
    }
    match value {
        Value::Array(items) => Value::Array(items.iter().map(|v| stable_input(v, depth + 1)).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().filter(|k| !VOLATILE_FIELDS.contains(&k.as_str())).collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), stable_input(&map[k], depth + 1));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// A request's identity in a chat: its tool and what it asks for, whatever the request id.
pub(crate) fn request_key(session: &str, tool: &str, input: &Value) -> String {
    let text = serde_json::to_string(&stable_input(input, 0)).unwrap_or_default();
    format!("{session}\n{tool}\n{}", crate::schedules::proposals::sha256_of(text.as_bytes()))
}

/// One of PPM's own cards a chat waits on.
pub(crate) struct PendingCard {
    pub request_id: String,
    pub tool: &'static str,
    pub input: Value,
    /// The user is answering it this moment (a vault password being checked).
    pub answering: bool,
    broker: Broker,
}
#[derive(Clone, Copy)]
enum Broker {
    Db,
    Collab,
    Vault,
}

/// Every PPM card `ids` (one chat's original and canonical ids) waits on, from every broker (TS `ppmApprovals.pendingCards`).
pub(crate) fn pending_cards(s: &Server, ids: &[&str]) -> Vec<PendingCard> {
    let mut out: Vec<PendingCard> = Vec::new();
    for id in ids {
        for (request_id, input) in s.db_approvals.pending_cards(id) {
            out.push(PendingCard { request_id, tool: "ppm:db_execute", input, answering: false, broker: Broker::Db });
        }
        for (request_id, input) in s.collab_approvals.pending_cards(id) {
            out.push(PendingCard { request_id, tool: "ppm:session_collab", input, answering: false, broker: Broker::Collab });
        }
        for (request_id, input, answering) in s.vault.broker.pending_cards(id) {
            out.push(PendingCard { request_id, tool: crate::vault::broker::VAULT_CARD_APPROVAL, input, answering, broker: Broker::Vault });
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|c| seen.insert(c.request_id.clone()));
    out
}

fn cancel(s: &Server, card: &PendingCard, message: &str) -> bool {
    match card.broker {
        Broker::Db => s.db_approvals.withdraw(&card.request_id, message),
        Broker::Collab => s.collab_approvals.withdraw(&card.request_id, message),
        Broker::Vault => s.vault.broker.withdraw(&card.request_id, message),
    }
}

#[derive(Default)]
struct Inner {
    /// Withdrawn cards by request id, for a late press: (the chat's ids, key).
    withdrawn: HashMap<String, (Vec<String>, String)>,
    order: VecDeque<String>,
}

/// The server's memory of withdrawn cards, and of the AI messages waiting behind a card (`behind`).
#[derive(Clone, Default)]
pub(crate) struct Withdrawals {
    inner: Arc<Mutex<Inner>>,
    pub(crate) behind: super::messages_behind_cards::MessagesBehindCards,
}

/// A card a message did not withdraw (an AI's message, or the user is answering it): the message waits behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub request_id: String,
    pub tool: String,
    pub reason: String,
}

#[derive(Default, Debug)]
pub(crate) struct Withdrawn {
    /// Request ids withdrawn.
    pub withdrawn: Vec<String>,
    pub kept: Vec<Kept>,
}
impl Withdrawn {
    /// What a sender is told when its message waits behind a kept card (TS `waitingBehindCard`).
    pub(crate) fn waiting_behind_card(&self) -> Option<String> {
        self.kept.first().map(|k| format!("The chat waits on a card ({}) the user has not answered; {}.", k.tool, k.reason))
    }
}

/// A PPM card as a sender waiting on its chat is told of it: what kind it is, never what it asks.
pub(crate) fn card_title(tool: &str) -> &'static str {
    match tool {
        "ppm:db_execute" => "A database change",
        crate::vault::broker::VAULT_CARD_APPROVAL => "A vault unlock",
        _ => "A session tool's card",
    }
}

/// Why a message sent to a chat waits: the chat stands on a card the user has not answered (a provider's own approval
/// or question, which PPM never answers for the user). Said back to the sender — the PPM Assistant, another chat — so
/// it can tell the user which card holds the chat and where it can be answered (TS `waitingCardReason`). Only the
/// tool's name is given, never the request's content: the sender is another AI.
pub(crate) fn waiting_card_reason(card: &Value, shown_at: Option<i64>) -> String {
    let question = card["isQuestion"] == true;
    let what = if question { "a question".to_owned() } else { format!("an approval for {}", card["tool"].as_str().unwrap_or("")) };
    let since = shown_at.filter(|&at| at != 0).map(|at| format!(" since {}", crate::assistant::chat_tools::iso_ms(at))).unwrap_or_default();
    // The same rule Telegram applies before it offers Allow: the whole request, fitting, nothing hidden.
    let allowable = question || crate::assistant::telegram::approval_format::format_approval_card(card, "").allow;
    let place = if allowable {
        "The user can answer it in PPM or from Telegram, where it was sent with a link."
    } else {
        "It can be allowed only in PPM (Telegram can only deny it, and links to the chat)."
    };
    format!(
        "The chat waits on the user's answer to {what}{since}, so your message waits in its queue and is read once the user answers it. A PPM restart before then drops it unread, and PPM tells you after the restart so you can send it again. {place} Tell the user which card holds the chat."
    )
}

/// What a late press on a withdrawn card is told.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WithdrawnNote {
    pub message: String,
    /// The card asking the same thing now, when there is one.
    pub replaced_by: Option<String>,
}

impl Withdrawals {
    fn remember(inner: &mut Inner, request_id: &str, ids: &[&str], key: &str) {
        inner.withdrawn.insert(request_id.to_owned(), (ids.iter().map(|i| (*i).to_owned()).collect(), key.to_owned()));
        inner.order.push_back(request_id.to_owned());
        while inner.order.len() > MAX_REMEMBERED {
            if let Some(old) = inner.order.pop_front() {
                inner.withdrawn.remove(&old);
            }
        }
    }

    /// A real message from `by` reached the chat `ids` names: the user's own words withdraw the PPM cards it waits on;
    /// any other message waits behind them, and the result says which (said back to its sender). Call only after the
    /// message is in (a refused message withdraws nothing). `ids[0]` is the id the chat goes by.
    pub(crate) fn withdraw_for_message(&self, s: &Server, ids: &[&str], by: By, queued: bool) -> Withdrawn {
        let session = ids.first().copied().unwrap_or_default();
        let mut result = Withdrawn::default();
        for card in pending_cards(s, ids) {
            // The user is answering it this moment (a vault password being checked): withdrawing it would throw away
            // an answer they already gave. It settles in a moment either way.
            if card.answering {
                result.kept.push(Kept {
                    request_id: card.request_id.clone(),
                    tool: card.tool.into(),
                    reason: "the user is answering it right now, so it settles in a moment".into(),
                });
                continue;
            }
            if by != By::User {
                plog!(Info, "chat", "", "session={session} card {} ({}) kept: a message from {by:?} waits behind it", card.request_id, card.tool);
                result.kept.push(Kept { request_id: card.request_id.clone(), tool: card.tool.into(), reason: AN_AI_MESSAGE_WAITS.into() });
                continue;
            }
            // Remembered before the cancel: a late press racing it is told the card was withdrawn.
            let key = request_key(session, card.tool, &card.input);
            Self::remember(&mut self.inner.lock().unwrap(), &card.request_id, ids, &key);
            if !cancel(s, &card, &interrupted_message(by, queued)) {
                self.inner.lock().unwrap().withdrawn.remove(&card.request_id);
                continue;
            }
            plog!(Info, "chat", "", "session={session} card {} ({}) withdrawn: a message from {by:?} arrived", card.request_id, card.tool);
            result.withdrawn.push(card.request_id);
        }
        result
    }

    /// What a late press on `request_id` is told, or None for a card that was not withdrawn.
    pub(crate) fn note(&self, s: &Server, request_id: &str) -> Option<WithdrawnNote> {
        let (ids, key) = self.inner.lock().unwrap().withdrawn.get(request_id).cloned()?;
        let session = ids.first().cloned().unwrap_or_default();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let again = pending_cards(s, &refs)
            .into_iter()
            .find(|c| c.request_id != request_id && request_key(&session, c.tool, &c.input) == key);
        Some(match again {
            Some(c) => WithdrawnNote {
                message: "This card was replaced: the user wrote to the chat, so it was withdrawn and nothing was done. The chat asked again — see the new card.".into(),
                replaced_by: Some(c.request_id),
            },
            None => WithdrawnNote {
                message: "This card was withdrawn when the user wrote to the chat, so nothing was done. If the chat still needs it, it asks again with a new card.".into(),
                replaced_by: None,
            },
        })
    }
}

/// A 409 for a late press on a withdrawn card (`{error, replacedBy?}`), or None for a card that was not withdrawn.
pub(crate) fn late_press(s: &Server, request_id: &str) -> Option<axum::response::Response> {
    use axum::response::IntoResponse;
    let note = s.card_withdrawals.note(s, request_id)?;
    let mut body = serde_json::json!({"ok": false, "error": note.message});
    if let Some(id) = note.replaced_by {
        body["replacedBy"] = Value::String(id);
    }
    Some((axum::http::StatusCode::CONFLICT, axum::Json(body)).into_response())
}

/// The user wrote to the chat instead of answering (a typed reply on a card that supersedes the chat's approvals): the
/// chat's cards of PPM's own end as withdrawn, as any of the user's typed words withdraw them. A card the user is
/// answering this moment stays for the caller to cancel.
pub(crate) fn withdraw_for_typed_reply(s: &Server, ids: &[&str]) -> Withdrawn {
    s.card_withdrawals.withdraw_for_message(s, ids, By::User, false)
}

/// What was published for `request_id` when its card ended (lifecycle reason, approved), for tests of other modules.
#[cfg(test)]
pub(crate) fn resolved_for_test(request_id: &str) -> Vec<(&'static str, bool)> {
    super::approval_queue::RESOLVED_LOG.lock().unwrap().get(request_id).cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_interrupted_message_says_who_wrote_and_what_to_do() {
        assert_eq!(
            interrupted_message(By::User, false),
            "Interrupted: The user wrote to this chat while this card waited, so the card was withdrawn and NOTHING was done — read that message first (it is next in this chat), then, if this is still needed, ask again with exactly the same request."
        );
        assert!(interrupted_message(By::Session, true).contains("Another chat sent this chat a message while this card waited"));
        assert!(interrupted_message(By::Assistant, true).contains("End this turn now"));
    }

    /// TS `tests/unit/services/waiting-card-reason.test.ts`.
    #[test]
    fn the_waiting_card_reason_names_the_card_and_where_to_answer_it_never_its_content() {
        let at = 1_796_284_800_000; // 2026-12-03T08:00:00.000Z
        let text = waiting_card_reason(&json!({"requestId": "r1", "tool": "Bash", "input": {"command": "rm -rf build"}, "isQuestion": false}), Some(at));
        assert_eq!(
            text,
            "The chat waits on the user's answer to an approval for Bash since 2026-12-03T08:00:00.000Z, so your message waits in its queue and is read once the user answers it. A PPM restart before then drops it unread, and PPM tells you after the restart so you can send it again. The user can answer it in PPM or from Telegram, where it was sent with a link. Tell the user which card holds the chat."
        );
        assert!(!text.contains("rm -rf"));
        let long = json!({"requestId": "r2", "tool": "Bash", "input": {"command": format!("echo {}", "x".repeat(10_000))}, "isQuestion": false});
        let text = waiting_card_reason(&long, None);
        assert!(text.contains("only in PPM") && !text.contains(" since "), "{text}");
        assert!(!text.contains("xxxx"));
        let question = waiting_card_reason(&json!({"requestId": "r3", "tool": "AskUserQuestion", "input": {"questions": []}, "isQuestion": true}), None);
        assert!(question.contains("answer to a question, so") && question.contains("from Telegram"), "{question}");
    }

    #[test]
    fn a_request_is_the_same_whatever_its_wording_or_countdown_and_key_order() {
        let a = json!({"sql": "DELETE FROM t", "reason": "clean up", "expiresAt": 1, "nested": {"b": 1, "a": [{"purpose": "x", "z": 2}]}});
        let b = json!({"nested": {"a": [{"z": 2, "purpose": "y"}], "b": 1}, "reason": "tidy", "sql": "DELETE FROM t", "expiresAt": 2});
        assert_eq!(request_key("s", "ppm:db_execute", &a), request_key("s", "ppm:db_execute", &b));
        assert_ne!(request_key("s", "ppm:db_execute", &a), request_key("s", "ppm:db_execute", &json!({"sql": "DELETE FROM u"})));
        assert_ne!(request_key("s", "ppm:db_execute", &a), request_key("s", "ppm:vault", &a));
        assert_ne!(request_key("s", "ppm:db_execute", &a), request_key("other", "ppm:db_execute", &a));
    }

    async fn first_pending(s: &Server, session: &str) -> String {
        for _ in 0..500 {
            if let Some(id) = s.collab_approvals.pending_id_for(session) {
                return id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("no card appeared for {session}");
    }

    /// A message from an AI (another chat, a manager of another project, the PPM Assistant) never withdraws a card of
    /// PPM's own: it waits behind the card, however often it comes, and the sender is told the user must answer the card.
    /// Only the user's own words withdraw it. Real case (QL Nxsys, 23/12 11:28 and 11:29 UK): two database changes
    /// withdrawn by "a message from Session" before the user could answer them.
    #[tokio::test]
    async fn an_ais_message_never_withdraws_a_ppm_card_it_waits_behind_it_and_only_the_users_words_withdraw() {
        use crate::collab::approvals::{request, Outcome};
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _chat = s.chats.insert_test_handle(&s, "proj", proj.clone(), "chat-1", "thinking");
        let ask = |reason: &str| {
            let (s2, input) = (s.clone(), json!({"kind": "pair_limit", "target": "other", "reason": reason}));
            tokio::spawn(async move { request(&s2, "proj", "chat-1", input, false).await })
        };
        let w = &s.card_withdrawals;

        // 1. Messages from other chats and from the Assistant, five in a row: the card stays every time, each sender is
        //    told its message waits behind a card the user must answer, and nothing is remembered as withdrawn.
        let task = ask("first wording");
        let first = first_pending(&s, "chat-1").await;
        for by in [By::Session, By::Assistant, By::Session, By::Session, By::Assistant] {
            let out = w.withdraw_for_message(&s, &["chat-1"], by, false);
            assert!(out.withdrawn.is_empty(), "{by:?}: {out:?}");
            assert_eq!(out.kept.len(), 1, "{by:?}");
            assert_eq!(out.kept[0].request_id, first);
            let behind = out.waiting_behind_card().expect("the sender hears why its message waits");
            assert!(behind.contains("ppm:session_collab") && behind.contains("never withdraws"), "{behind}");
            assert!(!behind.contains("already withdrawn"), "{behind}");
            // The message waits in memory: the sender is told a restart drops it unread, never "do not send it again".
            assert!(behind.contains("waits in that chat's queue") && behind.contains("A PPM restart before then drops it unread, and PPM tells you"), "{behind}");
            assert!(!behind.contains("Do not send it again"), "{behind}");
        }
        assert!(s.collab_approvals.has(&first), "the card still waits");
        assert!(!task.is_finished());
        assert!(w.note(&s, &first).is_none(), "a kept card was never withdrawn");

        // 2. The user's own words withdraw it: nothing is allowed, the AI reads why. A late press is refused.
        let out = w.withdraw_for_message(&s, &["chat-1"], By::User, false);
        assert_eq!(out.withdrawn, vec![first.clone()]);
        assert!(out.kept.is_empty() && out.waiting_behind_card().is_none());
        assert_eq!(task.await.unwrap(), Outcome::Refused { reason: "withdrawn", message: interrupted_message(By::User, false) });
        assert!(!s.collab_approvals.has(&first));
        let note = w.note(&s, &first).unwrap();
        assert!(note.message.starts_with("This card was withdrawn") && note.replaced_by.is_none(), "{note:?}");
        assert!(w.note(&s, "never-withdrawn").is_none());
        assert!(late_press(&s, "never-withdrawn").is_none());

        // 3. The chat asks again (reworded): a late press on the old card names the new one, with a 409.
        let task = ask("second wording");
        let second = first_pending(&s, "chat-1").await;
        assert_eq!(w.note(&s, &first).unwrap().replaced_by.as_deref(), Some(second.as_str()));
        let late = late_press(&s, &first).unwrap();
        assert_eq!(late.status(), axum::http::StatusCode::CONFLICT);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(late.into_body(), 1 << 16).await.unwrap()).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["replacedBy"], second.as_str());
        assert!(body["error"].as_str().unwrap().starts_with("This card was replaced"));

        // 4. The user's words withdraw the same request again and again: no count holds them back.
        assert_eq!(w.withdraw_for_message(&s, &["chat-1"], By::User, false).withdrawn, vec![second]);
        let _ = task.await;
        for round in 0..3 {
            let task = ask(&format!("again {round}"));
            let card = first_pending(&s, "chat-1").await;
            assert_eq!(w.withdraw_for_message(&s, &["chat-1"], By::User, false).withdrawn, vec![card], "round {round}");
            assert!(matches!(task.await.unwrap(), Outcome::Refused { reason: "withdrawn", .. }), "round {round}");
        }

        // 5. An AI's message waits behind the card; the user answers it and the call goes on with that answer.
        let task = ask("fifth wording");
        let fifth = first_pending(&s, "chat-1").await;
        assert!(w.withdraw_for_message(&s, &["chat-1"], By::Session, false).withdrawn.is_empty());
        assert!(s.collab_approvals.settle_test(&fifth, "allow_once"));
        assert_eq!(task.await.unwrap(), Outcome::Allowed("allow_once".into()));
    }

    #[tokio::test]
    async fn a_card_being_answered_is_kept_and_provider_cards_are_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let w = &s.card_withdrawals;
        // The chat waits on a database change, on a vault card whose password is being checked, and on its provider's
        // own Bash approval.
        let mut db_rx = s.db_approvals.register_for_test("db-1", "chat-2", json!({"sql": "DELETE FROM t"}));
        let _vault_rx = s.vault.broker.register_card_for_test("vault-1", "chat-2", json!({"name": "key"}), true);
        let (_commands, state) = s.chats.insert_test_handle(&s, "proj", proj.clone(), "chat-2", "thinking");
        state.lock().unwrap()["pendingApproval"] = json!({"requestId": "bash-1", "tool": "Bash", "input": {"command": "ls"}});

        let out = w.withdraw_for_message(&s, &["chat-2"], By::User, false);
        assert_eq!(out.withdrawn, vec!["db-1".to_owned()]);
        assert_eq!(out.kept.len(), 1);
        assert_eq!(out.kept[0].request_id, "vault-1");
        assert!(out.kept[0].reason.contains("answering it right now"));
        assert_eq!(format!("{:?}", db_rx.try_recv().unwrap()), format!("Withdrawn({:?})", interrupted_message(By::User, false)));
        assert!(!s.db_approvals.has("db-1"));
        assert!(!s.vault.broker.pending_cards("chat-2").is_empty(), "the card being answered stays");
        assert_eq!(state.lock().unwrap()["pendingApproval"]["requestId"], "bash-1", "a provider's card is never withdrawn");

        // A vault card nobody is answering: the Assistant's message waits behind it; the user's words withdraw it, and
        // its call reads why.
        let mut vault_rx = s.vault.broker.register_card_for_test("vault-2", "chat-3", json!({"name": "other"}), false);
        let out = w.withdraw_for_message(&s, &["chat-3"], By::Assistant, false);
        assert!(out.withdrawn.is_empty() && out.kept.len() == 1, "{out:?}");
        assert!(vault_rx.try_recv().is_err(), "the vault card still waits");
        let out = w.withdraw_for_message(&s, &["chat-3"], By::User, false);
        assert_eq!(out.withdrawn, vec!["vault-2".to_owned()]);
        // Told as a withdrawal (not a plain cancel), so the card's end is recorded as withdrawn.
        assert_eq!(format!("{:?}", vault_rx.try_recv().unwrap()), format!("Withdrawn({:?})", interrupted_message(By::User, false)));

        // Two database changes waiting in one chat: another chat's message keeps both; the user's words withdraw both,
        // each call told why; another chat's card stays.
        let mut a_rx = s.db_approvals.register_for_test("db-a", "chat-4", json!({"sql": "DELETE FROM a"}));
        let mut b_rx = s.db_approvals.register_for_test("db-b", "chat-4", json!({"sql": "DELETE FROM b"}));
        let _other_rx = s.db_approvals.register_for_test("db-c", "chat-5", json!({"sql": "DELETE FROM c"}));
        let out = w.withdraw_for_message(&s, &["chat-4"], By::Session, false);
        assert!(out.withdrawn.is_empty() && out.kept.len() == 2, "{out:?}");
        assert!(a_rx.try_recv().is_err() && b_rx.try_recv().is_err(), "both still wait");
        let mut out = w.withdraw_for_message(&s, &["chat-4"], By::User, false);
        out.withdrawn.sort();
        assert_eq!(out.withdrawn, vec!["db-a".to_owned(), "db-b".to_owned()]);
        let told = format!("Withdrawn({:?})", interrupted_message(By::User, false));
        assert_eq!(format!("{:?}", a_rx.try_recv().unwrap()), told);
        assert_eq!(format!("{:?}", b_rx.try_recv().unwrap()), told);
        assert!(s.db_approvals.pending_cards("chat-4").is_empty());
        assert!(s.db_approvals.has("db-c"), "another chat's card stays");

        // A chat with no PPM card: nothing happens.
        let out = w.withdraw_for_message(&s, &["nobody"], By::User, false);
        assert!(out.withdrawn.is_empty() && out.kept.is_empty());
    }
}
