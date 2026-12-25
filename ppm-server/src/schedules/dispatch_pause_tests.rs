//! A failure that is the account's (capped, signed out) is not counted toward a pause and never pauses a schedule; the
//! fourth failure that is the schedule's own does, and the pause is told to the project instead of staying silent.
use super::*;
use rusqlite::OptionalExtension;

const CHAT: &str = "00000000-0000-4000-8000-000000004444";
const CAPPED: &str = "Its turn failed: Every claude account is at its usage cap.";
const SIGNED_OUT: &str = "Its turn failed: Claude Code on this computer is signed out.";
const CRASH: &str = "Its turn failed: the provider crashed.";

fn open(server: &Server) -> crate::storage::Db {
    crate::storage::open_known(&server.home, Some(server.db_id)).unwrap()
}

/// A recurring session schedule with a fire waiting, aimed at `CHAT`.
fn insert_schedule(server: &Server, name: &str) -> i64 {
    let db = open(server);
    db.execute(
        "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled,pending_since)
         VALUES(?1,'0 0 1 1 *','claude','/p','ping','session',?2,1,'2026-12-25T00:00:00.000Z')",
        rusqlite::params![name, CHAT],
    )
    .unwrap();
    db.last_insert_rowid()
}

fn row(server: &Server, id: i64) -> Value {
    store::get(&open(server), id).unwrap().unwrap()
}

/// The chat has no project name here, so no note goes to a chat: only the project's manager side runs.
fn chat() -> Chat {
    Chat { session_id: CHAT.into(), project: String::new(), provider: "claude".into() }
}

fn stop_timer(server: &Server) {
    if let Some(t) = server.schedules.dispatch().0.lock().unwrap().backoff.get_mut(CHAT).and_then(|b| b.timer.take()) {
        t.abort();
    }
}

/// The card PPM filed for a paused schedule, once the spawned notice has run.
async fn paused_card(server: &Server, title: &str) -> Option<(String, String)> {
    for _ in 0..100 {
        let found = open(server)
            .query_row("SELECT title, body FROM assistant_cards WHERE title=?1", [title], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .optional()
            .unwrap();
        if found.is_some() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn failures_that_are_the_accounts_are_not_counted_and_never_pause() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "watch");
    for reason in [CAPPED, SIGNED_OUT].iter().cycle().take(10) {
        failed(&server, CHAT, row(&server, id), chat(), (*reason).into(), true).await;
    }
    {
        let g = server.schedules.dispatch().0.lock().unwrap();
        let b = g.backoff.get(CHAT).expect("the chat waits and is tried again");
        assert_eq!(b.failures, 0, "an account problem is not a failure of the schedule");
        assert!(b.account_told, "the user was told once that it waits on the account");
        assert!(b.timer.is_some());
        let at = b.until_ms.expect("a retry time");
        assert!(at > now_ms() + 14 * 60_000 && at <= now_ms() + 15 * 60_000, "tried again in 15 minutes, not sooner");
        assert!(g.waiting.get(CHAT).is_some_and(|w| w.contains(&id)), "the fire still waits for the chat");
    }
    let after = row(&server, id);
    assert!(after["paused_reason"].is_null(), "not paused: {after}");
    assert!(!after["pending_since"].is_null(), "its fire is kept");
    stop_timer(&server);
    // Delivered at last, the chat's slate is clean: a later account problem is told again.
    succeeded(&server, CHAT);
    assert!(server.schedules.dispatch().0.lock().unwrap().backoff.get(CHAT).is_none());
}

#[tokio::test]
async fn an_account_failure_between_the_schedules_own_does_not_count_and_the_fourth_own_one_pauses() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "watch");
    for reason in [CRASH, CAPPED, CRASH, CAPPED, CRASH] {
        failed(&server, CHAT, row(&server, id), chat(), reason.into(), false).await;
    }
    assert_eq!(server.schedules.dispatch().0.lock().unwrap().backoff.get(CHAT).map(|b| b.failures), Some(3), "only the three crashes count");
    assert!(row(&server, id)["paused_reason"].is_null());

    failed(&server, CHAT, row(&server, id), chat(), CRASH.into(), false).await;
    let paused = row(&server, id);
    let why = paused["paused_reason"].as_str().expect("paused by the fourth failure");
    assert!(why.contains("the provider crashed") && why.contains("failed 4 times in a row"), "{why}");
    assert!(paused["pending_since"].is_null(), "its pending fire is given up");
    assert!(server.schedules.dispatch().0.lock().unwrap().backoff.get(CHAT).is_none(), "the wait is over once they pause");
}

