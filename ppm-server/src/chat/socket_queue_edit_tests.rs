//! Editing the person's own queued message in place. The message stays in the queue, marked `editing`, while it is
//! edited: nothing delivers it, and messages behind it go on. Sending the edit replaces it in one step, so the chat
//! never reads both the old and the new text. Cancel puts it back to waiting; 15 minutes with the edit open pause it,
//! as a Stop does; the editing tab going away gives nothing up.

use super::stop_queue_tests::{drain, turn_of};
use super::*;

fn last_queue(rx: &mut broadcast::Receiver<Value>) -> Value {
    drain(rx).into_iter().filter(|e| e["type"] == "queue_state").last().expect("a queue_state")["queue"].clone()
}

/// A command as the socket hands it to the chat's actor, and the answer the asking socket gets (if it waits for one).
fn command(turn: &mut Turn, mut cmd: Value) -> Option<Value> {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let reply_id = {
        let mut p = turn.preview.lock().unwrap();
        p.next_take_back += 1;
        let n = p.next_take_back;
        p.take_back_replies.insert(n, tx);
        n
    };
    cmd["_replyId"] = json!(reply_id);
    assert!(turn.queue_edit(&cmd), "the actor handles {cmd}");
    rx.try_recv().ok()
}

fn mine(content: &str, client: &str) -> Value {
    json!({"type": "message", "content": content, "clientMessageId": client, "_fromUserSocket": true})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_keeps_the_message_in_place_and_holds_only_it() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-hold");
    turn.enqueue(mine("first draft", "u-1"));
    turn.enqueue(mine("second", "u-2"));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();

    let reply = command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"})).expect("an answer");
    assert_eq!((reply["type"].as_str(), reply["content"].as_str()), (Some("queue_edit_started"), Some("first draft")), "{reply}");
    let queue = last_queue(&mut rx);
    assert_eq!(queue.as_array().unwrap().len(), 2, "it stays in the queue: {queue}");
    assert_eq!((queue[0]["id"].as_str(), queue[0]["editing"].as_bool()), (Some(id.as_str()), Some(true)), "{queue}");

    // A turn's end sends what is not being edited, and holds the one that is.
    let out = turn.take_queued_batch().expect("the message behind it goes on");
    assert_eq!(out["content"], "second");
    assert!(turn.take_queued_batch().is_none(), "the one being edited is held");
    assert!(!turn.queue_ready());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sending_the_edit_replaces_the_message_in_one_step() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-replace");
    turn.enqueue(mine("first draft", "u-1"));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"}));

    let mut edited = mine("the edited text", "u-1b");
    edited["replacesQueued"] = json!(id);
    turn.enqueue(edited);
    let queue = last_queue(&mut rx);
    assert_eq!(queue.as_array().unwrap().len(), 1, "replaced, not added: {queue}");
    assert_eq!(queue[0]["content"], "the edited text", "in its place: {queue}");
    // A new id: a Claude CLI was told to cancel the old one, so the edit goes back in under a name it has not seen.
    assert_ne!(queue[0]["id"].as_str(), Some(id.as_str()), "{queue}");
    assert!(queue[0].get("editing").is_none(), "{queue}");
    let out = turn.take_queued_batch().expect("the edited message goes out");
    assert_eq!(out["content"], "the edited text");
    assert!(out.get("replacesQueued").is_none(), "the provider never sees the edit mark: {out}");
    assert!(turn.take_queued_batch().is_none(), "and only it: the old text is gone");
}

