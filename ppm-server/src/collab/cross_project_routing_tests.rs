//! Messages that belong to another project reach that project's manager chat by PPM's own routing, not because an AI
//! remembered to pass them on.
//!
//! The case these tests rebuild (25/12/2026, 01:05 UK): the PPM Assistant asked the nxsys manager to watch a Slack DM
//! for a reply about a ppm task (ppm/396). The nxsys Slack watch chat, which reads Nxsys's Slack as a whole, saw the
//! reply and told its own manager, the only chat it could reach. The nxsys manager wrote "Việc này thuộc chat quản lý dự
//! án PPM, không phải Nxsys, nên em không làm gì" and ended its turn: nothing reached the ppm manager until the user
//! noticed 18 minutes later.
//!
//! What must hold:
//! - A message whose `about.task` names another project's task (or whose `for_project` names another project), sent up
//!   to the sender's own manager or to no chat, goes to that project's manager chat.
//! - A turn opened by another project's message carries that project: what the chat hands down and what comes back up
//!   from there reaches that project's manager with no chat naming it.
//! - A manager's turn that another chat opened, that sent nothing, is passed on by PPM to another project's manager only
//!   when the message that opened it named that project itself (`forProject`, `about.task`) and its last words name it
//!   too. Never because the words alone name a project (ppm/536: "nhường máy cho Pex" sent three answers to Pex), nor
//!   when the turn sent something. When another project's manager asked about a third project's task, the answer goes
//!   back to the manager that asked, under the pair's loop guard.
//! - A manager passes on a message that is not its project's (`message_manager` with `forward`); what it passes on
//!   stays another AI's words, with who wrote it.
//! - A message PPM could not take to the project it belongs to (no manager chat there, a forward back to the project it
//!   came from) goes to the PPM Assistant, so the user hears of it.
use super::turn_routing::{self, TRACKER};
use crate::{
    ai_messages::store,
    assistant::telegram::ports::{Lifecycle, Outcome},
};
use serde_json::{json, Value};
use tokio::sync::mpsc::Receiver;

/// What the watch chat found (the words are made up; the shape is the real one).
const THANG_REPLY: &str = "Thang replied in the DM at 01:00 UK: last commit on rust-rewrite is pushed, two files still in progress.";
/// The nxsys manager's last words at 01:05 UK, as it wrote them.
const NOT_OURS: &str = "Việc này thuộc chat quản lý dự án PPM, không phải Nxsys, nên em không làm gì";

struct World {
    s: crate::Server,
    _dir: tempfile::TempDir,
    mgr_nx: String,
    slack: String,
    mgr_ppm: String,
    ppm_chat: String,
    mgr_pex: String,
    nx_in: Receiver<Value>,
    slack_in: Receiver<Value>,
    ppm_in: Receiver<Value>,
    pex_in: Receiver<Value>,
}

/// Three projects: nxsys (its manager and its Slack watch chat), ppm (a worker chat, and its manager chat when
/// `ppm_has_manager`) and pex (its manager chat). Managers may message each other (`ai_messaging_level = managers`, as on the user's machine).
/// Every world has chat ids of its own: the turn tracker is shared by the whole process.
async fn world(ppm_has_manager: bool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let (nx, pp, px) = (dir.path().join("nxsys"), dir.path().join("ppm"), dir.path().join("pex"));
    for d in [&nx, &pp, &px] {
        std::fs::create_dir_all(d).unwrap();
    }
    let id = || uuid::Uuid::new_v4().to_string();
    let (mgr_nx, slack, mgr_ppm, ppm_chat, mgr_pex) = (id(), id(), id(), id(), id());
    let (nx_path, pp_path, px_path) = (nx.to_string_lossy().into_owned(), pp.to_string_lossy().into_owned(), px.to_string_lossy().into_owned());
    let ids = [mgr_nx.clone(), slack.clone(), mgr_ppm.clone(), ppm_chat.clone(), mgr_pex.clone()];
    crate::api::db(s.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('nxsys',?1,0),('ppm',?2,1),('pex',?3,2)", [&nx_path, &pp_path, &px_path])?;
        for (id, project, title) in [(&ids[0], "nxsys", "QL Nxsys"), (&ids[1], "nxsys", "QL Slack"), (&ids[2], "ppm", "QL PPM"), (&ids[3], "ppm", "ppm/396 merge"), (&ids[4], "pex", "QL Pex")] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,?2,?3,'2026-12-24T00:00:00Z')", rusqlite::params![id, project, title])?;
        }
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
            rusqlite::params![nx_path, ids[0]],
        )?;
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
            rusqlite::params![px_path, ids[4]],
        )?;
        if ppm_has_manager {
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
                rusqlite::params![pp_path, ids[2]],
            )?;
        }
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant','{\"ai_messaging_level\":\"managers\"}')", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let (nx_in, _) = s.chats.insert_test_handle(&s, "nxsys", nx.clone(), &mgr_nx, "thinking");
    let (slack_in, _) = s.chats.insert_test_handle(&s, "nxsys", nx.clone(), &slack, "thinking");
    let (ppm_in, _) = s.chats.insert_test_handle(&s, "ppm", pp.clone(), &mgr_ppm, "thinking");
    let (pex_in, _) = s.chats.insert_test_handle(&s, "pex", px.clone(), &mgr_pex, "thinking");
    World { s, _dir: dir, mgr_nx, slack, mgr_ppm, ppm_chat, mgr_pex, nx_in, slack_in, ppm_in, pex_in }
}

