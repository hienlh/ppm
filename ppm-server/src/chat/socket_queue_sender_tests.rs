//! Who sent a queued message, and what that allows. Only the person's own message is taken back into the composer to
//! edit: one PPM, another chat or the PPM Assistant sent, taken out and never sent again, would be gone with no one
//! knowing. Removing it with X still works. The sender is read from the flags the server put on the message, never from
//! its words.

use super::stop_queue_tests::{drain, turn_of};
use super::*;

fn last_queue(rx: &mut broadcast::Receiver<Value>) -> Value {
    drain(rx).into_iter().filter(|e| e["type"] == "queue_state").last().expect("a queue_state")["queue"].clone()
}

/// Asks the chat's actor for `id` back, as the socket does, and returns its answer to the asking socket.
fn take_back(turn: &mut Turn, id: &str, discard: bool) -> Value {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let reply_id = {
        let mut p = turn.preview.lock().unwrap();
        p.next_take_back += 1;
        let n = p.next_take_back;
        p.take_back_replies.insert(n, tx);
        n
    };
    let mut cmd = json!({"type": "queue_take_back", "id": id, "_replyId": reply_id});
    if discard {
        cmd["discard"] = json!(true);
    }
    turn.take_back_held(&cmd);
    rx.try_recv().expect("the asking socket gets an answer")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_entry_names_who_sent_it_from_the_servers_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-sender");
    let routes = [
        // Typed in a PPM tab; a field a browser made up changes nothing.
        ("tab", json!({"content": "typed", "_fromUserSocket": true, "from": "ai"}), "user"),
        // Typed in Telegram to the PPM Assistant.
        ("telegram", json!({"content": "from my phone", "_fromTelegram": true, "priority": "next"}), "user"),
        // send_to_session (`deliver_collab`).
        ("send-to-session", json!({"content": "report", "priority": "next", "_collabExpectedMode": "acceptEdits"}), "ai"),
        // The PPM Assistant into a manager chat, or forwarding words into a chat.
        ("assistant", json!({"content": "digest ask", "priority": "later", "_origin": "session"}), "ai"),
        // The PPM Assistant handing media to a Codex chat.
        ("assistant-media", json!({"content": "look at this", "mediaPaths": ["/x.mp4"], "priority": "later"}), "ai"),
        // PPM's own: a schedule, a note, a deferred card's outcome, a watch report, a REST or extension turn, a script.
        ("schedule", json!({"content": "every morning", "origin": "schedule"}), "ppm"),
        ("note", json!({"content": "memory is free", "priority": "later", "_systemTurn": true}), "ppm"),
        ("deferred", json!({"content": "card answered", "priority": "later", "_systemTurn": true, "_unattendedTurn": true}), "ppm"),
        ("watch", json!({"content": "build failed", "_watchTurn": true}), "ppm"),
        ("rest", json!({"content": "from a script", "_extension": "rest"}), "ppm"),
        ("script", json!({"content": "scheduled", "_traceOrigin": "scheduler"}), "ppm"),
    ];
    for (client, mut msg, _) in routes.clone() {
        msg["type"] = json!("message");
        msg["clientMessageId"] = json!(client);
        turn.enqueue(msg);
    }
    let queue = last_queue(&mut rx);
    for (client, _, from) in routes {
        let entry = queue.as_array().unwrap().iter().find(|e| e["clientMessageId"] == client).expect(client);
        assert_eq!(entry["from"], from, "{client}: {entry}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ais_queued_message_is_not_taken_back_to_edit_but_x_still_removes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-ai-edit");
    turn.enqueue(json!({"type": "message", "content": "report from the worker", "clientMessageId": "d-1", "priority": "next"}));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();

    // Edit (no `discard`), as an old tab sends it too: refused, and the message stays where it was.
    let reply = take_back(&mut turn, &id, false);
    assert!(reply.get("content").is_none(), "nothing comes back to the composer: {reply}");
    assert!(reply["error"].as_str().is_some_and(|e| e.contains("cannot be edited")), "{reply}");
    assert_eq!(turn.queue.len(), 1, "the message is still queued");
    assert!(drain(&mut rx).iter().all(|e| e["type"] != "queue_state"), "the queue did not change");

    // X: removed.
    let reply = take_back(&mut turn, &id, true);
    assert!(reply.get("error").is_none(), "{reply}");
    assert!(turn.queue.is_empty());
    assert_eq!(last_queue(&mut rx), json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_persons_own_queued_message_comes_back_to_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-user-edit");
    turn.enqueue(json!({"type": "message", "content": "my follow-up", "clientMessageId": "u-1", "_fromUserSocket": true}));
    turn.enqueue(json!({"type": "message", "content": "every morning", "clientMessageId": "s-1", "origin": "schedule"}));
    turn.enqueue(json!({"type": "message", "content": "memory is free", "clientMessageId": "n-1", "priority": "later", "_systemTurn": true}));
    let queue = last_queue(&mut rx);
    let id = |client: &str| queue.as_array().unwrap().iter().find(|e| e["clientMessageId"] == client).unwrap()["id"].as_str().unwrap().to_owned();

    // PPM's own messages (a schedule, a note): refused, and they stay.
    for client in ["s-1", "n-1"] {
        let reply = take_back(&mut turn, &id(client), false);
        assert!(reply.get("content").is_none() && reply["error"].as_str().is_some_and(|e| e.contains("cannot be edited")), "{client}: {reply}");
    }
    assert_eq!(turn.queue.len(), 3);
    // The person's own comes back to the composer.
    let reply = take_back(&mut turn, &id("u-1"), false);
    assert_eq!(reply["content"], "my follow-up", "{reply}");
    // X still removes PPM's own.
    assert!(take_back(&mut turn, &id("s-1"), true).get("error").is_none());
    assert_eq!(turn.queue.len(), 1);
}

/// X on a message another chat sent: it stops counting as unread for that chat (whose session_status said "unread"
/// forever before), and the sender is told by PPM. Edit, refused, changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x_on_an_ais_message_stops_it_counting_as_unread_for_the_sender() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-ai-removed");
    server.collab_unread.add("ql-session", "queue-ai-removed", "d-9");
    turn.enqueue(json!({"type": "message", "content": "report", "clientMessageId": "d-9", "priority": "next", "_queuedBy": "ql-session"}));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();

    take_back(&mut turn, &id, false);
    assert_eq!(server.collab_unread.count("ql-session", "queue-ai-removed", false), 1, "a refused edit changes nothing");
    take_back(&mut turn, &id, true);
    assert_eq!(server.collab_unread.count("ql-session", "queue-ai-removed", false), 0, "removed, it is not unread any more");
    assert!(!server.collab_unread.was_taken("d-9"), "and no turn took it");
}

/// The sender is a server-only mark: a browser frame that names one loses it, so a person's message never reports to
/// another chat.
#[test]
fn a_browser_frame_cannot_name_a_sender() {
    let mut frame = json!({"type": "message", "content": "hi", "_queuedBy": "ql-session"});
    strip_server_fields(&mut frame);
    assert!(frame.get("_queuedBy").is_none(), "{frame}");
    assert_eq!(frame["_fromUserSocket"], true);
}
