//! A schedule keeps its fire, its script's state and its notice while another connection holds the database's write
//! lock for 8 s, longer than SQLite used to wait (5 s).
use super::*;
use crate::storage::busy_wait::hold_write_lock;
use std::time::Instant;

const TARGET: &str = "00000000-0000-4000-8000-000000003333";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fire_a_script_state_and_a_notice_are_kept_while_the_database_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    let proj = dir.path().to_string_lossy().into_owned();
    let (fire_id, script_id) = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,timezone,next_fire_at)
             VALUES('watch','*/30 * * * *','claude',?1,'look','session',?2,'UTC','2026-01-01T00:00:00.000Z')",
            rusqlite::params![proj, TARGET],
        )
        .unwrap();
        let fire = db.last_insert_rowid();
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,script,timezone,enabled)
             VALUES('script','*/30 * * * *','claude',?1,'','script','export default async () => {}','UTC',0)",
            [&proj],
        )
        .unwrap();
        (fire, db.last_insert_rowid())
    };
    let schedule = api::db(server.clone(), move |db| Ok(store::get(db, fire_id)?)).await.unwrap().unwrap();

    let held = hold_write_lock(&server.home.join("ppm-rs.db"), Duration::from_secs(8));
    let started = Instant::now();
    let host = super::super::script::ctx::host(server.clone(), json!({"id": script_id}));
    let notice = api::db(server.clone(), |db| {
        let input = crate::notifications::feed::Input {
            kind: "other",
            project: "demo",
            session_id: Some(TARGET),
            schedule_id: None,
            title: "Schedule ran",
            body: "while the database was held",
        };
        Ok(crate::notifications::feed::record(db, &input)?)
    });
    // All three at once, as at :00 and :30, each waiting on the same lock.
    let ((), saved, noticed) = tokio::join!(mark_due(&server, &schedule), host("save".into(), json!({"state": "{\"seen\":3}"})), notice);
    held.join().unwrap();
    assert!(started.elapsed() >= Duration::from_secs(7), "nothing could write before the lock was given back");
    saved.expect("the script's ctx.state is saved");
    noticed.expect("the notice is recorded");

    let (fire, script) = api::db(server.clone(), move |db| Ok((store::get(db, fire_id)?.unwrap(), store::get(db, script_id)?.unwrap())))
        .await
        .unwrap();
    assert_eq!(fire["pending_since"], "2026-01-01T00:00:00.000Z", "the fire is recorded as pending: {fire}");
    let next = chrono::DateTime::parse_from_rfc3339(fire["next_fire_at"].as_str().unwrap()).unwrap();
    assert!(next.with_timezone(&chrono::Utc) > chrono::Utc::now(), "the next fire moved on: {next}");
    use chrono::Timelike;
    assert_eq!(next.second(), 0, "next_fire_at keeps the cron's own time");
    let due = cron::due_at(&fire).unwrap();
    assert_eq!(i64::from(due.second()), cron::fire_offset_secs(&fire), "the scheduler takes it as due after its offset");
    assert_eq!(script["state_json"], "{\"seen\":3}");
}
