//! The cards a chat waits on, as the PPM Assistant mirrors them (TS `chat-waiting-card-signals.ts` and
//! `ordinary-chat-cards.ts`; `manager_signals.rs` listens and calls these): one built the same way whether the card is in
//! front of the chat or queued behind another, a queued one moved to the front, one left unanswered too long, a card that
//! takes a password typed into PPM (named only), an MCP server that needs a sign-in again, and the request ending.
//!
//! Which chats count (`ordinaryChatFor`): every chat of a registered project, whoever opened it, except the Assistant's own
//! sessions, a manager chat (mirrored as its manager's card, without `chat`) and an extension's turn. A Design chat's card
//! is a link only, answered in its design's tab.
use super::report_tools::clean_card_title;
use super::telegram::{deciding_input::deciding_input, questions};
use serde_json::{json, Map, Value};

/// Why a card that takes a password typed into PPM is answered there and nowhere else.
pub const PPM_ONLY_REASON: &str = "Answer it in the chat in PPM: it needs a password typed there, which is never asked for anywhere else.";
/// The `approval_resolved` reason of a card nobody answered before its deadline.
pub const EXPIRED_REASON: &str = "expired";
pub const EXPIRED_NOTE: &str = "Expired: nobody answered in time, so nothing was done";
/// A card of PPM's own withdrawn because the user wrote to its chat (`chat::card_withdrawal`): nobody denied it.
pub const WITHDRAWN_REASON: &str = "withdrawn";
pub const WITHDRAWN_NOTE: &str = "Withdrawn: the user wrote to the chat while it waited, so nothing was done";
pub const UNTITLED_CHAT: &str = "Untitled chat";

/// Where a chat's waiting card goes: its manager's card, or the chat's own.
#[derive(Clone, Debug, PartialEq)]
pub struct CardOwner {
    pub project_name: String,
    pub project_key: String,
    pub session_id: String,
    /// An ordinary chat: its name as PPM shows it and its provider. None for a manager chat.
    pub chat: Option<(String, String)>,
    /// A Design chat: the design it belongs to.
    pub design: Option<String>,
}

/// A card to store, as `assistantCards.create` takes it (no wake: a mirror is not news for the Assistant).
#[derive(Clone, Debug, PartialEq)]
pub struct NewCard {
    pub kind: &'static str,
    pub project_name: String,
    pub project_key: String,
    pub session_id: String,
    pub title: String,
    pub body: String,
    pub payload: Value,
}