/// The text of every message that reached a chat so far.
fn inbox(rx: &mut Receiver<Value>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if cmd["type"] == "message" {
            out.push(cmd["content"].as_str().unwrap_or_default().to_owned());
        }
    }
    out
}

/// A tool result's JSON text (or the plain text, as a JSON string), and whether it failed.
fn answer(out: &Value) -> (Value, bool) {
    let text = out["content"][0]["text"].as_str().unwrap_or_default();
    (serde_json::from_str(text).unwrap_or_else(|_| json!(text)), out["isError"] == true)
}

async fn send_to_session(s: &crate::Server, project: &str, caller: &str, args: Value) -> (Value, bool) {
    let out = super::send::call(s.clone(), project.into(), caller.into(), args).await.expect("send_to_session answers");
    answer(&out)
}

async fn message_manager(s: &crate::Server, caller: &str, args: Value) -> (Value, bool) {
    let out = super::message_manager::call(s.clone(), caller.into(), args).await.expect("message_manager answers");
    answer(&out)
}

async fn messages(s: &crate::Server) -> Vec<store::Row> {
    crate::api::db(s.clone(), |db| Ok(store::list(db, &store::Filter { limit: 50, ..Default::default() })?)).await.unwrap()
}

async fn for_assistant(s: &crate::Server) -> Vec<store::Row> {
    crate::api::db(s.clone(), |db| Ok(store::pending_for_assistant(db)?)).await.unwrap()
}

/// The chat engine's events, as the tracker hears them (ids are already canonical here).
fn heard(event: Lifecycle) -> Option<turn_routing::Ended> {
    TRACKER.on_event(&event, str::to_owned)
}
fn message_in(session: &str, text: &str) -> Lifecycle {
    Lifecycle::UserMessage { session_id: session.into(), project_name: "nxsys".into(), text: text.into(), origin: "session".into(), trace_origin: None, image_count: 0 }
}
fn turn_ends(session: &str, last_words: &str) -> Lifecycle {
    Lifecycle::TurnEnded {
        session_id: session.into(),
        outcome: Outcome::Done,
        final_text: Some(last_words.into()),
        error: None,
        cancelled_by: None,
        turn_still_running: false,
        origin: Some("session".into()),
        stop: None,
    }
}
fn tool_used(session: &str, tool: &str) -> Lifecycle {
    Lifecycle::Stream { session_id: session.into(), event: json!({"type": "tool_use", "tool": tool}) }
}