#[tokio::test]
async fn a_pause_after_repeated_failures_is_told_to_the_project_with_the_error_and_how_to_resume() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "Morning digest");
    for _ in 0..4 {
        failed(&server, CHAT, row(&server, id), chat(), CRASH.into(), false).await;
    }
    // No manager chat in this project: the notice is a card.
    let (_, body) = paused_card(&server, "Schedule paused: Morning digest").await.expect("a card tells the project");
    assert!(body.contains(&format!("#{id}")) && body.contains("the provider crashed") && body.contains("Settings → Schedules"), "{body}");
}

#[tokio::test]
async fn a_chat_that_can_no_longer_be_reached_pauses_its_schedules_and_tells_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "Evening digest");
    {
        let mut g = server.schedules.dispatch().0.lock().unwrap();
        g.waiting.entry(CHAT.to_owned()).or_default().insert(id);
    }
    pause_all(&server, CHAT, "The chat's conversation is no longer on this machine.").await;
    assert!(row(&server, id)["paused_reason"].as_str().is_some_and(|r| r.contains("no longer on this machine")));
    let (_, body) = paused_card(&server, "Schedule paused: Evening digest").await.expect("a card tells the project");
    assert!(body.contains("no longer on this machine"), "{body}");
}

#[tokio::test]
async fn a_wait_on_the_account_past_six_hours_goes_hourly_tells_the_manager_once_and_never_pauses() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let id = insert_schedule(&server, "watch");
    failed(&server, CHAT, row(&server, id), chat(), CAPPED.into(), false).await;
    {
        let g = server.schedules.dispatch().0.lock().unwrap();
        let b = g.backoff.get(CHAT).unwrap();
        assert!(!b.account_long_told, "not long yet");
        assert!(b.until_ms.unwrap() <= now_ms() + 15 * 60_000, "every 15 minutes at first");
    }
    // Seven hours on: hourly, and the manager hears it (here as a card: the project has no manager chat).
    server.schedules.dispatch().0.lock().unwrap().backoff.get_mut(CHAT).unwrap().account_since = Some(now_ms() - 7 * 3_600_000);
    for _ in 0..3 {
        failed(&server, CHAT, row(&server, id), chat(), CAPPED.into(), false).await;
    }
    {
        let g = server.schedules.dispatch().0.lock().unwrap();
        let b = g.backoff.get(CHAT).unwrap();
        assert!(b.account_long_told);
        assert_eq!(b.failures, 0);
        let at = b.until_ms.unwrap();
        assert!(at > now_ms() + 59 * 60_000 && at <= now_ms() + 60 * 60_000, "tried again in an hour");
    }
    assert!(row(&server, id)["paused_reason"].is_null(), "never paused for the account");
    let (_, body) = paused_card(&server, "Schedule waiting on its account: watch").await.expect("the manager side is told");
    assert!(body.contains(&format!("#{id}")) && body.contains("6 hours"), "{body}");
    // Three long failures, one notice.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cards: i64 = open(&server).query_row("SELECT COUNT(*) FROM assistant_cards WHERE title='Schedule waiting on its account: watch'", [], |r| r.get(0)).unwrap();
    assert_eq!(cards, 1);
    stop_timer(&server);
}