/// The card store as the mirror needs it.
pub trait CardOps {
    /// The open approval or question card mirroring `request_id`, as rendered (`findOpenRequestCard`): of the chat
    /// `session_id` (under any id it had), or of any chat when `None` (an MCP sign-in card, one per project and server).
    /// Two chats may wait on requests with the same id (a Claude approval keeps the CLI's own request id, where the
    /// reference mints a UUID and can look up by the request id alone), so a chat's card is always looked up with its
    /// chat (`docs/deviations.md`).
    fn open_request_card(&self, session_id: Option<&str>, request_id: &str) -> Option<Value>;
    fn create(&self, card: NewCard);
    /// Merges `patch` into an open card's payload (a null value removes the key) and tells listeners with `change`.
    fn patch_payload(&self, id: &str, patch: Map<String, Value>, change: &'static str);
    /// Moves an open card to `resolved` with `answer`.
    fn resolve(&self, id: &str, answer: Value);
    /// The open sign-in notice of an MCP server (`openMcpSignInCard`); none by default.
    fn open_mcp_sign_in_card(&self, _server: &str) -> Option<Value> {
        None
    }
    /// Takes out of a mirrored request every vault value its chat's turn read (`turnSecretScrubber.scrubIn`).
    fn scrub(&self, value: Value, _session_id: &str) -> Value {
        value
    }
}

/// The chat engine's `approval_request` event as card listeners see it (`liveApprovalCard`).
pub fn live_card(ev: &Value) -> Value {
    let mut card = json!({"requestId": ev["requestId"], "tool": ev["tool"], "input": ev["input"], "isQuestion": ev["tool"] == "AskUserQuestion"});
    for key in ["summary", "questions", "expiresAt", "remember"] {
        if !ev[key].is_null() {
            card[key] = ev[key].clone();
        }
    }
    card
}

/// The card mirroring `card` of the chat, ready to be stored (`mirrorCardInput`).
pub fn mirror_card_input(owner: &CardOwner, card: &Value, source_session: &str, ops: &dyn CardOps, extra: Map<String, Value>) -> NewCard {
    let question = card["isQuestion"] == true;
    let mut payload = Map::new();
    payload.insert("requestId".into(), card["requestId"].clone());
    let title = if question {
        let asked = card["questions"].as_array().cloned().unwrap_or_else(|| questions::normalize_claude(&card["input"]));
        let asked = ops.scrub(Value::Array(asked), source_session);
        let title = clean_card_title(asked[0]["question"].as_str().unwrap_or(""), "Question");
        payload.insert("questions".into(), asked);
        title
    } else {
        let deciding = ops.scrub(deciding_input(card).to_value(), source_session);
        let title = clean_card_title(deciding["title"].as_str().unwrap_or(""), "Approval");
        payload.insert("deciding".into(), deciding);
        title
    };
    if let Some((title, provider)) = &owner.chat {
        payload.insert("chat".into(), json!({"title": title, "providerId": provider}));
    }
    if let Some(slug) = &owner.design {
        payload.insert("answerInPpm".into(), json!("design"));
        payload.insert("design".into(), json!({"slug": slug}));
    }
    if card["expiresAt"].is_number() {
        payload.insert("expiresAt".into(), card["expiresAt"].clone());
    }
    if !question && !card["remember"].is_null() {
        payload.insert("remember".into(), card["remember"].clone());
    }
    payload.extend(extra);
    NewCard {
        kind: if question { "question" } else { "approval" },
        project_name: owner.project_name.clone(),
        project_key: owner.project_key.clone(),
        session_id: owner.session_id.clone(),
        title,
        body: String::new(),
        payload: Value::Object(payload),
    }
}

/// A card waits behind another of its chat: mirrored now, with nothing to press until it is in front.
pub fn mirror_queued(owner: Option<&CardOwner>, card: &Value, source_session: &str, ops: &dyn CardOps) {
    let Some(owner) = owner else { return };
    if ops.open_request_card(Some(source_session), card["requestId"].as_str().unwrap_or("")).is_some() {
        return;
    }
    let mut extra = Map::new();
    extra.insert("queued".into(), json!(true));
    ops.create(mirror_card_input(owner, card, source_session, ops, extra));
}

/// A card reached the front of its chat: one mirrored while queued becomes answerable. True when a mirror exists.
pub fn promote_queued(card: &Value, session_id: &str, ops: &dyn CardOps) -> bool {
    let Some(row) = ops.open_request_card(Some(session_id), card["requestId"].as_str().unwrap_or("")) else { return false };
    if row["payload"]["queued"] == true {
        let mut patch = Map::new();
        patch.insert("queued".into(), Value::Null);
        ops.patch_payload(row["id"].as_str().unwrap_or(""), patch, "shown");
    }
    true
}

/// A card unanswered past `APPROVAL_OVERDUE_MS`, and again at each later reminder: its mirror says since when, and rings
/// once more each time. A round already told is not told twice (TS `markOverdueCard`).
pub fn mark_overdue(session_id: &str, request_id: &str, shown_at: i64, scheduled: bool, round: u32, ops: &dyn CardOps) {
    let Some(row) = ops.open_request_card(Some(session_id), request_id) else { return };
    // The user snoozed it: nothing rings until it comes back (`card_snooze.rs`).
    if row["snoozedUntil"].is_number() {
        return;
    }
    // A later reminder (20 minutes, an hour) rings again; a round already told is not told twice.
    if !row["payload"]["waitingSince"].is_null() && u64::from(round) <= row["payload"]["overdueRound"].as_u64().unwrap_or(0) {
        return;
    }
    let mut patch = Map::new();
    patch.insert("waitingSince".into(), json!(shown_at));
    patch.insert("overdueRound".into(), json!(round));
    if scheduled {
        patch.insert("scheduledTurn".into(), json!(true));
    }
    ops.patch_payload(row["id"].as_str().unwrap_or(""), patch, "overdue");
}

/// A chat called a tool of these MCP servers and was refused for want of a sign-in: a notice, one per server whichever
/// project (`raiseMcpSignInCards`). A chat running into a server that already has an open notice joins that notice's
/// chats. The notice waits on nobody: the user signs in when they need the server, or dismisses it.
pub fn raise_mcp_sign_in(owner: Option<&CardOwner>, servers: &[String], ops: &dyn CardOps) {
    use super::mcp_sign_in_notice::{chats, NOTICE_BODY, NOTICE_KIND};
    let Some(owner) = owner else { return };
    let mut chat = json!({"sessionId": owner.session_id, "projectName": owner.project_name, "projectPath": owner.project_key});
    if let Some((t, p)) = &owner.chat {
        chat["title"] = json!(t);
        chat["providerId"] = json!(p);
    }
    for server in servers {
        if let Some(open) = ops.open_mcp_sign_in_card(server) {
            let mut list = chats(&open);
            if !list.iter().any(|c| c["sessionId"] == owner.session_id.as_str()) {
                list.push(chat.clone());
                let mut patch = Map::new();
                patch.insert("mcpChats".into(), json!(list));
                ops.patch_payload(open["id"].as_str().unwrap_or(""), patch, "changed");
            }
            continue;
        }
        let title = clean_card_title(&format!("{server} needs a sign-in"), "MCP sign-in");
        // PPM saw it itself: no manager wrote it, so the card carries no manager's provenance line.
        let mut payload = json!({"mcpServer": server, "mcpChats": [chat.clone()], "detected": true});
        if let Some((t, p)) = &owner.chat {
            payload["chat"] = json!({"title": t, "providerId": p});
        }
        ops.create(NewCard { kind: NOTICE_KIND, project_name: owner.project_name.clone(), project_key: owner.project_key.clone(), session_id: owner.session_id.clone(), title, body: NOTICE_BODY.into(), payload });
    }
}

/// Why a deferred card (a script schedule) is allowed only in PPM (TS `REVIEW_IN_PPM_REASON`).
pub const REVIEW_IN_PPM_REASON: &str = "Allow it only in the chat in PPM, where the whole script is shown. The chat is not stopped: it goes on, and PPM tells it your answer.";

/// A `db_execute` or vault card, or a deferred card (`review_in_ppm`): only that the chat waits, never what it asks
/// (`onPpmOnlyCardShown`). `title` is a deferred card's server-made headline.
pub fn ppm_only_shown(owner: Option<&CardOwner>, session_id: &str, request_id: &str, kind: &str, title: Option<&str>, ops: &dyn CardOps) {
    if ops.open_request_card(Some(session_id), request_id).is_some() {
        return;
    }
    let Some(owner) = owner else { return };
    let (fallback, reason) = match kind {
        "db_execute" => ("A database change waits for your approval", PPM_ONLY_REASON),
        "vault" => ("A vault item waits to be unlocked", PPM_ONLY_REASON),
        "review_in_ppm" => ("A script schedule waits for your approval in PPM", REVIEW_IN_PPM_REASON),
        _ => return,
    };
    let title = match title {
        Some(t) => super::report_tools::clean_card_title(t, fallback),
        None => fallback.to_owned(),
    };
    let mut payload = json!({
        "requestId": request_id, "answerInPpm": kind,
        "deciding": {"kind": kind, "title": title, "facts": [], "text": "", "complete": false, "incompleteReason": reason},
    });
    if let Some((t, p)) = &owner.chat {
        payload["chat"] = json!({"title": t, "providerId": p});
    }
    if let Some(slug) = &owner.design {
        payload["design"] = json!({"slug": slug});
    }
    ops.create(NewCard { kind: "approval", project_name: owner.project_name.clone(), project_key: owner.project_key.clone(), session_id: owner.session_id.clone(), title, body: String::new(), payload });
}

/// The request ended anywhere but on the card itself: its mirror is resolved, saying how (`onApprovalResolved`).
pub fn resolved(session_id: &str, request_id: &str, approved: bool, reason: &str, by: Option<&str>, now: i64, ops: &dyn CardOps) {
    // An answer given on the card itself is recorded by the card's own route.
    if by == Some("assistant_card") {
        return;
    }
    let Some(row) = ops.open_request_card(Some(session_id), request_id) else { return };
    let answered = reason == "answered";
    let chat = if row["payload"]["chat"].is_null() { "in the manager chat" } else { "in the chat" };
    let telegram = by == Some("telegram");
    let note = if telegram {
        "Answered on Telegram".to_owned()
    } else if answered && by == Some("waiting") {
        "Answered in Waiting on you".to_owned()
    } else if answered {
        format!("Answered {chat}")
    } else if reason == EXPIRED_REASON {
        EXPIRED_NOTE.to_owned()
    } else if reason == WITHDRAWN_REASON {
        WITHDRAWN_NOTE.to_owned()
    } else {
        "No longer waiting".to_owned()
    };
    let mut answer = json!({"by": if answered { "user" } else { "ppm" }, "channel": if telegram { "telegram" } else { "chat" }, "at": now, "note": note});
    if answered {
        answer["approved"] = json!(approved);
    }
    ops.resolve(row["id"].as_str().unwrap_or(""), answer);
}

/// What `ordinaryChatFor` reads about a chat.
pub struct ChatFacts {
    pub is_assistant: bool,
    pub is_manager: bool,
    pub extension_turn: bool,
    pub design_slug: Option<String>,
    pub title: Option<String>,
}

/// The owner of an ordinary chat's waiting cards, when they are the Assistant's to show (see the module doc).
pub fn ordinary_chat_owner(session_id: &str, project_name: &str, project_key: Option<&str>, provider_id: &str, facts: &ChatFacts) -> Option<CardOwner> {
    if project_name.is_empty() || project_name == "__assistant__" || facts.is_assistant || facts.is_manager || facts.extension_turn {
        return None;
    }
    let key = project_key?;
    let title = facts.title.as_deref().map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty()).unwrap_or_else(|| UNTITLED_CHAT.into());
    Some(CardOwner {
        project_name: project_name.into(),
        project_key: key.into(),
        session_id: session_id.into(),
        chat: Some((title, provider_id.into())),
        design: facts.design_slug.clone(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A card store in memory: what was created, patched and resolved.
    #[derive(Default)]
    pub(crate) struct Store {
        pub cards: Mutex<Vec<Value>>,
        pub changes: Mutex<Vec<(String, &'static str)>>,
    }
    impl CardOps for Store {
        fn open_request_card(&self, session_id: Option<&str>, request_id: &str) -> Option<Value> {
            self.cards
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|c| c["status"] == "open" && c["payload"]["requestId"] == request_id && session_id.is_none_or(|s| c["sessionId"] == s))
                .cloned()
        }
        fn open_mcp_sign_in_card(&self, server: &str) -> Option<Value> {
            self.cards.lock().unwrap().iter().find(|c| c["status"] == "open" && c["kind"] == "failed" && c["payload"]["mcpServer"] == server).cloned()
        }
        fn create(&self, card: NewCard) {
            let mut cards = self.cards.lock().unwrap();
            let id = format!("c{}", cards.len() + 1);
            cards.push(json!({"id": id, "kind": card.kind, "projectName": card.project_name, "projectKey": card.project_key, "sessionId": card.session_id,
                "title": card.title, "body": card.body, "payload": card.payload, "status": "open", "answer": null}));
            self.changes.lock().unwrap().push((id, "created"));
        }
        fn patch_payload(&self, id: &str, patch: Map<String, Value>, change: &'static str) {
            let mut cards = self.cards.lock().unwrap();
            let Some(c) = cards.iter_mut().find(|c| c["id"] == id && c["status"] == "open") else { return };
            let p = c["payload"].as_object_mut().unwrap();
            for (k, v) in patch {
                if v.is_null() {
                    p.remove(&k);
                } else {
                    p.insert(k, v);
                }
            }
            self.changes.lock().unwrap().push((id.into(), change));
        }
        fn resolve(&self, id: &str, answer: Value) {
            let mut cards = self.cards.lock().unwrap();
            if let Some(c) = cards.iter_mut().find(|c| c["id"] == id && c["status"] == "open") {
                c["status"] = json!("resolved");
                c["answer"] = answer;
                self.changes.lock().unwrap().push((id.into(), "changed"));
            }
        }
    }

    pub(crate) fn owner(chat: bool) -> CardOwner {
        CardOwner {
            project_name: "app".into(),
            project_key: "/work/app".into(),
            session_id: "s1".into(),
            chat: chat.then(|| ("Fix the build".to_owned(), "claude".to_owned())),
            design: None,
        }
    }

    fn bash(id: &str) -> Value {
        live_card(&json!({"type": "approval_request", "requestId": id, "tool": "Bash", "input": {"command": "rm -rf build"}, "origin": "ppm"}))
    }

    #[test]
    fn a_queued_card_is_mirrored_unpressable_and_promoted_once_in_front() {
        let store = Store::default();
        mirror_queued(Some(&owner(true)), &bash("r1"), "s1", &store);
        mirror_queued(Some(&owner(true)), &bash("r1"), "s1", &store);
        let cards = store.cards.lock().unwrap().clone();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["kind"], "approval");
        assert_eq!(cards[0]["payload"]["queued"], true);
        assert_eq!(cards[0]["payload"]["chat"], json!({"title": "Fix the build", "providerId": "claude"}));
        assert_eq!(cards[0]["payload"]["deciding"]["text"], "rm -rf build");
        assert!(promote_queued(&bash("r1"), "s1", &store));
        assert!(store.cards.lock().unwrap()[0]["payload"].get("queued").is_none());
        assert!(!promote_queued(&bash("r2"), "s1", &store));
        assert_eq!(store.changes.lock().unwrap().iter().map(|c| c.1).collect::<Vec<_>>(), ["created", "shown"]);
    }

    #[test]
    fn a_question_is_titled_by_its_first_question() {
        let store = Store::default();
        let card = live_card(&json!({"requestId": "q1", "tool": "AskUserQuestion",
            "input": {"questions": [{"question": "Which branch?", "header": "Branch", "options": [{"label": "main"}], "multiSelect": false}]}}));
        store.create(mirror_card_input(&owner(false), &card, "s1", &store, Map::new()));
        let c = &store.cards.lock().unwrap()[0];
        assert_eq!((c["kind"].as_str(), c["title"].as_str()), (Some("question"), Some("Which branch?")));
        assert_eq!(c["payload"]["questions"][0]["id"], "q1");
        assert!(c["payload"].get("chat").is_none() && c["payload"].get("deciding").is_none());
    }

    /// Written before the implementation: a card the user snoozed is not rung as overdue while snoozed.
    #[test]
    fn a_snoozed_card_is_not_rung_as_overdue() {
        let store = Store::default();
        store.create(mirror_card_input(&owner(true), &bash("r1"), "s1", &store, Map::new()));
        store.cards.lock().unwrap()[0]["snoozedUntil"] = json!(99_000);
        mark_overdue("s1", "r1", 5_000, false, 0, &store);
        assert_eq!(store.changes.lock().unwrap().iter().filter(|(_, c)| *c == "overdue").count(), 0);
        assert!(store.cards.lock().unwrap()[0]["payload"].get("waitingSince").is_none());
    }

    #[test]
    fn overdue_marks_once_and_resolution_says_how() {
        let store = Store::default();
        store.create(mirror_card_input(&owner(true), &bash("r1"), "s1", &store, Map::new()));
        mark_overdue("s1", "r1", 5_000, true, 0, &store);
        mark_overdue("s1", "r1", 9_000, false, 0, &store);
        let payload = store.cards.lock().unwrap()[0]["payload"].clone();
        assert_eq!((payload["waitingSince"].as_i64(), payload["overdueRound"].as_u64(), payload["scheduledTurn"].as_bool()), (Some(5_000), Some(0), Some(true)));
        let overdue = || store.changes.lock().unwrap().iter().filter(|(_, c)| *c == "overdue").count();
        assert_eq!(overdue(), 1);
        // A later reminder (20 minutes, an hour) rings again; the same one twice does not (TS `markOverdueCard`).
        mark_overdue("s1", "r1", 5_000, true, 1, &store);
        mark_overdue("s1", "r1", 5_000, true, 1, &store);
        assert_eq!(overdue(), 2);
        assert_eq!(store.cards.lock().unwrap()[0]["payload"]["overdueRound"], 1);
        mark_overdue("s1", "r1", 5_000, true, 2, &store);
        assert_eq!(overdue(), 3);
        resolved("s1", "r1", true, "answered", Some("assistant_card"), 7, &store);
        assert_eq!(store.cards.lock().unwrap()[0]["status"], "open");
        resolved("s1", "r1", true, "answered", Some("ws"), 7, &store);
        assert_eq!(store.cards.lock().unwrap()[0]["answer"], json!({"by": "user", "channel": "chat", "at": 7, "note": "Answered in the chat", "approved": true}));

        store.create(mirror_card_input(&owner(false), &bash("r2"), "s1", &store, Map::new()));
        resolved("s1", "r2", false, "cancelled", None, 8, &store);
        assert_eq!(store.cards.lock().unwrap()[1]["answer"], json!({"by": "ppm", "channel": "chat", "at": 8, "note": "No longer waiting"}));
        store.create(mirror_card_input(&owner(false), &bash("r3"), "s1", &store, Map::new()));
        resolved("s1", "r3", false, EXPIRED_REASON, None, 9, &store);
        assert_eq!(store.cards.lock().unwrap()[2]["answer"]["note"], EXPIRED_NOTE);
        store.create(mirror_card_input(&owner(false), &bash("r4"), "s1", &store, Map::new()));
        resolved("s1", "r4", false, "answered", Some("telegram"), 9, &store);
        assert_eq!(store.cards.lock().unwrap()[3]["answer"]["note"], "Answered on Telegram");
        assert_eq!(store.cards.lock().unwrap()[3]["answer"]["channel"], "telegram");
        // A database change answered on the Waiting-on-you card says so, not "in the chat".
        store.create(mirror_card_input(&owner(false), &bash("r6"), "s1", &store, Map::new()));
        resolved("s1", "r6", true, "answered", Some("waiting"), 9, &store);
        assert_eq!(store.cards.lock().unwrap()[4]["answer"]["note"], "Answered in Waiting on you");
        // A database change withdrawn when the user wrote to the chat: PPM ended it, nobody denied it.
        store.create(mirror_card_input(&owner(false), &bash("r5"), "s1", &store, Map::new()));
        resolved("s1", "r5", false, "withdrawn", None, 10, &store);
        assert_eq!(
            store.cards.lock().unwrap()[5]["answer"],
            json!({"by": "ppm", "channel": "chat", "at": 10, "note": "Withdrawn: the user wrote to the chat while it waited, so nothing was done"})
        );
    }

    #[test]
    fn two_chats_waiting_on_the_same_request_id_keep_one_card_each() {
        let store = Store::default();
        let second = CardOwner { session_id: "s2".into(), chat: Some(("Fix the tests".into(), "codex".into())), ..owner(true) };
        // Both chats' cards are mirrored, queued then shown, though their providers numbered the request alike.
        mirror_queued(Some(&owner(true)), &bash("r1"), "s1", &store);
        mirror_queued(Some(&second), &bash("r1"), "s2", &store);
        assert!(promote_queued(&bash("r1"), "s1", &store));
        assert!(promote_queued(&bash("r1"), "s2", &store));
        assert!(!promote_queued(&bash("r1"), "s3", &store));
        // Each goes overdue and is resolved on its own.
        mark_overdue("s2", "r1", 5_000, false, 0, &store);
        resolved("s1", "r1", true, "answered", Some("ws"), 7, &store);
        let cards = store.cards.lock().unwrap().clone();
        assert_eq!(cards.len(), 2);
        assert_eq!((cards[0]["sessionId"].as_str(), cards[0]["status"].as_str(), cards[0]["payload"].get("waitingSince")), (Some("s1"), Some("resolved"), None));
        assert_eq!((cards[1]["sessionId"].as_str(), cards[1]["status"].as_str(), &cards[1]["payload"]["waitingSince"]), (Some("s2"), Some("open"), &json!(5_000)));
        resolved("s2", "r1", false, "cancelled", None, 8, &store);
        assert_eq!(store.cards.lock().unwrap()[1]["answer"]["note"], "No longer waiting");
        // An MCP sign-in card stays one per project and server, whichever chat lost the server.
        raise_mcp_sign_in(Some(&owner(true)), &["linear".into()], &store);
        raise_mcp_sign_in(Some(&second), &["linear".into()], &store);
        assert_eq!(store.cards.lock().unwrap().len(), 3);
    }

    #[test]
    fn ppm_only_and_mcp_cards_name_the_wait_and_never_repeat() {
        let store = Store::default();
        ppm_only_shown(Some(&owner(true)), "s1", "db1", "db_execute", None, &store);
        ppm_only_shown(Some(&owner(true)), "s1", "db1", "db_execute", None, &store);
        raise_mcp_sign_in(Some(&owner(false)), &["linear".into(), "slack".into()], &store);
        raise_mcp_sign_in(Some(&owner(false)), &["linear".into()], &store);
        let cards = store.cards.lock().unwrap().clone();
        assert_eq!(cards.iter().map(|c| c["title"].as_str().unwrap()).collect::<Vec<_>>(), ["A database change waits for your approval", "linear needs a sign-in", "slack needs a sign-in"]);
        assert_eq!(cards[0]["payload"]["deciding"]["incompleteReason"], PPM_ONLY_REASON);
        // A notice: a failed card PPM detected, waiting on nobody, one per server.
        assert_eq!(cards[1]["kind"], "failed");
        assert_eq!(cards[1]["payload"]["mcpServer"], "linear");
        assert_eq!(cards[1]["payload"]["detected"], true);
        assert!(cards[1]["payload"]["answerInPpm"].is_null() && cards[1]["payload"]["requestId"].is_null());
        assert_eq!(cards[1]["payload"]["mcpChats"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_second_chat_running_into_the_same_server_joins_its_notice() {
        let store = Store::default();
        raise_mcp_sign_in(Some(&owner(false)), &["linear".into()], &store);
        let other = CardOwner { session_id: "s2".into(), project_name: "web".into(), project_key: "/work/web".into(), ..owner(false) };
        raise_mcp_sign_in(Some(&other), &["linear".into()], &store);
        raise_mcp_sign_in(Some(&other), &["linear".into()], &store);
        let cards = store.cards.lock().unwrap().clone();
        assert_eq!(cards.len(), 1);
        let chats = cards[0]["payload"]["mcpChats"].as_array().unwrap();
        assert_eq!(chats.iter().map(|c| c["sessionId"].as_str().unwrap()).collect::<Vec<_>>(), ["s1", "s2"]);
        assert_eq!(chats[1]["projectPath"], "/work/web");
    }

    #[test]
    fn only_ordinary_chats_of_a_project_are_mirrored() {
        let facts = |f: fn(&mut ChatFacts)| {
            let mut x = ChatFacts { is_assistant: false, is_manager: false, extension_turn: false, design_slug: None, title: Some("  Fix\n the   build ".into()) };
            f(&mut x);
            x
        };
        let ok = ordinary_chat_owner("s1", "app", Some("/work/app"), "claude", &facts(|_| {})).unwrap();
        assert_eq!(ok, owner(true));
        assert!(ordinary_chat_owner("s1", "__assistant__", Some("/x"), "claude", &facts(|_| {})).is_none());
        assert!(ordinary_chat_owner("s1", "app", Some("/work/app"), "claude", &facts(|f| f.is_manager = true)).is_none());
        assert!(ordinary_chat_owner("s1", "app", Some("/work/app"), "claude", &facts(|f| f.extension_turn = true)).is_none());
        assert!(ordinary_chat_owner("s1", "app", None, "claude", &facts(|_| {})).is_none());
        let untitled = ordinary_chat_owner("s1", "app", Some("/work/app"), "codex", &facts(|f| f.title = None)).unwrap();
        assert_eq!(untitled.chat, Some((UNTITLED_CHAT.into(), "codex".into())));
    }
}