/// A task of ppm handed down inside nxsys reaches the watch chat with its project, and the watch chat's report on it,
/// sent to its own manager the way it was told, reaches the ppm manager with no chat passing it on.
#[tokio::test]
async fn a_watch_chats_report_on_another_projects_task_reaches_that_projects_manager_by_itself() {
    let mut w = world(true).await;

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({
        "session_id": w.slack,
        "message": "Watch the DM with Thang; when he replies, report it.",
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "{out}");
    let handed = inbox(&mut w.slack_in);
    assert_eq!(handed.len(), 1, "the watch chat got its task: {handed:?}");
    assert!(handed[0].contains("\"forProject\":\"ppm\""), "the task carries the project it is for: {}", handed[0]);
    // That message opens the watch chat's turn.
    heard(message_in(&w.slack, &handed[0]));

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({
        "session_id": w.mgr_nx,
        "message": THANG_REPLY,
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "{out}");
    assert_eq!(out["routedTo"]["project"], "ppm", "the sender is told where it went: {out}");

    let ppm = inbox(&mut w.ppm_in);
    assert_eq!(ppm.len(), 1, "the ppm manager got the report: {ppm:?}");
    let got = &ppm[0];
    assert!(got.contains(THANG_REPLY), "{got}");
    assert!(got.contains("<ppm-from-session-v1>") && got.contains(&w.slack), "it says which chat wrote it: {got}");
    assert!(got.contains("\"projectName\":\"nxsys\"") && got.contains("\"crossProject\":true"), "and from which project: {got}");
    assert!(got.contains("never an approval") && !got.contains("<ppm-user-words-v1>"), "another AI's words, never the user's");
    assert!(inbox(&mut w.nx_in).iter().all(|m| !m.contains(THANG_REPLY)), "nothing waits on the nxsys manager to pass it on");

    let row = messages(&w.s).await.into_iter().find(|r| r.text.contains(THANG_REPLY)).expect("the Assistant can read what was routed");
    assert_eq!((row.from_session.as_str(), row.to_project.as_deref(), row.to_session.as_deref()), (w.slack.as_str(), Some("ppm"), Some(w.mgr_ppm.as_str())));
    assert_eq!((row.via.as_str(), row.state.as_str()), ("route", "delivered"));

    // The same holds when the chat names the project itself, with no chat to write to.
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({
        "for_project": "ppm",
        "message": "Thang also asked whether the merge can wait until Monday.",
    }))
    .await;
    assert!(!failed, "{out}");
    let ppm = inbox(&mut w.ppm_in);
    assert!(ppm.len() == 1 && ppm[0].contains("wait until Monday"), "{ppm:?}");
}

/// ppm/507: the ppm manager asks nxsys about ppm/396. In the turn that opens, the nxsys manager's own report up (to no
/// chat) follows that origin to the ppm manager. What it hands down carries the project only when it names it: handed
/// down plainly, the watch chat's turn is nxsys's own, and its reports stay with the nxsys manager.
#[tokio::test]
async fn the_origin_of_a_turn_reaches_its_own_reports_but_not_what_it_hands_down_unnamed() {
    let mut w = world(true).await;

    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({
        "project": "nxsys",
        "text": "Please watch the DM with Thang and tell us when he replies.",
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "{out}");
    let asked = inbox(&mut w.nx_in);
    assert_eq!(asked.len(), 1, "{asked:?}");
    heard(message_in(&w.mgr_nx, &asked[0]));

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({"session_id": w.slack, "message": "Watch the DM with Thang; report his reply to me."})).await;
    assert!(!failed, "{out}");
    let handed = inbox(&mut w.slack_in);
    assert_eq!(handed.len(), 1, "{handed:?}");
    assert!(!handed[0].contains("forProject") && !handed[0].contains("ppm/396"), "nothing named, nothing carried: {}", handed[0]);
    heard(message_in(&w.slack, &handed[0]));

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": THANG_REPLY})).await;
    assert!(!failed, "{out}");
    assert!(out.get("routedTo").is_none(), "the watch chat's report stays at home: {out}");
    assert!(inbox(&mut w.nx_in).iter().any(|m| m.contains(THANG_REPLY)));
    assert!(inbox(&mut w.ppm_in).is_empty());

    // The nxsys manager's own report, in the turn ppm's message opened, follows the origin with its task.
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({"message": "Thang replied: the branch is frozen."})).await;
    assert!(!failed, "{out}");
    assert_eq!(out["routedTo"]["project"], "ppm", "{out}");
    let ppm = inbox(&mut w.ppm_in);
    assert!(ppm.len() == 1 && ppm[0].contains("branch is frozen") && ppm[0].contains("ppm/396"), "{ppm:?}");

    heard(turn_ends(&w.slack, "Reported."));
    heard(turn_ends(&w.mgr_nx, "Handed to the watch chat."));
}

