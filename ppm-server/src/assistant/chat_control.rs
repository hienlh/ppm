use super::{
    forward_blocks,
    telegram::{
        ports::*,
        voice_card::{encode_voice_part, VoicePart},
    },
};
use crate::{chat::socket, Server};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock};

struct Control(Server);

pub fn install(server: Server) {
    super::telegram::ports::install(Ports {
        control: Arc::new(Control(server)),
        lifecycle: tokio::sync::broadcast::channel(512).0,
    });
}

fn forwarded_content(request: &DeliverWords, uploads: &std::path::Path) -> Result<String, String> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)typed by the user, forwarded word for word by ppm").unwrap()
    });
    static MARKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^([^\S\r\n]*)\[(Attached (?:image|file)|Voice message)").unwrap()
    });
    if request.text.trim().is_empty() && request.images.is_empty() && request.files.is_empty() {
        return Err("The message is empty".into());
    }
    if request.files.iter().any(|f| !super::telegram::documents::is_stored_telegram_file_path(&f.path, uploads)) {
        return Err("A file is not one PPM saved".into());
    }
    let safe = crate::schedules::neutralize_ppm_tags(&request.text);
    let safe = HEADER.replace_all(&safe, "(quoted, not from PPM) $0");
    let mut words = MARKER.replace_all(&safe, "${1}\u{200b}[$2").into_owned();
    if words.trim_start().starts_with('/') {
        words.insert(0, '\u{200b}');
    }
    if let Some(voice) = &request.voice {
        let path = voice["path"].as_str().unwrap_or("");
        if words.trim().is_empty() || !super::card_actions::is_stored_voice_path(path) {
            return Err("The voice message is not one PPM stored".into());
        }
        words = encode_voice_part(&VoicePart {
            path: path.into(),
            duration_sec: voice["durationSec"].as_f64().unwrap_or_default(),
            transcript: words,
        });
    }
    let mut blocks: Vec<String> = request
        .images
        .iter()
        .map(|i| {
            format!(
                "[Attached image (contents included in this message): {}]",
                i.path.display()
            )
        })
        .collect();
    // Files after the images: the display reads inline-image markers first, then one file marker.
    if !request.files.is_empty() {
        blocks.push(super::telegram::documents::sent_file_marker(&request.files));
        blocks.push(super::telegram::documents::sent_files_note(&request.files));
    }
    blocks.push(words);
    forward_blocks::encode_forwarded_with_tasks(
        &blocks.join("\n\n"),
        &request.user_words,
        request.card_context.as_ref(),
        &request.task_refs,
    )
    .map_err(str::to_owned)
}