/// An edit whose message is no longer held for it (sent, removed, or given up while this tab was offline) is refused,
/// not added: the tab gets its text back and says so, and only a Send the banner already announced as a new message
/// adds one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_whose_message_is_no_longer_held_is_refused_with_its_text_back() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-gone");
    turn.enqueue(mine("waiting", "u-1"));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    let mut late = mine("late edit", "u-2");
    late["replacesQueued"] = json!(id);
    turn.enqueue(late);
    let mut gone = mine("for a message already read", "u-3");
    gone["replacesQueued"] = json!("no-such-entry");
    turn.enqueue(gone);
    let events = drain(&mut rx);
    let rejected: Vec<_> = events.iter().filter(|e| e["type"] == "message_rejected").collect();
    assert_eq!(rejected.len(), 2, "{events:?}");
    assert_eq!((rejected[0]["clientMessageId"].as_str(), rejected[0]["content"].as_str()), (Some("u-2"), Some("late edit")));
    assert_eq!(rejected[1]["clientMessageId"], "u-3");
    assert!(rejected[0]["message"].as_str().is_some_and(|m| m.contains("not sent")), "{}", rejected[0]);
    assert_eq!(turn.queue.len(), 1, "nothing added");
    assert_eq!(turn.queue[0].1["content"], "waiting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_puts_it_back_the_tab_leaving_holds_and_the_time_limit_pauses() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-release");
    turn.enqueue(mine("a", "u-1"));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    let editing = |turn: &Turn| turn.queue[0].1["editing"] == true;

    // Cancel.
    command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"}));
    command(&mut turn, json!({"type": "queue_edit_cancel", "id": id}));
    assert!(!editing(&turn) && turn.queue_ready());

    // The editing tab's socket closing (a reload, a phone dropping it) gives nothing up: the message stays held, between
    // turns too, until Send, a Cancel from any of the person's tabs, or the time limit.
    command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"}));
    command(&mut turn, json!({"type": "queue_edit_release", "editor": "tab-1"}));
    assert!(editing(&turn) && !turn.queue_ready(), "still held for the edit");
    assert!(turn.take_queued_batch().is_none(), "a turn's end does not send it");

    // The tab comes back (a new socket) and takes the edit up again: the same edit, with its first deadline.
    let token = turn.queue[0].0["_editToken"].clone();
    command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1-again"}));
    assert_eq!(turn.queue[0].0["_editToken"], token, "the time limit still counts from the first Edit");

    // Another device's Cancel ends it.
    command(&mut turn, json!({"type": "queue_edit_cancel", "id": id}));
    assert!(!editing(&turn) && turn.queue_ready());

    // The time limit releases only the edit it was set for.
    command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"}));
    command(&mut turn, json!({"type": "queue_edit_release", "id": id, "token": "an-older-edit"}));
    assert!(editing(&turn), "an older edit's timer does not end this one");
    let token = turn.queue[0].0["_editToken"].clone();
    command(&mut turn, json!({"type": "queue_edit_release", "id": id, "token": token}));
    // Past the limit the original does not go out, between turns included: it waits paused, as after a Stop, for the
    // person to resume, edit or remove it.
    assert!(!editing(&turn), "the edit is over");
    assert_eq!(turn.queue[0].1["paused"], true);
    assert!(!turn.queue_ready() && turn.take_queued_batch().is_none(), "never sent by itself");
    let shown = last_queue(&mut rx);
    assert!(shown[0].get("editing").is_none() && shown[0]["paused"] == true, "every device shows it paused: {shown}");
}

/// A stale edit is refused before anything accepts it: no `message_accepted`, no receipt, nothing relayed or queued,
/// and the tab gets its text back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_edit_is_refused_before_it_is_accepted() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-accept");
    turn.enqueue(mine("waiting", "u-1"));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    let mut stale = mine("an edit of a message no longer held", "u-2");
    stale["replacesQueued"] = json!(id);
    assert!(!turn.accept_queued(&stale).await.unwrap(), "refused");
    let events = drain(&mut rx);
    assert!(events.iter().all(|e| e["type"] != "message_accepted"), "never accepted: {events:?}");
    let rejected = events.iter().find(|e| e["type"] == "message_rejected").expect("a rejection");
    assert_eq!((rejected["clientMessageId"].as_str(), rejected["content"].as_str()), (Some("u-2"), Some("an edit of a message no longer held")));
    assert_eq!(turn.queue.len(), 1);

    // Held for the edit, the same message is accepted and replaces it.
    command(&mut turn, json!({"type": "queue_edit_start", "id": id}));
    let mut held = mine("the edit", "u-3");
    held["replacesQueued"] = json!(id);
    assert!(turn.accept_queued(&held).await.unwrap(), "accepted");
    turn.enqueue(held);
    assert_eq!(turn.queue.len(), 1);
    assert_eq!(turn.queue[0].1["content"], "the edit");
}