/// ppm/507, 26/12 12:26–12:56 UK: the ppm manager told Pex's manager to pause for an install (a notice, no task). Pex's
/// manager forwarded it down; later its chats' reports on Pex's own research reached the ppm manager, and its status
/// line naming ppm was passed there by itself. Now: the notice opens no ppm turn, what is handed down carries nothing,
/// the reports stay home, and a last line naming the project the notice came from wakes nobody.
#[tokio::test]
async fn a_notice_from_another_manager_never_marks_the_work_it_reaches_as_that_projects() {
    let mut w = world(true).await;
    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({"project": "nxsys", "text": "PPM installs a new build in 10 minutes: pause your chats until I say."})).await;
    assert!(!failed, "{out}");
    let notice = inbox(&mut w.nx_in);
    heard(message_in(&w.mgr_nx, &notice[0]));
    assert_eq!(TRACKER.origin(&[w.mgr_nx.as_str()]), None, "a notice gives the turn no other project");

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({"session_id": w.slack, "message": "Pause: PPM installs in 10 minutes."})).await;
    assert!(!failed, "{out}");
    let handed = inbox(&mut w.slack_in);
    assert!(!handed[0].contains("forProject"), "{}", handed[0]);
    heard(message_in(&w.slack, &handed[0]));
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": "Research on source 3 checked: two claims hold."})).await;
    assert!(!failed && out.get("routedTo").is_none(), "{out}");
    assert!(inbox(&mut w.ppm_in).is_empty(), "nothing of nxsys's own work reaches the ppm manager");
    heard(turn_ends(&w.slack, "Paused."));

    // The nxsys manager's turn: the notice reached it, it acted on nothing PPM watches, and its last words name ppm.
    let ended = heard(turn_ends(&w.mgr_nx, "Paused all chats for PPM's install; told the watch chat."));
    if let Some(ended) = ended {
        assert_eq!(turn_routing::pass_on(&w.s, ended).await, None, "naming the project the notice came from is answering it");
    }
    assert!(inbox(&mut w.ppm_in).is_empty());
    assert!(for_assistant(&w.s).await.is_empty(), "the Assistant is not woken by a status line");
}

/// 25/12 01:05 UK, word for word: the nxsys manager's turn, opened by the Slack watch chat's report (which named no
/// project), ends with "this is the PPM manager's, not Nxsys's, so I do nothing" and no message sent. Since ppm/536 the
/// words alone pick no destination: nothing reaches the ppm manager or the Assistant (the manager forwards it itself).
#[tokio::test]
async fn a_manager_whose_words_alone_name_another_project_is_not_passed_on() {
    let mut w = world(true).await;
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": THANG_REPLY})).await;
    assert!(!failed, "{out}");
    let report = inbox(&mut w.nx_in);
    assert_eq!(report.len(), 1, "a report naming no project goes to the manager as before: {report:?}");

    assert_eq!(heard(message_in(&w.mgr_nx, &report[0])), None);
    let ended = heard(turn_ends(&w.mgr_nx, NOT_OURS)).expect("a turn another chat opened, nothing sent");
    assert_eq!(turn_routing::pass_on(&w.s, ended).await, None);
    assert!(inbox(&mut w.ppm_in).is_empty());
    assert!(for_assistant(&w.s).await.is_empty());
}