impl ChatControl for Control {
    fn send_wake(&self, request: WakeSend) -> BoxFut<Result<String, WakeError>> {
        let server = self.0.clone();
        Box::pin(async move {
            // News can wait for quiet hours or the hourly cap: each time PPM wrote says how old it is when read (ppm/404).
            let context = super::wake_context::render(&request.watch_events, &request.wake_news)
                .map(|text| super::age_text::with_ages(&text, jiff::Timestamp::now().as_millisecond()))
                .ok_or_else(|| WakeError::Other("No wake notices".into()))?;
            let chat = socket::open_assistant(server.clone(), request.session_id.clone(), &request.provider_id)
                .await.map_err(|e| WakeError::Other(e.1))?;
            // Messages from manager chats ride the opening message in a block only the server writes, so the chat shows
            // one line per message (`ai_messages::block`); the context entry says what they are.
            let content = format!("{}{}", request.opener, crate::ai_messages::block::encode(&request.wake_news));
            chat.submit_wake(json!({
                "type":"message", "clientMessageId":uuid::Uuid::new_v4().to_string(),
                "content":content, "_watchTurn":true, "_wakeContext":context
            })).await?;
            Ok(server.chats.assistant_canonical(&request.session_id))
        })
    }
    fn turn_origin(&self, session_id: &str) -> Option<String> {
        self.0
            .chats
            .any_turn_origin(session_id)
            .map(|origin| origin.channel().to_owned())
    }
    fn live_state(&self,session_id:&str)->Option<Live>{
        self.0.chats.session_live(session_id)
    }
    fn send_user_message(&self, request: SendRequest) -> BoxFut<Result<Delivery, String>> {
        let server = self.0.clone();
        Box::pin(async move {
            let images: Vec<_> = request
                .images
                .iter()
                .map(|i| json!({"data":i.data,"mediaType":i.media_type}))
                .collect();
            let chat =
                socket::open_assistant(server.clone(), request.session_id.clone(), &request.provider_id)
                    .await
                    .map_err(|e| e.1)?;
            let target_canon = server.chats.assistant_canonical(&request.session_id);
            let tagged = if request.origin == "telegram" {
                crate::schedules::neutralize_ppm_tags(&request.text)
            } else {
                request.text
            };
            let hints = if request.origin == "telegram" && crate::speech::voice_hints::own_voice_part(&tagged).is_some() {
                crate::speech::voice_hints::voice_hints_for_message(&server, &tagged, "__assistant__", "telegram").await
            } else {
                None
            };
            let mut base = if request.origin == "telegram" {
                super::report_tools::neutralize_block_markers(&tagged)
            } else {
                tagged
            };
            if let Some(ref hints) = hints {
                if let Ok(encoded) = crate::speech::voice_hints::encode_voice_hints(&base, Some(hints)) {
                    base = encoded;
                }
            }
            let content = match request.reply_to {
                Some(mut reply) => {
                    if request.origin != "telegram" {
                        return Err("Only a Telegram message carries a reply reference.".into());
                    }
                    let reply_canon = server.chats.assistant_canonical(&reply.session_id);
                    let valid_id = |s: &str| !s.is_empty() && s.encode_utf16().count() <= 512;
                    if reply_canon != target_canon
                        || reply.provider_id != request.provider_id
                        || !valid_id(&reply.session_id)
                        || !valid_id(&reply.provider_id)
                        || !valid_id(&reply.message_id)
                        || reply.sdk_uuid.as_deref().is_some_and(|s| !valid_id(s))
                        || !matches!(reply.role.as_str(), "user" | "assistant")
                        || reply.timestamp.len() > 64
                        || reply.timestamp.parse::<jiff::Timestamp>().is_err()
                        || reply.quote.trim().is_empty()
                        || reply.quote.chars().count() > 12_000
                    {
                        return Err("Invalid reply reference for this session.".into());
                    }
                    reply.session_id = target_canon;
                    super::provenance::encode_reply(&base, &reply)
                }
                None => base,
            };
            // Granted before the send so a Read early in the turn finds it; taken back if the send fails.
            let grant_to = server.chats.assistant_canonical(&request.session_id);
            let uploads = super::telegram::documents::uploads_dir(&server.home);
            if !request.files.is_empty() {
                server.sent_file_grants.grant(&grant_to, &request.files, &uploads);
            }
            let mut message = json!({
                "type": "message",
                "clientMessageId": uuid::Uuid::new_v4().to_string(),
                "content": content,
                "images": images,
                "priority": "next",
                "_fromTelegram": request.origin == "telegram",
            });
            // What the bot last sent in that Telegram chat: a context entry of this turn, not part of the message.
            if let Some(recent) = request.recent_context.filter(|r| request.origin == "telegram" && !r.trim().is_empty()) {
                message["_telegramRecent"] = Value::String(recent);
            }
            let queued = chat
                .submit(message)
                .map_err(|e| {
                    if !request.files.is_empty() {
                        server.sent_file_grants.revoke(&grant_to, &request.files);
                    }
                    e.to_string()
                })?;
            Ok(if queued {
                Delivery::Queued
            } else {
                Delivery::Started
            })
        })
    }
    fn cancel_turn(&self, id: &str, by: &'static str) -> BoxFut<bool> {
        let cancelled = self.0.chats.cancel_session_by(id, by);
        Box::pin(async move { cancelled })
    }
    fn is_running(&self, id: &str) -> bool {
        self.0.chats.session_live(id).is_some_and(|c| c.running)
    }
    fn user_wrote(&self, session_id: &str) {
        let canonical = self.0.chats.canonical_of(session_id);
        self.0.collab_send_guards.user_wrote(&self.0, &[session_id, &canonical]);
        crate::tasks::wake_budget::on_user_wrote(&self.0, &[session_id, &canonical]);
    }
    fn answer_approval(
        &self,
        session_id: &str,
        request_id: &str,
        answer: &Value,
        by: &'static str,
    ) -> BoxFut<Option<String>> {
        let server = self.0.clone();
        let session_id = session_id.to_owned();
        let request_id = request_id.to_owned();
        let answer = answer.clone();
        Box::pin(async move {
            answer_approval_on_server(&server, &session_id, &request_id, &answer, by).await
        })
    }
    fn deliver_user_words(&self, request: DeliverWords) -> BoxFut<Result<Delivered, String>> {
        let server = self.0.clone();
        Box::pin(async move {
            let content = forwarded_content(&request, &super::telegram::documents::uploads_dir(&server.home))?;
            let (name, path, session, provider) = (
                request.project_name.clone(),
                request.project_path.clone(),
                request.target_session_id.clone(),
                request.provider_id.clone(),
            );
            crate::api::db(server.clone(), move |db| {
                if crate::api::project_path(db, &name)? != path {
                    return Err(crate::api::bad("Project path changed"));
                }
                // A chat that PPM holds no row for has no recorded provider; it is taken as Claude's, as before.
                let recorded = crate::basic::sessions::chat_provider(db, &session).unwrap_or("claude");
                if provider != recorded {
                    return Err(crate::api::bad("Session provider changed"));
                }
                Ok(())
            })
            .await
            .map_err(|e| e.1)?;
            let chat = socket::open_for_delivery_provider(
                server.clone(),
                request.project_name,
                request.target_session_id.clone(),
                &request.provider_id,
            )
            .await
            .map_err(|e| e.1)?;
            let images: Vec<Value> = request
                .images
                .iter()
                .map(|i| json!({"data":i.data,"mediaType":i.media_type}))
                .collect();
            let delivered = chat
                .submit_user_words(
                    json!({
                        "type": "message",
                        "clientMessageId": request.client_message_id,
                        "content": content,
                        "images": images,
                        "priority": "next",
                        "_origin": "session",
                        "_supersedeApproval": request.supersede,
                    }),
                    request.supersede,
                )
                .map_err(|e| e.to_string())?;
            // Words the user typed for this chat (today the one door is their Telegram words about a task,
            // `telegram::task_message`, which carry no card) withdraw a card of PPM's own it waits on (nothing done; the
            // chat asks again if it must), or they would sit unread until that card was answered. Words that answer that
            // card already settled it. The user's answer to another card (an OK, a choice, a reply typed on it) is not
            // words for this chat: it waits behind the card like any message, so pressing a card elsewhere never takes
            // this one away (told apart by the card it came from, never by its text).
            if !request.supersede && typed_for_the_chat(&request.user_words) {
                let canonical = server.chats.canonical_of(&request.target_session_id);
                server.card_withdrawals.withdraw_for_message(
                    &server,
                    &[&canonical, &request.target_session_id],
                    crate::chat::card_withdrawal::By::User,
                    false,
                );
            }
            Ok(Delivered {
                session_id: request.target_session_id,
                client_message_id: request.client_message_id,
                delivered: delivered.into(),
            })
        })
    }
}

