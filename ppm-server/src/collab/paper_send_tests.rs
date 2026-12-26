//! A paper the user signed for one message from the PPM Assistant to one chat, used through the real session tool
//! (`crate::collab::call`, as the Assistant's `send_to_session` reaches it). The case that failed on 26/12: in a turn
//! PPM opened on its own the message to a working chat was refused before the paper was looked at, and the paper's
//! book said nothing about it.
use crate::assistant::full_mode::TurnOrigin;
use crate::assistant::sessions::PROJECT;
use crate::collab::assistant_guards::UNATTENDED_MANAGERS_ONLY;
use crate::papers::{store, target, tools};
use crate::Server;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const ASSISTANT: &str = "a6930000-0000-4000-8000-000000000001";
const WORKER: &str = "23670000-0000-4000-8000-000000000002";
const OTHER: &str = "23670000-0000-4000-8000-000000000003";
const MANAGER: &str = "7f120000-0000-4000-8000-000000000004";
const THREAD: &str = "thread-23670000-codex";
const TEXT: &str = "Miu here: the limit reset ran at 12:45, nothing else is needed from you.";

struct Rig {
    _dir: tempfile::TempDir,
    s: Server,
    commands: tokio::sync::mpsc::Receiver<Value>,
}

/// A project with a working chat (Codex, with its thread id), another chat and its manager chat; the PPM Assistant's
/// chat in a turn opened by `origin`.
async fn rig(origin: TurnOrigin) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let s = crate::test_server(dir.path());
    let path = proj.to_string_lossy().into_owned();
    crate::api::db(s.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('proj',?1,0)", [&path])?;
        for id in [WORKER, OTHER, MANAGER] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'proj','Chat','2026-12-26T00:00:00Z')", [id])?;
        }
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,?2)", [WORKER, THREAD])?;
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
            rusqlite::params![path, MANAGER],
        )?;
        db.execute("INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'claude','Miu','2026-12-26T00:00:00Z')", [ASSISTANT])?;
        Ok(())
    })
    .await
    .unwrap();
    let (commands, _state) = s.chats.insert_test_handle(&s, "proj", proj, WORKER, "idle");
    s.chats.set_test_origin(PROJECT, ASSISTANT, Some(origin));
    Rig { _dir: dir, s, commands }
}

/// A paper the user signed on Telegram: the Assistant may send `text` to chat `to`, `uses` times.
fn sign(s: &Server, to: &str, text: &str, uses: i64) -> String {
    let t = target::for_paper("send_to_session", &json!({"sessionId": to, "message": text})).unwrap();
    let now = crate::notifications::now_ms();
    let p = store::NewPaper {
        target: &t, chat_id: ASSISTANT, valid_from: now, valid_until: now + HOUR, uses, reason: Some("tell the chat the reset ran"),
        proposed_by: ASSISTANT, signed_via: "telegram", request_id: None,
    };
    store::sign(&s._db_anchor.lock().unwrap(), &p, now).unwrap().unwrap().id
}

async fn present(s: &Server, paper: &str) {
    let held = tools::call(s, ASSISTANT, tools::USE, &json!({"paper": paper})).await;
    assert!(held.is_ok_and(|v| v["outcome"] == "held"), "paper_use holds it");
}

async fn send(s: &Server, to: &str, text: &str) -> Value {
    crate::collab::call(s.clone(), PROJECT.into(), ASSISTANT.into(), "send_to_session", json!({"session_id": to, "message": text})).await.unwrap()
}

fn said(out: &Value) -> String {
    out["content"][0]["text"].as_str().unwrap_or("").to_owned()
}

fn uses_left(s: &Server, id: &str) -> i64 {
    store::get(&s._db_anchor.lock().unwrap(), id).unwrap().unwrap().uses_left
}