/// ppm/536, 27/12 15:29 UK: the affiliate-video manager's own chat reported on video 14's thumbnail; the manager
/// answered with words that said it would leave the machine to Pex, and sent nothing. PPM passed the answer to Pex's
/// manager, which said it was not its business, and PPM then told the Assistant it was "ppm"'s. Neither hop may happen.
#[tokio::test]
async fn an_answer_to_the_managers_own_chat_that_names_a_project_stays_home() {
    let mut w = world(true).await;
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": "Thumbnail for video 14 is ready; SEO title drafted."})).await;
    assert!(!failed && out.get("routedTo").is_none(), "{out}");
    let report = inbox(&mut w.nx_in);
    heard(message_in(&w.mgr_nx, &report[0]));
    let words = "OK. Đăng video 14 lúc 19:00; render video 13 dời sang 22:00 để nhường máy cho Pex.";
    let ended = heard(turn_ends(&w.mgr_nx, words)).expect("looked at");
    assert_eq!(turn_routing::pass_on(&w.s, ended).await, None, "Pex is named in the words, by no message");
    assert!(inbox(&mut w.pex_in).is_empty(), "nothing reaches Pex's manager");
    assert!(inbox(&mut w.ppm_in).is_empty());
    assert!(for_assistant(&w.s).await.is_empty(), "nor the Assistant");

    // 27/12 17:20 UK, the same family: the nxsys manager answered its own spec chat, which had stopped using PPM's
    // browser, and PPM passed the answer to the ppm manager as "this project's work".
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": "Pension spec 42: browser_open keeps timing out, switching to the spec file."})).await;
    assert!(!failed && out.get("routedTo").is_none(), "{out}");
    let report = inbox(&mut w.nx_in);
    heard(message_in(&w.mgr_nx, &report[0]));
    let words = "Chat Pension spec 42 đã thôi dùng trình duyệt PPM (browser_*), chuyển sang đọc file spec.";
    let ended = heard(turn_ends(&w.mgr_nx, words)).expect("looked at");
    assert_eq!(turn_routing::pass_on(&w.s, ended).await, None, "PPM is named in the words, by no message");
    assert!(inbox(&mut w.ppm_in).is_empty(), "nothing reaches the ppm manager");
    assert!(for_assistant(&w.s).await.is_empty());
}

/// QL's decision (28/12) on a question about a third project's task: the ppm manager asks nxsys whether pex/12's
/// build machine is free; nxsys answers in its words, naming Pex, and sends nothing. The answer is the asker's: PPM
/// brings it back to the ppm manager, never to Pex's manager and never to the Assistant.
#[tokio::test]
async fn an_answer_about_a_third_projects_task_goes_back_to_the_manager_that_asked() {
    let mut w = world(true).await;
    let asked = "Can you check whether pex/12's build machine is free tonight?";
    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({"project": "nxsys", "text": asked, "about": {"task": "pex/12"}})).await;
    assert!(!failed, "{out}");
    let got = inbox(&mut w.nx_in);
    assert_eq!(got.len(), 1, "{got:?}");
    heard(message_in(&w.mgr_nx, &got[0]));
    assert_eq!(TRACKER.origin(&[w.mgr_nx.as_str()]), None, "a task of a third project gives the turn no origin");

    let words = "Máy rảnh tối nay, Pex cứ dùng cho pex/12.";
    let ended = heard(turn_ends(&w.mgr_nx, words)).expect("looked at");
    let out = turn_routing::pass_on(&w.s, ended).await.expect("answered back");
    assert!(matches!(out["state"].as_str(), Some("started" | "queued")), "{out}");
    let ppm = inbox(&mut w.ppm_in);
    assert_eq!(ppm.len(), 1, "the manager that asked gets the answer: {ppm:?}");
    assert!(ppm[0].contains(words) && ppm[0].contains("brings its last words back"), "{}", ppm[0]);
    assert!(ppm[0].contains("\"projectName\":\"nxsys\"") && ppm[0].contains(&w.mgr_nx), "as the nxsys manager's message: {}", ppm[0]);
    assert!(inbox(&mut w.pex_in).is_empty(), "never to the project the question named");
    assert!(for_assistant(&w.s).await.is_empty(), "nor to the Assistant");
    let row = messages(&w.s).await.into_iter().find(|r| r.text.contains(words)).expect("kept for the Assistant's history");
    assert_eq!((row.via.as_str(), row.to_project.as_deref(), row.from_session.as_str()), (turn_routing::VIA_TURN_END, Some("ppm"), w.mgr_nx.as_str()));
}