/// Words the user typed for the chat itself, not their answer to a card (an OK, a choice, a reply on a card) forwarded
/// into it: only those withdraw a card of PPM's own the chat waits on.
fn typed_for_the_chat(words: &forward_blocks::UserWords) -> bool {
    words.card_id.is_none() && !words.ok && words.choice.is_none() && words.choices.is_empty()
}

/// Shared approval-answer path for both HTTP (`POST /api/assistant/cards/:id/answer`) and Telegram:
/// applies TS guards (`ppm_ui`, vault, db_execute, incomplete `deciding_input`), handles in-process
/// collab/assistant brokers synchronously, and awaits actor write acknowledgement for live provider
/// approvals (`"answered"`, definitive `"stale"`, or delivery `"failed"`).
pub(crate) async fn answer_approval_on_server(
    server: &Server,
    session_id: &str,
    request_id: &str,
    answer: &Value,
    by: &'static str,
) -> Option<String> {
    if by == "ppm_ui" || request_id.is_empty() {
        return Some("stale".into());
    }
    let approved = answer["approved"] == true;
    // A chat's deferred script schedule, pressed away from PPM: only when the user chose to allow script schedules from
    // Telegram (`full_mode_options::TELEGRAM_SCRIPTS`); it is answered as in PPM, and the chat is told.
    if crate::collab::deferred::is_deferred_id(request_id) {
        if !super::full_mode_options::on_now(server, super::full_mode_options::TELEGRAM_SCRIPTS).await
            || !crate::collab::deferred_live::may_answer_away(server, session_id, request_id, approved)
        {
            return Some("stale".into());
        }
        let body = json!({"answer": if approved { "allow_once" } else { "deny" }});
        return Some(if crate::collab::deferred_live::answer(server, request_id, &body).await.is_ok() { "answered" } else { "stale" }.into());
    }
    // Vault and db_execute cards always require typing a password into PPM.
    if server.vault.broker.has(request_id) || server.db_approvals.has(request_id) {
        return Some("stale".into());
    }
    if let Some((canonical, card)) = server.chats.find_pending_card(session_id, request_id) {
        if let Some(card) = &card {
            if matches!(card["tool"].as_str(), Some("ppm:vault" | "ppm:db_execute")) {
                return Some("stale".into());
            }
            // Mirrors TS `chat.ts:3111`: away from PPM's own chat, an incomplete approval card may be
            // denied but never allowed.
            if approved
                && card["questions"].is_null()
                && card["tool"].is_string()
                && !super::telegram::deciding_input::deciding_input(card).complete
            {
                return Some("stale".into());
            }
        }
        // Main's rule (`settle_from_server`): a `reviewInPpm` card (a script schedule) is allowed only in PPM itself.
        if server.assistant_approvals.has(request_id) {
            let settled = server.assistant_approvals.settle_from_server(&canonical, request_id, approved, by)
                || (canonical != session_id
                    && server.assistant_approvals.settle_from_server(session_id, request_id, approved, by));
            return Some(if settled { "answered" } else { "stale" }.into());
        }
        return server.chats.answer_approval(server, session_id, request_id, answer, by).await;
    }
    let canonical = server.chats.canonical_of(session_id);
    if server.assistant_approvals.settle_from_server(session_id, request_id, approved, by)
        || (canonical != session_id && server.assistant_approvals.settle_from_server(&canonical, request_id, approved, by))
    {
        return Some("answered".into());
    }
    Some("stale".into())
}

