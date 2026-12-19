//! `api::db` and `api::db_retry`: a closure run against a pooled handle of the server's database on Tokio's blocking
//! pool, timed, and (for `db_retry`) tried again while another connection keeps the database busy.
//!
//! Statements wait up to `LOCK_WAIT` for another connection's write lock (`storage::busy_wait`). A call slower than
//! `SLOW_CALL` is logged with the place it was made and how much of it was spent waiting, which tells a call that held
//! the lock long (little waiting, much time) from one that only waited behind it.
use crate::{api::Failure, storage, Server};
use axum::http::StatusCode;
use std::{
    future::Future,
    panic::Location,
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a statement run through `api::db` waits for another connection's write lock before SQLite gives up.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// A database call that takes longer is logged with where it was made.
const SLOW_CALL: Duration = Duration::from_secs(1);
/// `db_retry`'s first pause after a busy answer; it doubles up to `MAX_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_millis(50);
const MAX_PAUSE: Duration = Duration::from_secs(2);

/// Whether a failure is the database being busy: nothing was changed, so the whole call may run again.
pub(crate) fn is_busy(failure: &Failure) -> bool {
    failure.0 == StatusCode::INTERNAL_SERVER_ERROR && storage::busy_wait::is_busy_message(&failure.1)
}

/// Runs `action` on a pooled handle of the server's database, on the blocking pool.
#[track_caller]
pub(crate) fn db<T: Send + 'static>(
    s: Server,
    action: impl FnOnce(&mut rusqlite::Connection) -> Result<T, Failure> + Send + 'static,
) -> impl Future<Output = Result<T, Failure>> + Send {
    call(s, Location::caller(), LOCK_WAIT, action)
}

/// `db`, run again while the database stays busy, until `budget` has passed since the first try; no try waits for the
/// lock past the budget, so the budget is the longest the call takes. `action` runs from the start each time, so it
/// must be one statement, or one transaction, or reads before a single write: a busy answer then means it changed
/// nothing.
#[track_caller]
pub(crate) fn db_retry<T: Send + 'static>(
    s: Server,
    budget: Duration,
    action: impl Fn(&mut rusqlite::Connection) -> Result<T, Failure> + Send + Sync + 'static,
) -> impl Future<Output = Result<T, Failure>> + Send {
    retry_at(s, Location::caller(), budget, action)
}

/// `db_retry` for a caller that already knows where the call was made (a helper that is itself `#[track_caller]`).
pub(crate) async fn retry_at<T: Send + 'static>(
    s: Server,
    at: &'static Location<'static>,
    budget: Duration,
    action: impl Fn(&mut rusqlite::Connection) -> Result<T, Failure> + Send + Sync + 'static,
) -> Result<T, Failure> {
    let action = Arc::new(action);
    let started = Instant::now();
    let mut pause = FIRST_PAUSE;
    let mut tries = 1u32;
    loop {
        let this_try = action.clone();
        let wait = budget.saturating_sub(started.elapsed()).clamp(Duration::from_millis(1), LOCK_WAIT);
        match call(s.clone(), at, wait, move |db| this_try(db)).await {
            Err(failure) if is_busy(&failure) && started.elapsed() + pause < budget => {
                if tries == 1 {
                    log_info!("db", "database busy at {}:{}, trying again", at.file(), at.line());
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(MAX_PAUSE);
                tries += 1;
            }
            Err(failure) if is_busy(&failure) => {
                log_warn!("db", "database still busy at {}:{} after {} tries in {} ms: {}", at.file(), at.line(), tries, started.elapsed().as_millis(), failure.1);
                return Err(failure);
            }
            done => {
                if tries > 1 {
                    log_info!("db", "database call at {}:{} went through on try {tries} after {} ms", at.file(), at.line(), started.elapsed().as_millis());
                }
                return done;
            }
        }
    }
}

async fn call<T: Send + 'static>(
    s: Server,
    at: &'static Location<'static>,
    lock_wait: Duration,
    action: impl FnOnce(&mut rusqlite::Connection) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let ((out, wrote), waited) = storage::busy_wait::with_limit(lock_wait, || {
            let mut conn = match storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)) {
                Ok(c) => c,
                Err(e) => return (Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())), false),
            };
            let before = conn.total_changes();
            let out = action(&mut conn);
            let wrote = conn.total_changes() != before;
            (out, wrote)
        });
        let took = started.elapsed();
        if took >= SLOW_CALL {
            log_warn!(
                "db",
                "slow database call at {}:{}: {} ms, {} ms of it waiting for another connection's lock{}{}",
                at.file(),
                at.line(),
                took.as_millis(),
                waited.as_millis(),
                if wrote { ", wrote" } else { "" },
                if out.is_err() { ", failed" } else { "" }
            );
        }
        out
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_answer_is_tried_again_another_error_is_not_and_the_budget_bounds_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let busy = || Failure(StatusCode::INTERNAL_SERVER_ERROR, "database is locked".into());

        let tries = Arc::new(AtomicUsize::new(0));
        let counted = tries.clone();
        let out = db_retry(server.clone(), Duration::from_secs(10), move |db| {
            if counted.fetch_add(1, Ordering::SeqCst) < 2 {
                return Err(busy());
            }
            Ok(db.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?)
        })
        .await;
        assert_eq!(out.unwrap(), 1);
        assert_eq!(tries.load(Ordering::SeqCst), 3, "two busy answers, then the call went through");

        let tries = Arc::new(AtomicUsize::new(0));
        let counted = tries.clone();
        let out = db_retry(server.clone(), Duration::from_secs(10), move |_| -> Result<(), Failure> {
            counted.fetch_add(1, Ordering::SeqCst);
            Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "UNIQUE constraint failed: t.v".into()))
        })
        .await;
        assert!(out.is_err());
        assert_eq!(tries.load(Ordering::SeqCst), 1, "only a busy database is tried again");

        let held = storage::busy_wait::hold_write_lock(&server.home.join("ppm-rs.db"), Duration::from_secs(3));
        let started = Instant::now();
        let out = db_retry(server.clone(), Duration::from_secs(1), |db| {
            db.execute("INSERT INTO settings(key,value) VALUES('probe','1')", [])?;
            Ok(())
        })
        .await;
        let took = started.elapsed();
        held.join().unwrap();
        assert!(out.as_ref().is_err_and(is_busy), "{:?}", out.err().map(|f| f.1));
        assert!(took < Duration::from_millis(2500), "a 1 s budget is not stretched by the 30 s lock wait: {took:?}");
    }
}