/// The paper's book, oldest first: (event, note).
fn book(s: &Server, id: &str) -> Vec<(String, String)> {
    let mut lines: Vec<(String, String)> = store::uses(&s._db_anchor.lock().unwrap(), id, 50)
        .unwrap()
        .iter()
        .map(|u| (u["event"].as_str().unwrap_or("").to_owned(), u["note"].as_str().unwrap_or("").to_owned()))
        .collect();
    lines.reverse();
    lines
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_ppm_opened_sends_the_signed_message_to_a_working_chat_once() {
    let mut r = rig(TurnOrigin::Watch).await;
    let id = sign(&r.s, WORKER, TEXT, 1);

    // No paper presented: refused as before, and the book is untouched.
    let out = send(&r.s, WORKER, TEXT).await;
    assert_eq!((out["isError"].as_bool(), said(&out).as_str()), (Some(true), UNATTENDED_MANAGERS_ONLY));
    assert!(r.commands.try_recv().is_err(), "nothing reached the chat");
    assert_eq!(uses_left(&r.s, &id), 1);
    assert!(book(&r.s, &id).is_empty());

    present(&r.s, &id).await;
    let out = send(&r.s, WORKER, TEXT).await;
    assert_ne!(out["isError"], true, "the signed message goes: {out}");
    assert!(r.commands.try_recv().is_ok(), "the message reached the working chat");
    assert_eq!(uses_left(&r.s, &id), 0);
    let events: Vec<String> = book(&r.s, &id).into_iter().map(|(e, _)| e).collect();
    assert_eq!(events, ["presented", "spent", "done"]);

    // The one use is gone, and the hold with it: the same message again is refused as before.
    let out = send(&r.s, WORKER, TEXT).await;
    assert_eq!(said(&out), UNATTENDED_MANAGERS_ONLY);
    assert!(r.commands.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anything_but_the_signed_message_is_refused_and_the_book_says_why() {
    let mut r = rig(TurnOrigin::Watch).await;
    let id = sign(&r.s, WORKER, TEXT, 2);
    present(&r.s, &id).await;

    // One character more, or another chat: refused, nothing spent, and the book has the paper's reason and the guard's.
    let out = send(&r.s, WORKER, &format!("{TEXT}!")).await;
    assert_eq!(said(&out), UNATTENDED_MANAGERS_ONLY);
    let out = send(&r.s, OTHER, TEXT).await;
    assert_eq!(said(&out), UNATTENDED_MANAGERS_ONLY);
    assert!(r.commands.try_recv().is_err(), "nothing reached any chat");
    assert_eq!(uses_left(&r.s, &id), 2);
    let lines = book(&r.s, &id);
    let refused: Vec<&String> = lines.iter().filter(|(e, _)| e == "refused").map(|(_, n)| n).collect();
    assert!(refused.iter().any(|n| n.contains("allows only")), "the paper's own reason: {lines:?}");
    assert!(refused.iter().filter(|n| n.contains("only ask a project's manager chat")).count() >= 2, "the guard that stopped each call: {lines:?}");

    // A message that carries a secret: the secret guard stands whatever is held, and the book names no value.
    let token = format!("ghp_{}", "Xk9Lm2Qr7Tv4Wz1Bn6Hc3Jd8Fs5Gp0AyEuIo");
    let out = send(&r.s, WORKER, &format!("use {token} to push")).await;
    assert_eq!(out["isError"], true, "{out}");
    assert!(!said(&out).contains(&token));
    let lines = book(&r.s, &id);
    assert!(!format!("{lines:?}").contains(&token), "no secret in the book");
    assert_eq!(lines.last().map(|(e, _)| e.as_str()), Some("refused"));
    assert_eq!(uses_left(&r.s, &id), 2);

    // The signed message itself still goes, held all along.
    let out = send(&r.s, WORKER, TEXT).await;
    assert_ne!(out["isError"], true, "{out}");
    assert!(r.commands.try_recv().is_ok());
    assert_eq!(uses_left(&r.s, &id), 1);

    // Presented again for its second use, the same text within the hour is a duplicate: refused before any use is spent.
    present(&r.s, &id).await;
    let out = send(&r.s, WORKER, TEXT).await;
    assert!(said(&out).starts_with("Already sent"), "{out}");
    assert!(r.commands.try_recv().is_err());
    assert_eq!(uses_left(&r.s, &id), 1);
    assert!(book(&r.s, &id).last().is_some_and(|(e, n)| e == "refused" && n.starts_with("Already sent")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_named_by_its_other_id_is_the_same_chat() {
    let mut r = rig(TurnOrigin::Watch).await;
    // Signed with the id PPM gave the chat; the Assistant names it by its Codex thread id.
    let id = sign(&r.s, WORKER, TEXT, 1);
    present(&r.s, &id).await;
    let out = send(&r.s, THREAD, TEXT).await;
    assert_ne!(out["isError"], true, "{out}");
    assert!(r.commands.try_recv().is_ok());
    assert_eq!(uses_left(&r.s, &id), 0);

    // And the other way round.
    let id = sign(&r.s, THREAD, "Second note, signed under the thread id.", 1);
    present(&r.s, &id).await;
    let out = send(&r.s, WORKER, "Second note, signed under the thread id.").await;
    assert_ne!(out["isError"], true, "{out}");
    assert_eq!(uses_left(&r.s, &id), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_a_turn_the_user_opened_the_paper_stands_in_for_the_card() {
    let mut r = rig(TurnOrigin::Ws).await;
    let id = sign(&r.s, WORKER, TEXT, 1);
    present(&r.s, &id).await;
    // A card would wait up to an hour for an answer nobody gives here: the paper must answer at once.
    let out = tokio::time::timeout(std::time::Duration::from_secs(20), send(&r.s, WORKER, TEXT)).await.expect("no card waited");
    assert_ne!(out["isError"], true, "{out}");
    assert!(r.commands.try_recv().is_ok());
    assert_eq!(uses_left(&r.s, &id), 0);
    let events: Vec<String> = book(&r.s, &id).into_iter().map(|(e, _)| e).collect();
    assert_eq!(events, ["presented", "spent", "done"], "the card's road writes how the message ended too");
}

/// The mode a message to `to` would run in now, as PPM reads it when a paper is proposed and used.
fn mode_now(s: &Server, to: &str) -> String {
    let states = s.chats.chat_target_states();
    crate::papers::gate::message_target_mode(&s._db_anchor.lock().unwrap(), &states, to).unwrap().expect("a known chat")
}

/// A paper as `paper_propose` would lock it: the message, and the mode its chat runs in (`mode`).
fn sign_in_mode(s: &Server, to: &str, text: &str, mode: &str) -> String {
    let t = target::for_paper("send_to_session", &json!({"sessionId": to, "message": text, "targetMode": mode})).unwrap();
    assert_eq!(t.locked["targetMode"], mode);
    let now = crate::notifications::now_ms();
    let p = store::NewPaper {
        target: &t, chat_id: ASSISTANT, valid_from: now, valid_until: now + HOUR, uses: 1, reason: Some("tell the chat the reset ran"),
        proposed_by: ASSISTANT, signed_via: "telegram", request_id: None,
    };
    store::sign(&s._db_anchor.lock().unwrap(), &p, now).unwrap().unwrap().id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_paper_goes_only_while_the_chat_runs_in_the_mode_it_was_signed_for() {
    let mut r = rig(TurnOrigin::Watch).await;
    let mode = mode_now(&r.s, WORKER);
    let other_mode = if mode == "plan" { "default" } else { "plan" };

    // Signed while the chat ran in another mode: refused, nothing spent, and the book says which modes.
    let moved = sign_in_mode(&r.s, WORKER, TEXT, other_mode);
    present(&r.s, &moved).await;
    let out = send(&r.s, WORKER, TEXT).await;
    assert_eq!(said(&out), UNATTENDED_MANAGERS_ONLY);
    assert!(r.commands.try_recv().is_err());
    assert_eq!(uses_left(&r.s, &moved), 1);
    let lines = book(&r.s, &moved);
    assert!(lines.iter().any(|(e, n)| e == "refused" && n.contains(&format!("would now run the message in \"{mode}\"")) && n.contains(other_mode)), "{lines:?}");

    // Signed in the mode it runs in: the message goes.
    let same = sign_in_mode(&r.s, WORKER, "Second note, in the same mode.", &mode);
    present(&r.s, &same).await;
    let out = send(&r.s, WORKER, "Second note, in the same mode.").await;
    assert_ne!(out["isError"], true, "{out}");
    assert!(r.commands.try_recv().is_ok());
    assert_eq!(uses_left(&r.s, &same), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proposal_locks_the_mode_ppm_reads_never_the_one_the_ai_names() {
    let r = rig(TurnOrigin::Ws).await;
    let mode = mode_now(&r.s, WORKER);
    let lie = if mode == "bypassPermissions" { "plan" } else { "bypassPermissions" };
    let args = json!({"tool": "send_to_session", "call": {"sessionId": WORKER, "message": TEXT, "targetMode": lie},
        "validUntil": crate::notifications::now_ms() + HOUR, "reason": "tell the chat the reset ran"});
    let (t, card) = crate::papers::propose::prepare(&r.s, ASSISTANT, &args, crate::notifications::now_ms()).await.unwrap();
    assert_eq!(t.target.locked["targetMode"], mode.as_str(), "what PPM read, not what the AI said");
    assert!(card["facts"].as_array().unwrap().iter().any(|f| f["label"] == "While it runs in" && f["value"] == mode.as_str()), "{card}");
    let hash_only = json!({"tool": "send_to_session", "call": {"sessionId": WORKER, "textSha256": "a".repeat(64)},
        "validUntil": crate::notifications::now_ms() + HOUR, "reason": "x"});
    assert!(crate::papers::propose::prepare(&r.s, ASSISTANT, &hash_only, crate::notifications::now_ms()).await.unwrap_err().contains("exact `message`"), "the user reads the text, not a hash");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_id_that_could_name_two_chats_matches_neither() {
    let r = rig(TurnOrigin::Watch).await;
    // A Codex chat whose thread id is another chat's own id: that id names two chats.
    crate::api::db(r.s.clone(), move |db| {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('twin-chat','proj','Twin','2026-12-26T00:00:00Z')", [])?;
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('twin-chat',?1)", [OTHER])?;
        Ok(())
    })
    .await
    .unwrap();
    let db = r.s._db_anchor.lock().unwrap();
    assert!(crate::papers::gate::chat_aliases(&db, OTHER).unwrap().is_empty(), "two chats go by it");
    assert_eq!(crate::papers::gate::chat_aliases(&db, THREAD).unwrap(), [WORKER, THREAD]);
}

/// What `paper_propose` refuses before any card: a paper the named chat could never use.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paper_the_chat_could_never_use_is_not_offered_for_signing() {
    use crate::papers::usable::{never_usable, Holder};
    let r = rig(TurnOrigin::Ws).await;
    crate::api::db(r.s.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('elsewhere','/tmp/elsewhere-508',1)", [])?;
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('far-chat','elsewhere','Far','2026-12-26T00:00:00Z')", [])?;
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('agy-chat','proj','Agy','2026-12-26T00:00:00Z')", [])?;
        db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('agy-chat','acp-1')", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let db = r.s._db_anchor.lock().unwrap();
    let message = |to: &str| target::for_paper("send_to_session", &json!({"sessionId": to, "message": TEXT})).unwrap();
    let why = |holder: &Holder, t: &target::Target| never_usable(&db, holder, t).unwrap().unwrap_or_default();
    let assistant = Holder { chat: ASSISTANT, assistant: true, project: "" };
    let worker = Holder { chat: WORKER, assistant: false, project: "proj" };

    // A message: to a working chat it is usable; to the manager chat it never asks; to an unknown chat or itself, never sent.
    assert_eq!(why(&assistant, &message(WORKER)), "");
    assert_eq!(why(&assistant, &message("far-chat")), "", "the Assistant reaches every registered project");
    assert!(why(&assistant, &message(MANAGER)).contains("manager chat never ask"));
    assert!(why(&assistant, &message("no-such-chat")).contains("could never be sent"));
    assert_eq!(why(&worker, &message(OTHER)), "");
    assert!(why(&worker, &message("far-chat")).contains("another project"));
    assert!(why(&worker, &message(THREAD)).contains("cannot message itself"));
    assert!(target::for_paper("send_to_session", &json!({"sessionId": WORKER, "message": format!("token ghp_{}", "a".repeat(36))})).unwrap_err().contains("secret"));

    // A Settings action runs only from the Assistant.
    let reset = target::for_paper("settings_run", &json!({"action": "claude_limit_reset", "accountId": "a-1"})).unwrap();
    assert_eq!(why(&assistant, &reset), "");
    assert!(why(&worker, &reset).contains("Only a PPM Assistant chat"));

    // A shell command: an Antigravity chat never checks one against a paper; a Codex chat uses a merge only pinned.
    let merge = |extra: &str| {
        target::for_paper("shell", &json!({"command": format!("gh pr merge 412 --repo acme/usable --squash{extra}"), "base": "develop", "head": "fix/tax"})).unwrap()
    };
    let pinned = merge(" --match-head-commit 0123456789abcdef0123456789abcdef01234567");
    let agy = Holder { chat: "agy-chat", assistant: false, project: "proj" };
    assert!(why(&agy, &pinned).contains("Only a Claude or Codex chat"));
    assert!(why(&worker, &merge("")).contains("--match-head-commit"), "WORKER is a Codex chat");
    assert_eq!(why(&worker, &pinned), "");
    assert_eq!(why(&Holder { chat: OTHER, assistant: false, project: "proj" }, &merge("")), "", "a Claude chat: PPM pins it");
}