/// The answers PPM brings back count in the pair's loop guard like any message between two managers: with the lowest
/// cap the user can set (4), ppm asking and nxsys "answering" by its last words is paused on the third round, and the
/// held answer reaches neither the ppm manager nor the Assistant.
#[tokio::test]
async fn answers_brought_back_still_count_in_the_pairs_loop_guard() {
    let mut w = world(true).await;
    crate::api::db(w.s.clone(), |db| {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant','{\"ai_messaging_level\":\"managers\",\"ai_pair_cap\":4}')", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let mut rounds = Vec::new();
    for round in 1..=3 {
        let text = format!("Round {round}: is the build machine free for pex/12?");
        let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({"project": "nxsys", "text": text, "about": {"task": "pex/12"}})).await;
        assert!(!failed, "round {round}: the question goes: {out}");
        let got = inbox(&mut w.nx_in);
        assert_eq!(got.len(), 1, "round {round}: {got:?}");
        heard(message_in(&w.mgr_nx, &got[0]));
        let ended = heard(turn_ends(&w.mgr_nx, &format!("Round {round}: máy rảnh, Pex cứ dùng."))).expect("looked at");
        let out = turn_routing::pass_on(&w.s, ended).await.expect("acted on");
        rounds.push((out["state"].as_str().unwrap_or("?").to_owned(), inbox(&mut w.ppm_in).len()));
    }
    assert!(matches!(rounds[0].0.as_str(), "started" | "queued") && rounds[0].1 == 1, "{rounds:?}");
    assert!(matches!(rounds[1].0.as_str(), "started" | "queued") && rounds[1].1 == 1, "{rounds:?}");
    assert_eq!((rounds[2].0.as_str(), rounds[2].1), ("refused", 0), "the pair is paused: the third answer is held: {rounds:?}");
    assert!(for_assistant(&w.s).await.is_empty(), "a held answer never goes to the Assistant");
    assert!(inbox(&mut w.pex_in).is_empty());
}

/// The safety net stays quiet when the manager acted (any message sent out of the turn), even if its words say "PPM".
#[tokio::test]
async fn a_manager_that_sent_something_is_not_passed_on() {
    let mut w = world(true).await;
    send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": THANG_REPLY})).await;
    let report = inbox(&mut w.nx_in);
    heard(message_in(&w.mgr_nx, &report[0]));
    heard(tool_used(&w.mgr_nx, "mcp__ppm-sessions__report_to_assistant"));
    assert_eq!(heard(turn_ends(&w.mgr_nx, NOT_OURS)), None, "it reported: nothing to pass on");
    assert!(inbox(&mut w.ppm_in).is_empty());
}

/// Nor when its last words name no other project.
#[tokio::test]
async fn a_manager_whose_words_name_no_project_is_not_passed_on() {
    let mut w = world(true).await;
    send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": THANG_REPLY})).await;
    let report = inbox(&mut w.nx_in);
    heard(message_in(&w.mgr_nx, &report[0]));
    let ended = heard(turn_ends(&w.mgr_nx, "Đã ghi nhận, không cần làm gì thêm.")).expect("looked at");
    assert_eq!(turn_routing::pass_on(&w.s, ended).await, None);
    assert!(inbox(&mut w.ppm_in).is_empty());
    assert!(for_assistant(&w.s).await.is_empty(), "nobody is bothered");
}

/// The answer a manager blocked in `wait: true` is waiting for reaches that manager, even in a turn another project
/// opened: routing it away would leave the manager waiting until its wait times out.
#[tokio::test]
async fn an_answer_a_manager_waits_for_is_never_routed_away() {
    let mut w = world(true).await;
    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({"project": "nxsys", "text": "Is Thang's branch frozen?", "about": {"task": "ppm/396"}})).await;
    assert!(!failed, "{out}");
    let asked = inbox(&mut w.nx_in);
    heard(message_in(&w.mgr_nx, &asked[0]));

    let (s, mgr_nx, slack) = (w.s.clone(), w.mgr_nx.clone(), w.slack.clone());
    let waiting = tokio::spawn(async move {
        send_to_session(&s, "nxsys", &mgr_nx, json!({"session_id": slack, "message": "Check the DM and answer me.", "wait": true})).await
    });
    let mut handed = Vec::new();
    for _ in 0..500 {
        handed = inbox(&mut w.slack_in);
        if !handed.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(handed.len(), 1, "the watch chat got the question");
    heard(message_in(&w.slack, &handed[0]));

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": "Frozen until 09:00."})).await;
    assert!(!failed, "{out}");
    assert!(out.get("routedTo").is_none(), "the answer stays with the manager that waits for it: {out}");
    let (answer, failed) = tokio::time::timeout(std::time::Duration::from_secs(20), waiting).await.expect("the wait ends").unwrap();
    assert!(!failed, "{answer}");
    assert_eq!((answer["reply"]["replied"].as_bool(), answer["reply"]["text"].as_str()), (Some(true), Some("Frozen until 09:00.")), "{answer}");
    assert!(inbox(&mut w.ppm_in).is_empty());
}

/// Only a manager reaches another project's manager of its own accord. A chat reading outside text (the Slack watch
/// chat) routes only to the project its turn was opened for; naming another one, it is told to go through its manager.
#[tokio::test]
async fn an_ordinary_chat_routes_only_to_the_project_its_turn_was_opened_for() {
    let mut w = world(true).await;

    // No origin: refused, whether it names the project or a task of it, and nothing reaches either manager.
    for args in [json!({"for_project": "ppm", "message": "Thang replied."}), json!({"session_id": w.mgr_nx, "message": "Thang replied.", "about": {"task": "ppm/396"}})] {
        let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, args).await;
        assert!(failed, "{out}");
        let text = out.to_string();
        assert!(text.contains("only a manager chat") && text.contains("for_project"), "it says to go through its manager: {text}");
    }
    assert!(inbox(&mut w.ppm_in).is_empty() && inbox(&mut w.nx_in).is_empty());

    // With a turn opened for ppm (its manager handed the task down), it reaches ppm's manager.
    send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({"session_id": w.slack, "message": "Watch the DM.", "about": {"task": "ppm/396"}})).await;
    let handed = inbox(&mut w.slack_in);
    heard(message_in(&w.slack, &handed[0]));
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"for_project": "ppm", "message": "Thang replied."})).await;
    assert!(!failed && out["routedTo"]["project"] == "ppm", "{out}");
    assert_eq!(inbox(&mut w.ppm_in).len(), 1);
    heard(turn_ends(&w.slack, "Reported."));

    // A manager names any project of its own accord.
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({"for_project": "ppm", "message": "Our watch chat saw Thang's reply about ppm/396."})).await;
    assert!(!failed && out["routedTo"]["project"] == "ppm", "{out}");
    assert_eq!(inbox(&mut w.ppm_in).len(), 1);
}

