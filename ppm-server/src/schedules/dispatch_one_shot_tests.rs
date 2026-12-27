//! A one-shot schedule that has run is deleted, which frees a place in its chat (at most `MAX_PER_CHAT` schedules). A
//! task time that waited for that place must be given a schedule at once, so the end of a one-shot is announced as a
//! change to the schedules, not as a schedule merely running its course (which the task-time pass ignores).
use super::*;
use rusqlite::params;

const CHAT: &str = "00000000-0000-4000-8000-000000005551";
const MGR: &str = "00000000-0000-4000-8000-000000005552";

fn open(server: &Server) -> crate::storage::Db {
    crate::storage::open_known(&server.home, Some(server.db_id)).unwrap()
}

/// The project, two chats and a task worked on by `CHAT`, as the task-time pass reads them.
fn setup_task(server: &Server, dir: &std::path::Path) {
    let db = open(server);
    let proj = dir.to_string_lossy().into_owned();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('nx',?,0)", [&proj]).unwrap();
    for (id, title) in [(CHAT, "DR"), (MGR, "QL")] {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?,'nx',?,'2026-12-01')", params![id, title]).unwrap();
    }
    db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES(?1,?1,1)", [&proj]).unwrap();
    db.execute("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('open',?1,'To do','not_started'),('done',?1,'Done','closed')", [&proj]).unwrap();
    db.execute(
        "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,created_at,updated_at) VALUES('t1',?,533,'Waiting task','open','now','must',?,0,0)",
        params![proj, CHAT],
    )
    .unwrap();
}

/// A schedule aimed at `CHAT`; `recurring` false makes it a one-shot.
fn insert_schedule(server: &Server, name: &str, recurring: bool) -> i64 {
    let db = open(server);
    db.execute(
        "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled,recurring)
         VALUES(?1,'0 0 1 1 *','claude','/p','ping','session',?2,1,?3)",
        params![name, CHAT, recurring],
    )
    .unwrap();
    db.last_insert_rowid()
}

/// The chat is working on this schedule's turn, which is over.
fn put_in_flight(server: &Server, id: i64) {
    server.schedules.dispatch().0.lock().unwrap().flights.insert(
        CHAT.into(),
        Flight {
            schedule: json!({"id": id}),
            chat: Chat { session_id: CHAT.into(), project: String::new(), provider: "claude".into() },
            client: format!("schedule-{id}"),
            phase: Phase::Started,
            run_id: None,
            opened: true,
            turn_id: None,
            worked: true,
            early_end: None,
            check: None,
            idle_checks: 0,
        },
    );
}

fn done() -> End {
    End { outcome: "done".into(), ..Default::default() }
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<String>) -> Vec<String> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

fn count(server: &Server, sql: &str) -> i64 {
    open(server).query_row(sql, [], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn a_one_shot_that_has_run_is_deleted_and_announced_as_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "once", false);
    let mut rx = server.events.subscribe();
    put_in_flight(&server, id);

    end_flight(&server, CHAT, done(), false).await;

    assert_eq!(count(&server, "SELECT COUNT(*) FROM schedules"), 0, "the one-shot is gone");
    let events = drain(&mut rx);
    assert!(
        events.iter().any(|e| e.contains("\"schedules:changed\"") && !e.contains("\"run\":true")),
        "its place in the chat is free again, which the task-time pass must hear of: {events:?}"
    );
}

#[tokio::test]
async fn a_recurring_schedule_that_has_run_is_kept_and_announced_only_as_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "daily", true);
    let mut rx = server.events.subscribe();
    put_in_flight(&server, id);

    end_flight(&server, CHAT, done(), false).await;

    assert_eq!(count(&server, "SELECT COUNT(*) FROM schedules"), 1, "a recurring schedule stays");
    let events = drain(&mut rx);
    assert!(!events.is_empty(), "the windows still read the list again");
    assert!(events.iter().all(|e| e.contains("\"run\":true")), "nothing about its places changed: {events:?}");
}

/// The case behind the two above, end to end: a chat holding its 20 schedules, a task time with no place left, and the
/// pass that follows the schedules and the task writes. When a one-shot finishes and goes, the time gets its schedule.
#[tokio::test]
async fn a_task_time_waiting_for_a_place_is_scheduled_when_a_one_shot_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    setup_task(&server, dir.path());
    let ids: Vec<i64> = (0..super::super::session::MAX_PER_CHAT).map(|i| insert_schedule(&server, &format!("s{i}"), i != 0)).collect();
    let one_shot = ids[0];

    let at = (jiff::Timestamp::now().as_millisecond() / 60_000 + 120) * 60_000;
    let local = chrono::DateTime::from_timestamp_millis(at).unwrap().format("%Y-%m-%dT%H:%M").to_string();
    open(&server)
        .execute(
            "INSERT INTO task_milestones(id,task_id,kind,label,at_local,timezone,at_ms,created_at) VALUES('m1','t1','milestone','go',?,'UTC',?,0)",
            params![local, at],
        )
        .unwrap();

    // Full chat: the time has no schedule, and the pass says why.
    super::super::task_milestones::run(&server).await;
    let waiting = "SELECT COUNT(*) FROM schedules WHERE milestone_id='m1'";
    assert_eq!(count(&server, waiting), 0, "no place left for it");

    let follower = tokio::spawn(super::super::task_milestones::follow_task_writes(server.clone()));
    tokio::time::sleep(Duration::from_millis(100)).await; // it is listening before the one-shot ends

    put_in_flight(&server, one_shot);
    end_flight(&server, CHAT, done(), false).await;

    let mut scheduled = false;
    for _ in 0..100 {
        if count(&server, waiting) == 1 {
            scheduled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    follower.abort();
    assert!(scheduled, "the freed place was given to the waiting task time");
    assert_eq!(count(&server, &format!("SELECT COUNT(*) FROM schedules WHERE id={one_shot}")), 0, "and the one-shot is gone");
}