#[cfg(test)]
mod card_withdrawal_tests {
    use super::*;

    fn words(target: &str, path: &str, supersede: bool) -> DeliverWords {
        DeliverWords {
            target_session_id: target.into(),
            provider_id: "claude".into(),
            project_name: "proj".into(),
            project_path: path.into(),
            text: "Wait, use the other table".into(),
            images: Vec::new(),
            voice: None,
            files: Vec::new(),
            user_words: forward_blocks::UserWords {
                card_id: None,
                channel: "telegram".into(),
                at_ms: 0,
                draft_sha256: None,
                draft_to: None,
                ok: false,
                choice: None,
                choices: Vec::new(),
            },
            card_context: None,
            task_refs: Vec::new(),
            supersede,
            client_message_id: format!("card-{}", uuid::Uuid::new_v4()),
        }
    }

    /// The user's answer to ANOTHER card, forwarded into the chat, never withdraws the card the chat waits on: it waits
    /// behind it. Real case (QL Nxsys, 23/12 10:48:48 UK): a database change card opened, the user pressed OK on an
    /// unrelated card two seconds later, and the database card was withdrawn. Words the user typed for the chat itself
    /// (today only their Telegram words about a task, which carry no card) still withdraw it; words that answer it leave it to the answer.
    #[tokio::test]
    async fn a_card_answer_forwarded_into_the_chat_waits_behind_its_ppm_card_and_typed_words_withdraw_it() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let s = crate::test_server(dir.path());
        let target = "cccccccc-0000-4000-8000-000000000444";
        let path = proj.to_string_lossy().into_owned();
        let p = path.clone();
        crate::api::db(s.clone(), move |db| {
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj',?1,0)", [&p])?;
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','Chat','2026-12-23T00:00:00Z')", [target])?;
            Ok(())
        })
        .await
        .unwrap();
        let _chat = s.chats.insert_test_handle(&s, "proj", proj.clone(), target, "thinking");
        let control = Control(s.clone());
        let card_answer = |ok: bool, choice: Option<(&str, &str)>, choices: Vec<(&str, &str)>| {
            let mut w = words(target, &path, false);
            w.text = "OK".into();
            // An unrelated decision card's id (a card id is a UUID, or the forward refuses the words).
            w.user_words.card_id = Some("a1b2c3d4-0000-4000-8000-000000000444".into());
            w.user_words.ok = ok;
            w.user_words.choice = choice.map(|(a, b)| (a.to_owned(), b.to_owned()));
            w.user_words.choices = choices.into_iter().map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
            w
        };