/// The limit on ordinary chats is only for messages routed away: a chat with no origin reporting to its own manager,
/// with no `about` or with a task of its own project, is always delivered there.
#[tokio::test]
async fn an_ordinary_chat_reporting_on_its_own_project_always_reaches_its_manager() {
    let mut w = world(true).await;
    for args in [
        json!({"session_id": w.mgr_nx, "message": "Slack token renewed."}),
        json!({"session_id": w.mgr_nx, "message": "Payroll alert answered.", "about": {"task": "nxsys/12"}}),
        json!({"session_id": w.mgr_nx, "message": "Same task, other case.", "about": {"task": "NXSYS/12"}}),
    ] {
        let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, args.clone()).await;
        assert!(!failed, "{args}: {out}");
        assert!(out.get("routedTo").is_none(), "{out}");
        let got = inbox(&mut w.nx_in);
        assert_eq!(got.len(), 1, "{args}: {got:?}");
        assert!(got[0].contains(args["message"].as_str().unwrap()));
    }
    assert!(inbox(&mut w.ppm_in).is_empty());
    assert!(for_assistant(&w.s).await.is_empty());
}

/// A manager passes on only words that are its project's or that reached it, never any chat it names.
#[tokio::test]
async fn a_manager_can_only_pass_on_words_that_reached_it() {
    let mut w = world(true).await;
    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({"project": "nxsys", "text": "Slack said so.", "forward": {"from": w.slack}})).await;
    assert!(failed, "{out}");
    assert!(out["reason"].as_str().unwrap_or_default().contains("forward.from"), "{out}");
    assert!(inbox(&mut w.nx_in).is_empty());
}