/// A start the asking tab stopped waiting for (its 10 s ran out) never marks the message: no tab would hold that edit,
/// and the message would wait unseen for the time limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_start_no_tab_waits_for_any_more_holds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-gave-up");
    turn.enqueue(mine("a", "u-1"));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    assert!(turn.queue_edit(&json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1", "_replyId": 999_999})));
    assert!(turn.queue[0].1.get("editing").is_none(), "{}", turn.queue[0].1);
    assert!(turn.queue_ready());
}

/// Images that have no marker line (a photo sent from Telegram) cannot be deleted from the composer, so they always
/// stay with the edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_keeps_images_that_have_no_marker_line() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-photo");
    turn.enqueue(json!({"type": "message", "content": "what is this?", "clientMessageId": "t-1", "_fromTelegram": true,
        "images": [{"data": "PHOTO", "mediaType": "image/jpeg"}]}));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"}));
    let mut edited = mine("what is this plant?", "t-1b");
    edited["replacesQueued"] = json!(id);
    turn.enqueue(edited);
    let out = turn.take_queued_batch().expect("the edited message goes out");
    assert_eq!(out["images"], json!([{"data": "PHOTO", "mediaType": "image/jpeg"}]), "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_persons_own_message_can_be_edited_and_a_read_one_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-refused");
    turn.enqueue(json!({"type": "message", "content": "report", "clientMessageId": "d-1", "priority": "next"}));
    let id = last_queue(&mut rx)[0]["id"].as_str().unwrap().to_owned();
    let reply = command(&mut turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"})).unwrap();
    assert!(reply.get("content").is_none() && reply["error"].as_str().is_some_and(|e| e.contains("cannot be edited")), "{reply}");
    assert!(turn.queue[0].1.get("editing").is_none());
    let reply = command(&mut turn, json!({"type": "queue_edit_start", "id": "gone", "_editor": "tab-1"})).unwrap();
    assert_eq!(reply["error"], "The AI has already started reading it");
}

/// The marks of an edit are the server's: a browser frame cannot claim to be another tab's edit or a timer's release.
#[test]
fn a_browser_frame_cannot_carry_an_edit_s_server_marks() {
    let mut frame = json!({"type": "queue_edit_start", "id": "q", "_editor": "someone-else", "_editToken": 3});
    strip_server_fields(&mut frame);
    assert!(frame.get("_editor").is_none() && frame.get("_editToken").is_none(), "{frame}");
}

/// The images of a message edited in place stay with it: the composer gets only the text, whose marker lines name
/// them, so the edit keeps each original image whose line is still in the text, after any image the edit adds itself
/// (its marker comes first in the text). A line the person deleted drops its image. The markers are the text's own and
/// are never added again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_keeps_the_original_images_while_their_lines_stay() {
    const A: &str = "[Attached image (contents included in this message): /up/a.png]";
    const B: &str = "[Attached image (contents included in this message): /up/b.png]";
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().join("home"));
    let (mut turn, mut rx) = turn_of(&server, tmp.path(), "queue-edit-images");
    let original = |client: &str| json!({"type": "message", "content": format!("{A}\n\nlook at this"), "clientMessageId": client, "_fromUserSocket": true,
        "images": [{"data": "AAAA", "mediaType": "image/png"}], "imagePaths": ["/up/a.png"]});
    let replace = |turn: &mut Turn, rx: &mut broadcast::Receiver<Value>, edited: Value| -> Value {
        let id = last_queue(rx).as_array().unwrap().last().unwrap()["id"].as_str().unwrap().to_owned();
        command(turn, json!({"type": "queue_edit_start", "id": id, "_editor": "tab-1"}));
        let mut edited = edited;
        edited["replacesQueued"] = json!(id);
        turn.enqueue(edited);
        assert_eq!(last_queue(rx).as_array().unwrap().len(), 1);
        turn.take_queued_batch().expect("the edited message goes out")
    };

    // The line stays: the image stays, once.
    turn.enqueue(original("u-1"));
    let out = replace(&mut turn, &mut rx, mine(&format!("{A}\n\nlook at this closely"), "u-1b"));
    assert_eq!(out["images"], json!([{"data": "AAAA", "mediaType": "image/png"}]), "{out}");
    assert_eq!(out["imagePaths"], json!(["/up/a.png"]));
    assert_eq!(out["content"].as_str().unwrap().matches(A).count(), 1, "the marker is not doubled: {out}");

    // The line is gone: so is the image.
    turn.enqueue(original("u-2"));
    let out = replace(&mut turn, &mut rx, mine("just the text now", "u-2b"));
    assert!(out["images"].as_array().map_or(true, Vec::is_empty), "{out}");
    assert!(out["imagePaths"].as_array().map_or(true, Vec::is_empty), "{out}");

    // An image added in the edit goes first, as its marker does; the original one follows.
    turn.enqueue(original("u-3"));
    let mut edited = mine(&format!("{B}\n\n{A}\n\nlook at both"), "u-3b");
    edited["images"] = json!([{"data": "BBBB", "mediaType": "image/png"}]);
    edited["imagePaths"] = json!(["/up/b.png"]);
    let out = replace(&mut turn, &mut rx, edited);
    assert_eq!(out["images"], json!([{"data": "BBBB", "mediaType": "image/png"}, {"data": "AAAA", "mediaType": "image/png"}]), "{out}");
    assert_eq!(out["imagePaths"], json!(["/up/b.png", "/up/a.png"]));
}
