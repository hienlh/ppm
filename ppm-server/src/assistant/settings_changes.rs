//! `/api/assistant/settings-changes`: Settings → PPM Assistant → Changes. The list of settings the Assistant changed,
//! and Undo — the user's own press, so no card: it goes through the same pane routes the tool used, compare-and-set
//! like every write (a value changed since is left alone).
use super::settings_apply::{self as apply, UndoOpts, UndoOutcome};
use super::settings_log as log;
use super::*;
use axum::extract::RawQuery;

/// JavaScript's `Number(text)` for the parts a query string or path segment can reasonably hold.
fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        0.0
    } else {
        t.parse::<f64>().unwrap_or(f64::NAN)
    }
}
fn integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

pub(super) async fn list(State(s): State<Server>, RawQuery(query): RawQuery) -> Reply {
    let limit = crate::basic::query_first(query.as_deref()).get("limit").map(|v| js_number(v)).filter(|n| integer(*n)).map(|n| n as i64).unwrap_or(200);
    api::db(s, move |db| {
        let changes: Vec<Value> = log::list(db, limit, None)?
            .into_iter()
            .map(|mut row| {
                row["undo"] = apply::undo_block_for(db, &row).unwrap_or(Value::Null);
                row
            })
            .collect();
        Ok(api::ok(json!({"enabled":super::settings::settings_tools_on(db)?,"changes":changes})))
    })
    .await
}

pub(super) async fn undo(State(s): State<Server>, Path(raw): Path<String>) -> Reply {
    let n = js_number(&raw);
    if !integer(n) || n < 1.0 {
        return Err(Failure(StatusCode::NOT_FOUND, "Unknown change".into()));
    }
    let route = super::settings_route::in_process(s.clone());
    match apply::undo_setting_change(&s, &route, n as i64, UndoOpts { approval: "user", origin: "ppm", session_id: None }).await? {
        UndoOutcome::Done { row, undone } => Ok(api::ok(json!({"change":row,"undone":undone}))),
        UndoOutcome::Failed { error, block } => Err(Failure(if block.is_some() { StatusCode::CONFLICT } else { StatusCode::NOT_FOUND }, error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_like_javascripts_number() {
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number(" 12 "), 12.0);
        assert!(!integer(js_number("abc")));
        assert!(!integer(js_number("1.5")));
        assert!(!integer(js_number("inf")));
        assert!(integer(js_number("3.0")));
    }
}
