//! One tick of a script schedule (`tick-runner.ts`): its process runs to the end (or to the
//! schedule's timeout), then the state it left is kept — after a failed tick too, so a half-done
//! batch is not done twice. A tick keeps a run row only when it has something to show, a log line or
//! an error, or when it is the first good tick after a failed one: a 15-second schedule that is quiet
//! would otherwise bury its history under empty rows, and the failure would stay "last run" for good.
use super::{launch::launch, state};
use crate::{api, schedules::store, Server};
use serde_json::Value;
use std::time::Duration;

pub async fn run(s: &Server, schedule: &Value) {
    let started = chrono::Utc::now().timestamp_millis();
    let id = schedule["id"].as_i64().unwrap_or(0);
    let name = schedule["name"].as_str().unwrap_or("").to_owned();
    let launched = match launch(s, schedule, None).await {
        Ok(l) => l,
        Err(error) => {
            plog!(Warn, "scheduler", "", "Schedule {id} ({name}) could not run: {error}");
            let _ = api::db(s.clone(), move |db| Ok(store::insert_finished_run(db, id, "error", started, "", Some(&error), None)?)).await;
            return;
        }
    };
    let timeout_ms = schedule["timeout_ms"].as_u64().unwrap_or(300_000);
    let child = launched.child.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
        child.stop(&format!("it ran past its timeout of {} s", (timeout_ms as f64 / 1000.0).round() as u64), Duration::from_secs(5)).await;
    });
    let exit = launched.child.exited().await;
    timer.abort();
    let mut errors: Vec<String> = exit.error.iter().map(|e| launched.mask.mask(e, false)).collect();
    let saved = {
        let state_json = exit.state.clone();
        // A busy database is waited out: a state that is not kept makes the next tick redo its work.
        api::db_retry(s.clone(), super::STATE_SAVE_BUDGET, move |db| {
            // Deleted while it ran: there is no schedule left to keep anything for.
            if store::get(db, id)?.is_none() {
                return Ok(None);
            }
            let saved = match &state_json {
                Some(json) => state::save(db, id, json)?.err(),
                None => None,
            };
            Ok(Some(saved))
        })
        .await
    };
    let save_error = match saved {
        Ok(None) => return,
        Ok(Some(e)) => e,
        Err(failure) => Some(failure.1),
    };
    if let Some(e) = save_error {
        errors.push(format!("ctx.state was not saved: {e}"));
    }
    let error = (!errors.is_empty()).then(|| errors.join("\n"));
    if let Some(e) = &error {
        plog!(Warn, "scheduler", "", "Schedule {id} ({name}) tick failed after {} ms: {}", chrono::Utc::now().timestamp_millis() - started, e.lines().next().unwrap_or(""));
    }
    let (output, lines, cost) = (launched.log.text(), launched.log.count(), launched.cost_usd());
    let _ = api::db_retry(s.clone(), super::STATE_SAVE_BUDGET, move |db| {
        // A quiet tick right after a failed one is kept: it is what tells the list the failure is over.
        let newest_failed = store::runs(db, id, 1)?.first().is_some_and(|r| r["status"] == "error");
        if error.is_none() && lines == 0 && !newest_failed {
            return Ok(());
        }
        store::insert_finished_run(db, id, if error.is_some() { "error" } else { "done" }, started, &output, error.as_deref(), (cost > 0.0).then_some(cost))?;
        Ok(())
    })
    .await;
}
