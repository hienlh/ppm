//! Messages that belong to another project reach that project's manager chat by PPM's own routing, not because an AI
//! remembered to pass them on.
//!
//! The case these tests rebuild (25/12/2026, 01:05 UK): the PPM Assistant asked the nxsys manager to watch a Slack DM
//! for a reply about a ppm task (ppm/396). The nxsys watch chat saw the reply and told its own manager, the only chat it
//! could reach. The nxsys manager wrote "this belongs to the PPM manager, not Nxsys" and ended its turn: nothing reached
//! the ppm manager until the user noticed 18 minutes later.
//!
//! What must hold:
//! - A message of any chat whose `about.task` names another project's task (or whose `for_project` names another
//!   project) goes to that project's manager chat. A task handed down to a chat carries its project in the from-session
//!   block, so the chat that finds the answer needs nothing else.
//! - A manager passes on a message that is not its project's (`message_manager` with `forward`); what it passes on
//!   stays another AI's words, with who wrote it.
//! - A message PPM could not take to the project it belongs to (no manager chat there, a refusal, a forward back to
//!   the project it came from) goes to the PPM Assistant, so the user hears of it.
use crate::ai_messages::store;
use serde_json::{json, Value};
use tokio::sync::mpsc::Receiver;

const MGR_NX: &str = "aaaaaaaa-0000-4000-8000-000000000475";
const SLACK: &str = "bbbbbbbb-0000-4000-8000-000000000475";
const MGR_PPM: &str = "cccccccc-0000-4000-8000-000000000475";
const PPM_CHAT: &str = "dddddddd-0000-4000-8000-000000000475";
/// What the watch chat found (the words are made up; the shape is the real one).
const THANG_REPLY: &str = "Thang replied in the DM at 01:00 UK: last commit on rust-rewrite is pushed, two files still in progress.";

struct World {
    s: crate::Server,
    _dir: tempfile::TempDir,
    nx: Receiver<Value>,
    slack: Receiver<Value>,
    ppm: Receiver<Value>,
}