/// What PPM cannot take to the project it belongs to goes to the PPM Assistant: a routed report when that project has
/// no manager chat, and a manager's forward that could not be delivered.
#[tokio::test]
async fn a_message_that_cannot_reach_its_projects_manager_goes_to_the_assistant() {
    let mut w = world(false).await;
    // The watch chat's turn works for ppm/396, handed down by its manager.
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.mgr_nx, json!({"session_id": w.slack, "message": "Watch the DM with Thang.", "about": {"task": "ppm/396"}})).await;
    assert!(!failed, "{out}");
    let handed = inbox(&mut w.slack_in);
    heard(message_in(&w.slack, &handed[0]));

    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({
        "session_id": w.mgr_nx,
        "message": THANG_REPLY,
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "not a refusal the sender must deal with: {out}");
    assert_eq!(out["routedTo"]["state"], "handed_to_assistant", "{out}");
    let queued = for_assistant(&w.s).await;
    assert!(queued.iter().any(|r| r.text.contains(THANG_REPLY) && r.about["forProject"] == "ppm"), "the Assistant has it: {queued:?}");
    assert!(inbox(&mut w.ppm_in).is_empty());
    heard(turn_ends(&w.slack, "Reported."));

    // The fallback: the nxsys manager got a plain report and passes it on; ppm still has no manager chat.
    let (out, failed) = send_to_session(&w.s, "nxsys", &w.slack, json!({"session_id": w.mgr_nx, "message": "Thang: the branch is frozen until 09:00 UK."})).await;
    assert!(!failed, "{out}");
    assert_eq!(inbox(&mut w.nx_in).len(), 1, "a report with no project goes to the manager as before");
    let (out, failed) = message_manager(&w.s, &w.mgr_nx, json!({
        "project": "ppm",
        "text": "Thang: the branch is frozen until 09:00 UK.",
        "forward": {"from": w.slack},
    }))
    .await;
    assert!(!failed, "{out}");
    assert_eq!(out["state"], "handed_to_assistant", "{out}");
    let queued = for_assistant(&w.s).await;
    let row = queued.iter().find(|r| r.text.contains("frozen until 09:00")).expect("the Assistant has the forward");
    assert_eq!(row.about["forProject"], "ppm");
    assert_eq!(row.about["forwardedFrom"], w.slack.as_str(), "who wrote it travels with it: {:?}", row.about);
}

/// Two managers each saying "not mine": the ppm manager may not pass back to nxsys what nxsys passed to it. The forward
/// back is refused, nothing reaches the nxsys manager again, and the Assistant hears of the message nobody took.
#[tokio::test]
async fn two_managers_cannot_pass_a_message_back_and_forth() {
    let mut w = world(true).await;

    let (out, failed) = message_manager(&w.s, &w.mgr_nx, json!({
        "project": "ppm",
        "text": THANG_REPLY,
        "forward": {"from": w.slack},
    }))
    .await;
    assert!(!failed, "the first forward goes through: {out}");
    assert!(matches!(out["state"].as_str(), Some("started" | "queued")), "{out}");
    let got = inbox(&mut w.ppm_in);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains(THANG_REPLY) && got[0].contains(&w.slack) && got[0].contains(&w.mgr_nx), "who wrote it and who passed it on: {}", got[0]);
    assert!(got[0].contains("never an approval"), "still another AI's words: {}", got[0]);

    // The ppm manager thinks it is nxsys's after all and sends it back.
    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({
        "project": "nxsys",
        "text": THANG_REPLY,
        "forward": {"from": w.slack},
    }))
    .await;
    assert!(failed, "a forward back to the project it came from is refused: {out}");
    assert!(inbox(&mut w.nx_in).is_empty(), "nothing goes back to the nxsys manager");

    // The same back-and-forth worded as the ppm manager's own chat's message within the hour is refused too.
    let (out, failed) = message_manager(&w.s, &w.mgr_ppm, json!({
        "project": "nxsys",
        "text": "Not ours either: please handle Thang's reply.",
        "forward": {"from": w.ppm_chat},
    }))
    .await;
    assert!(failed, "{out}");
    assert!(inbox(&mut w.nx_in).is_empty());

    // And PPM never passes on by itself what was already passed on once: the forward named ppm itself, so the ppm
    // manager's "it is Nxsys's" names no destination, and nothing goes back to nxsys.
    heard(message_in(&w.mgr_ppm, &got[0]));
    let ended = heard(turn_ends(&w.mgr_ppm, "This belongs to Nxsys, not PPM.")).expect("looked at");
    assert_eq!(turn_routing::pass_on(&w.s, ended).await, None);
    assert!(inbox(&mut w.nx_in).is_empty());

    let queued = for_assistant(&w.s).await;
    assert!(queued.iter().any(|r| r.text.contains(THANG_REPLY)), "the Assistant hears of the message nobody took: {queued:?}");
}