        // An OK, a choice, a multi-choice and a typed reply, each on a card other than the one the chat waits on.
        let mut rx = s.db_approvals.register_for_test("8b87d736", target, json!({"sql": "UPDATE payroll SET x=1"}));
        for (what, w) in [
            ("ok", card_answer(true, None, Vec::new())),
            ("choice", card_answer(false, Some(("a", "Ship tonight")), Vec::new())),
            ("choices", card_answer(false, None, vec![("a", "One"), ("b", "Two")])),
            ("reply on a card", card_answer(false, None, Vec::new())),
        ] {
            control.deliver_user_words(w).await.unwrap();
            assert!(s.db_approvals.has("8b87d736"), "{what}: the card the chat waits on stays");
            assert!(rx.try_recv().is_err(), "{what}: its call is still waiting");
        }

        // Words the user typed on Telegram about a task (`task_message.rs`: no card) withdraw it.
        control.deliver_user_words(words(target, &path, false)).await.unwrap();
        assert!(!s.db_approvals.has("8b87d736"), "the user's own words withdraw it");
        let told = format!("{:?}", rx.try_recv().unwrap());
        assert!(told.contains("The user wrote to this chat"), "{told}");
        // Every time, however often the same request was withdrawn before.
        for round in 0..3 {
            let mut rx = s.db_approvals.register_for_test("db-y", target, json!({"sql": "UPDATE payroll SET x=1"}));
            control.deliver_user_words(words(target, &path, false)).await.unwrap();
            assert!(!s.db_approvals.has("db-y") && rx.try_recv().is_ok(), "round {round}");
        }

        // Words that answer the card leave the withdrawal to the answer.
        let _rx = s.db_approvals.register_for_test("db-z", target, json!({"sql": "DELETE FROM u"}));
        let _ = control.deliver_user_words(words(target, &path, true)).await;
        assert!(s.db_approvals.has("db-z"), "superseding words never withdraw");
    }
}