/// Two projects: nxsys (its manager and its Slack watch chat) and ppm (a worker chat, and its manager chat when
/// `ppm_has_manager`). Managers may message each other (`ai_messaging_level = managers`, as on the user's machine).
async fn world(ppm_has_manager: bool) -> World {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let (nx, pp) = (dir.path().join("nxsys"), dir.path().join("ppm"));
    for d in [&nx, &pp] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (nx_path, pp_path) = (nx.to_string_lossy().into_owned(), pp.to_string_lossy().into_owned());
    crate::api::db(s.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('nxsys',?1,0),('ppm',?2,1)", [&nx_path, &pp_path])?;
        for (id, project, title) in [(MGR_NX, "nxsys", "QL Nxsys"), (SLACK, "nxsys", "QL Slack"), (MGR_PPM, "ppm", "QL PPM"), (PPM_CHAT, "ppm", "ppm/396 merge")] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,?2,?3,'2026-12-24T00:00:00Z')", [id, project, title])?;
        }
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
            rusqlite::params![nx_path, MGR_NX],
        )?;
        if ppm_has_manager {
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
                rusqlite::params![pp_path, MGR_PPM],
            )?;
        }
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant','{\"ai_messaging_level\":\"managers\"}')", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let (nx_rx, _) = s.chats.insert_test_handle(&s, "nxsys", nx.clone(), MGR_NX, "thinking");
    let (slack_rx, _) = s.chats.insert_test_handle(&s, "nxsys", nx.clone(), SLACK, "thinking");
    let (ppm_rx, _) = s.chats.insert_test_handle(&s, "ppm", pp.clone(), MGR_PPM, "thinking");
    World { s, _dir: dir, nx: nx_rx, slack: slack_rx, ppm: ppm_rx }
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

/// 25/12 01:05 UK, rebuilt: a task of ppm is handed down inside nxsys, the nxsys watch chat reports on it to its own
/// manager as it was told, and the report reaches the ppm manager with no chat passing it on.
#[tokio::test]
async fn a_watch_chats_report_on_another_projects_task_reaches_that_projects_manager_by_itself() {
    let mut w = world(true).await;

    // The nxsys manager hands the watch to its Slack chat, naming the ppm task it is for.
    let (out, failed) = send_to_session(&w.s, "nxsys", MGR_NX, json!({
        "session_id": SLACK,
        "message": "Watch the DM with Thang; when he replies, report it.",
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "{out}");
    let handed = inbox(&mut w.slack);
    assert_eq!(handed.len(), 1, "the watch chat got its task: {handed:?}");
    assert!(handed[0].contains("\"forProject\":\"ppm\""), "the task carries the project it is for: {}", handed[0]);

    // 01:05: the watch chat reports to its own manager, the way it was told, about the same task.
    let (out, failed) = send_to_session(&w.s, "nxsys", SLACK, json!({
        "session_id": MGR_NX,
        "message": THANG_REPLY,
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "{out}");
    assert_eq!(out["routedTo"]["project"], "ppm", "the sender is told where it went: {out}");

    let ppm = inbox(&mut w.ppm);
    assert_eq!(ppm.len(), 1, "the ppm manager got the report: {ppm:?}");
    let got = &ppm[0];
    assert!(got.contains(THANG_REPLY), "{got}");
    assert!(got.contains("<ppm-from-session-v1>") && got.contains(SLACK), "it says which chat wrote it: {got}");
    assert!(got.contains("\"projectName\":\"nxsys\"") && got.contains("\"crossProject\":true"), "and from which project: {got}");
    assert!(!got.contains("<ppm-user-words-v1>"), "another AI's words, never the user's");
    assert!(inbox(&mut w.nx).iter().all(|m| !m.contains(THANG_REPLY)), "nothing waits on the nxsys manager to pass it on");

    let row = messages(&w.s).await.into_iter().find(|r| r.text.contains(THANG_REPLY)).expect("the Assistant can read what was routed");
    assert_eq!((row.from_session.as_str(), row.to_project.as_deref(), row.to_session.as_deref()), (SLACK, Some("ppm"), Some(MGR_PPM)));
    assert_eq!((row.via.as_str(), row.state.as_str()), ("route", "delivered"));

    // The same holds when the chat names the project itself, with no chat to write to.
    let (out, failed) = send_to_session(&w.s, "nxsys", SLACK, json!({
        "for_project": "ppm",
        "message": "Thang also asked whether the merge can wait until Monday.",
    }))
    .await;
    assert!(!failed, "{out}");
    let ppm = inbox(&mut w.ppm);
    assert!(ppm.len() == 1 && ppm[0].contains("wait until Monday"), "{ppm:?}");
}

/// What PPM cannot take to the project it belongs to goes to the PPM Assistant: a routed report when that project has
/// no manager chat, and a manager's forward that could not be delivered.
#[tokio::test]
async fn a_message_that_cannot_reach_its_projects_manager_goes_to_the_assistant() {
    let mut w = world(false).await;

    // The watch chat's report on a ppm task, and ppm has no manager chat.
    let (out, failed) = send_to_session(&w.s, "nxsys", SLACK, json!({
        "session_id": MGR_NX,
        "message": THANG_REPLY,
        "about": {"task": "ppm/396"},
    }))
    .await;
    assert!(!failed, "not a refusal the sender must deal with: {out}");
    assert_eq!(out["routedTo"]["state"], "handed_to_assistant", "{out}");
    let queued = for_assistant(&w.s).await;
    assert!(queued.iter().any(|r| r.text.contains(THANG_REPLY) && r.about["forProject"] == "ppm"), "the Assistant has it: {queued:?}");
    assert!(inbox(&mut w.ppm).is_empty());

    // The fallback: the nxsys manager got a plain report and passes it on; ppm still has no manager chat.
    let (out, failed) = send_to_session(&w.s, "nxsys", SLACK, json!({"session_id": MGR_NX, "message": "Thang: the branch is frozen until 09:00 UK."})).await;
    assert!(!failed, "{out}");
    assert_eq!(inbox(&mut w.nx).len(), 1, "a report with no project goes to the manager as before");
    let (out, failed) = message_manager(&w.s, MGR_NX, json!({
        "project": "ppm",
        "text": "Thang: the branch is frozen until 09:00 UK.",
        "forward": {"from": SLACK},
    }))
    .await;
    assert!(!failed, "{out}");
    assert_eq!(out["state"], "handed_to_assistant", "{out}");
    let queued = for_assistant(&w.s).await;
    let row = queued.iter().find(|r| r.text.contains("frozen until 09:00")).expect("the Assistant has the forward");
    assert_eq!(row.about["forProject"], "ppm");
    assert_eq!(row.about["forwardedFrom"], SLACK, "who wrote it travels with it: {:?}", row.about);
}

/// Two managers each saying "not mine": the ppm manager may not pass back to nxsys what nxsys passed to it. The forward
/// back is refused, nothing reaches the nxsys manager again, and the Assistant hears of the message nobody took.
#[tokio::test]
async fn two_managers_cannot_pass_a_message_back_and_forth() {
    let mut w = world(true).await;

    let (out, failed) = message_manager(&w.s, MGR_NX, json!({
        "project": "ppm",
        "text": THANG_REPLY,
        "forward": {"from": SLACK},
    }))
    .await;
    assert!(!failed, "the first forward goes through: {out}");
    assert!(matches!(out["state"].as_str(), Some("started" | "queued")), "{out}");
    let got = inbox(&mut w.ppm);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains(THANG_REPLY) && got[0].contains(SLACK) && got[0].contains(MGR_NX), "who wrote it and who passed it on: {}", got[0]);
    assert!(got[0].contains("never an approval"), "still another AI's words: {}", got[0]);

    // The ppm manager thinks it is nxsys's after all and sends it back.
    let (out, failed) = message_manager(&w.s, MGR_PPM, json!({
        "project": "nxsys",
        "text": THANG_REPLY,
        "forward": {"from": SLACK},
    }))
    .await;
    assert!(failed, "a forward back to the project it came from is refused: {out}");
    assert!(inbox(&mut w.nx).is_empty(), "nothing goes back to the nxsys manager");

    // The same back-and-forth worded as the ppm manager's own message within the hour is refused too.
    let (out, failed) = message_manager(&w.s, MGR_PPM, json!({
        "project": "nxsys",
        "text": "Not ours either: please handle Thang's reply.",
        "forward": {"from": PPM_CHAT},
    }))
    .await;
    assert!(failed, "{out}");
    assert!(inbox(&mut w.nx).is_empty());

    let queued = for_assistant(&w.s).await;
    assert!(queued.iter().any(|r| r.text.contains(THANG_REPLY)), "the Assistant hears of the message nobody took: {queued:?}");
}
