//! Keeps `card-files/` and `session-baselines/` from growing without end: their limits (Settings → Storage and the
//! Assistant's settings tool), the prune that runs when the server starts and every day after, and the two routes that
//! change the limits. What leaves, and in which order, is decided in `card_files::retention` and
//! `basic::file_changes::retention`; this file reads the limits and the open cards and chats they need.
use crate::{
    api::{bad, db, ok, Failure, Reply},
    basic::settings_store as store,
    card_files::retention as card_retention,
    basic::file_changes::retention as baseline_retention,
    Server,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::put,
    Router,
};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::{collections::HashSet, path::Path, sync::Mutex, time::Duration};

pub(crate) const CARD_FILES_KEY: &str = "card_files";
pub(crate) const BASELINES_KEY: &str = "session_baselines";

pub(crate) const CARD_DAYS_DEFAULT: i64 = 30;
pub(crate) const CARD_DAYS_MIN: i64 = 3;
pub(crate) const CARD_MB_DEFAULT: i64 = 5 * 1024;
/// One copy may be 500 MB (`CARD_FILE_MAX_BYTES`), so a limit under a gigabyte could never hold two.
pub(crate) const CARD_MB_MIN: i64 = 1024;
pub(crate) const BASELINE_DAYS_DEFAULT: i64 = 30;
pub(crate) const BASELINE_DAYS_MIN: i64 = 7;
pub(crate) const BASELINE_MB_MIN: i64 = 256;
pub(crate) const DAYS_MAX: i64 = 3650;
pub(crate) const MB_MAX: i64 = 1_048_576;

/// How long after the server starts the first prune runs, so it does not compete with start-up.
const START_DELAY_MS: u64 = 20_000;
const DAY_MS: u64 = 86_400_000;

static CARD_PRUNE: Mutex<()> = Mutex::new(());
static BASELINE_PRUNE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardLimits {
    pub days: i64,
    pub max_mb: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BaselineLimits {
    pub days: i64,
    /// `None`: no size limit, only the days.
    pub max_mb: Option<i64>,
}

fn whole(v: &Value) -> Option<i64> {
    v.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64)
}

/// The stored limits, each held to its floor and ceiling: a value written by hand below the floor never wipes the folder.
pub(crate) fn card_limits_from(stored: Option<&Value>) -> CardLimits {
    let pick = |field: &str, default: i64, min: i64, max: i64| stored.and_then(|v| whole(&v[field])).map_or(default, |n| n.clamp(min, max));
    CardLimits {
        days: pick("retention_days", CARD_DAYS_DEFAULT, CARD_DAYS_MIN, DAYS_MAX),
        max_mb: pick("max_size_mb", CARD_MB_DEFAULT, CARD_MB_MIN, MB_MAX),
    }
}

pub(crate) fn baseline_limits_from(stored: Option<&Value>) -> BaselineLimits {
    BaselineLimits {
        days: stored.and_then(|v| whole(&v["retention_days"])).map_or(BASELINE_DAYS_DEFAULT, |n| n.clamp(BASELINE_DAYS_MIN, DAYS_MAX)),
        max_mb: stored.and_then(|v| whole(&v["max_size_mb"])).map(|n| n.clamp(BASELINE_MB_MIN, MB_MAX)),
    }
}

pub(crate) fn read_limits(c: &Connection) -> rusqlite::Result<(CardLimits, BaselineLimits)> {
    Ok((card_limits_from(store::get(c, CARD_FILES_KEY)?.as_ref()), baseline_limits_from(store::get(c, BASELINES_KEY)?.as_ref())))
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The ids of the files cards show that are not closed. A card is closed once answered or withdrawn; anything else
/// (open, snoozed, waiting) still shows its files.
pub(crate) fn open_card_file_ids(c: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = c.prepare("SELECT payload_json FROM assistant_cards WHERE status NOT IN ('answered','dismissed') AND payload_json LIKE '%\"files\"%'")?;
    let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
    let mut ids = HashSet::new();
    for row in rows {
        let Some(text) = row? else { continue };
        let Ok(payload) = serde_json::from_str::<Value>(&text) else { continue };
        for file in payload["files"].as_array().into_iter().flatten() {
            if let Some(id) = file["id"].as_str() {
                ids.insert(id.to_owned());
            }
        }
    }
    Ok(ids)
}

/// Prunes `card-files/` by the stored limits and the cards that are open now.
pub(crate) async fn prune_card_files_now(s: &Server) -> card_retention::Report {
    let read = db(s.clone(), |c| Ok((read_limits(c)?.0, open_card_file_ids(c)?))).await;
    let (limits, open) = match read {
        Ok(pair) => pair,
        Err(e) => {
            log_warn!("storage-retention", "card files not pruned, the settings or cards could not be read: {}", e.1);
            return card_retention::Report::default();
        }
    };
    let home = s.home.clone();
    tokio::task::spawn_blocking(move || {
        let _one_at_a_time = CARD_PRUNE.lock().unwrap_or_else(|p| p.into_inner());
        let limits = card_retention::Limits { ttl_ms: limits.days.saturating_mul(86_400_000), max_bytes: (limits.max_mb as u64).saturating_mul(1024 * 1024) };
        card_retention::prune(&home, &open, now_ms(), &limits)
    })
    .await
    .unwrap_or_default()
}

/// Drops the work notes of batches closed over 30 days ago. A spec whose folder is gone closed at its last note.
pub(crate) async fn prune_work_notes_now(s: &Server) {
    match prune_work_notes(s).await {
        Ok(0) => {}
        Ok(rows) => log_info!("storage-retention", "work notes: removed {rows} old notes"),
        Err(e) => log_warn!("storage-retention", "work notes not pruned: {}", e.1),
    }
}

/// Lists, then reads the spec files off the database, then deletes: a slow disk never holds the database.
async fn prune_work_notes(s: &Server) -> Result<usize, crate::api::Failure> {
    let batches = db(s.clone(), |c| Ok(crate::work_notes::stored(c)?)).await?;
    let spec = s.clone();
    let checked = tokio::task::spawn_blocking(move || {
        batches
            .into_iter()
            .map(|batch| {
                let closed = (batch.kind == "spec").then(|| spec_closed_at(&spec, &batch.path, &batch.reference)).flatten();
                (batch, closed)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| crate::api::Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db(s.clone(), move |c| {
        let mut gone = 0;
        for (batch, closed) in &checked {
            gone += crate::work_notes::drop_closed(c, batch, *closed, now_ms())?;
        }
        Ok(gone)
    })
    .await
}

fn spec_closed_at(s: &Server, path: &str, slug: &str) -> Option<i64> {
    let project = std::path::Path::new(path);
    if project.join("specs").join(slug).is_dir() {
        crate::specs::closed_at(s, path, slug)
    } else {
        // The project folder itself being away (an unmounted drive) says nothing about the spec.
        project.is_dir().then_some(0)
    }
}

/// Prunes `session-baselines/` by the stored limits; a chat PPM has open is never pruned.
pub(crate) async fn prune_baselines_now(s: &Server) -> baseline_retention::Report {
    let limits = match db(s.clone(), |c| Ok(read_limits(c)?.1)).await {
        Ok(limits) => limits,
        Err(e) => {
            log_warn!("storage-retention", "session baselines not pruned, the settings could not be read: {}", e.1);
            return baseline_retention::Report::default();
        }
    };
    let (home, chats) = (s.home.clone(), s.chats.clone());
    tokio::task::spawn_blocking(move || {
        let _one_at_a_time = BASELINE_PRUNE.lock().unwrap_or_else(|p| p.into_inner());
        let open = |id: &str| chats.session_live(id).is_some();
        baseline_retention::prune(&home, &open, now_ms(), limits.days, limits.max_mb.map(|mb| (mb as u64).saturating_mul(1024 * 1024)))
    })
    .await
    .unwrap_or_default()
}

pub(crate) async fn run_once(s: &Server) {
    prune_work_notes_now(s).await;
    let cards = prune_card_files_now(s).await;
    if cards.removed > 0 {
        log_info!("storage-retention", "card files: removed {} ({:.1} MB freed)", cards.removed, cards.freed as f64 / 1_048_576.0);
    }
    let baselines = prune_baselines_now(s).await;
    if baselines.removed > 0 {
        log_info!("storage-retention", "session baselines: removed {} sessions ({:.1} MB freed)", baselines.removed, baselines.freed as f64 / 1_048_576.0);
    }
}

/// A prune shortly after the server starts, then one a day. `PPM_STORAGE_RETENTION_INTERVAL_MS` shortens the day for tests.
pub(crate) async fn schedule(s: Server) {
    let interval_ms = std::env::var("PPM_STORAGE_RETENTION_INTERVAL_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(DAY_MS).max(50);
    schedule_every(s, START_DELAY_MS.min(interval_ms), interval_ms).await;
}

async fn schedule_every(s: Server, first_after_ms: u64, interval_ms: u64) {
    tokio::time::sleep(Duration::from_millis(first_after_ms)).await;
    loop {
        run_once(&s).await;
        tokio::time::sleep(Duration::from_millis(interval_ms)).await;
    }
}

// ---- what Settings → Storage shows

pub(crate) fn card_files_overview(home: &Path, limits: CardLimits) -> Value {
    let entries = card_retention::scan(home, now_ms());
    json!({
        "path": home.join("card-files").to_string_lossy(),
        "retention_days": limits.days,
        "max_size_mb": limits.max_mb,
        "sizeBytes": entries.iter().map(|e| e.bytes).sum::<u64>(),
        "fileCount": entries.len(),
        "oldestTs": entries.iter().map(|e| e.at_ms).min(),
    })
}

pub(crate) fn baselines_overview(home: &Path, limits: BaselineLimits) -> Value {
    let dirs = baseline_retention::scan(home);
    json!({
        "path": home.join("session-baselines").to_string_lossy(),
        "retention_days": limits.days,
        "max_size_mb": limits.max_mb,
        "sizeBytes": dirs.iter().map(|d| d.bytes).sum::<u64>(),
        "sessionCount": dirs.len(),
        "oldestTs": dirs.iter().map(|d| d.last_ms).min(),
    })
}

// ---- changing the limits

pub(crate) fn routes() -> Router<Server> {
    Router::new().route("/api/settings/card-files", put(put_card_files)).route("/api/settings/session-baselines", put(put_baselines))
}

fn body_object(body: &Bytes) -> Result<Map<String, Value>, Failure> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(bad("Body must be an object")),
    }
}

/// A field left out keeps its value; one sent that is not a whole number in range is refused with what the range is.
fn field(body: &Map<String, Value>, name: &str, current: i64, min: i64, max: i64) -> Result<i64, Failure> {
    match body.get(name) {
        None => Ok(current),
        Some(v) => whole(v).filter(|n| (min..=max).contains(n)).ok_or_else(|| bad(format!("{name} must be a whole number from {min} to {max}"))),
    }
}

fn reject_unknown(body: &Map<String, Value>) -> Result<(), Failure> {
    match body.keys().find(|k| !matches!(k.as_str(), "retention_days" | "max_size_mb")) {
        Some(k) => Err(bad(format!("Unknown field {k}"))),
        None => Ok(()),
    }
}

async fn put_card_files(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let body = body_object(&body)?;
    reject_unknown(&body)?;
    let limits = db(s.clone(), move |c| {
        let current = read_limits(c)?.0;
        let next = CardLimits {
            days: field(&body, "retention_days", current.days, CARD_DAYS_MIN, DAYS_MAX)?,
            max_mb: field(&body, "max_size_mb", current.max_mb, CARD_MB_MIN, MB_MAX)?,
        };
        store::put(c, CARD_FILES_KEY, &json!({"retention_days": next.days, "max_size_mb": next.max_mb}))?;
        Ok(next)
    })
    .await?;
    // A lower limit takes effect now, as the session trace's does.
    prune_card_files_now(&s).await;
    let home = s.home.clone();
    let overview = tokio::task::spawn_blocking(move || card_files_overview(&home, limits)).await.map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    store::announce(&s, &headers, "card-files");
    Ok(ok(overview))
}

async fn put_baselines(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let body = body_object(&body)?;
    reject_unknown(&body)?;
    let limits = db(s.clone(), move |c| {
        let current = read_limits(c)?.1;
        let days = field(&body, "retention_days", current.days, BASELINE_DAYS_MIN, DAYS_MAX)?;
        // The size limit is optional: `null` takes it off.
        let max_mb = match body.get("max_size_mb") {
            None => current.max_mb,
            Some(Value::Null) => None,
            Some(_) => Some(field(&body, "max_size_mb", 0, BASELINE_MB_MIN, MB_MAX)?),
        };
        store::put(c, BASELINES_KEY, &json!({"retention_days": days, "max_size_mb": max_mb}))?;
        Ok(BaselineLimits { days, max_mb })
    })
    .await?;
    prune_baselines_now(&s).await;
    let home = s.home.clone();
    let overview = tokio::task::spawn_blocking(move || baselines_overview(&home, limits)).await.map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    store::announce(&s, &headers, "session-baselines");
    Ok(ok(overview))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE assistant_cards(id TEXT PRIMARY KEY, status TEXT NOT NULL, payload_json TEXT);",
        )
        .unwrap();
        db
    }

    fn card(db: &Connection, id: &str, status: &str, payload: Option<Value>) {
        db.execute("INSERT INTO assistant_cards(id,status,payload_json) VALUES(?1,?2,?3)", rusqlite::params![id, status, payload.map(|p| p.to_string())]).unwrap();
    }

    #[test]
    fn the_defaults_keep_what_the_code_kept_before_the_settings_existed() {
        let (cards, baselines) = read_limits(&scratch()).unwrap();
        assert_eq!(cards, CardLimits { days: 30, max_mb: 5120 });
        assert_eq!(baselines, BaselineLimits { days: 30, max_mb: None });
    }

    #[test]
    fn a_stored_value_below_its_floor_is_raised_to_it_and_one_above_the_ceiling_lowered() {
        let low = json!({"retention_days": 0, "max_size_mb": 1});
        assert_eq!(card_limits_from(Some(&low)), CardLimits { days: CARD_DAYS_MIN, max_mb: CARD_MB_MIN });
        assert_eq!(baseline_limits_from(Some(&low)), BaselineLimits { days: BASELINE_DAYS_MIN, max_mb: Some(BASELINE_MB_MIN) });
        let high = json!({"retention_days": 99_999, "max_size_mb": 99_999_999});
        assert_eq!(card_limits_from(Some(&high)), CardLimits { days: DAYS_MAX, max_mb: MB_MAX });
        let junk = json!({"retention_days": "soon", "max_size_mb": 1.5});
        assert_eq!(card_limits_from(Some(&junk)), CardLimits { days: 30, max_mb: 5120 });
    }

    #[test]
    fn a_baseline_size_limit_stored_as_null_is_off() {
        let off = json!({"retention_days": 45, "max_size_mb": null});
        assert_eq!(baseline_limits_from(Some(&off)), BaselineLimits { days: 45, max_mb: None });
    }

    #[test]
    fn files_of_cards_that_are_not_closed_are_the_open_ones() {
        let db = scratch();
        let files = |id: &str| json!({"files": [{"id": id, "name": "a.mp4"}]});
        card(&db, "c1", "open", Some(files("aa")));
        card(&db, "c2", "answered", Some(files("bb")));
        card(&db, "c3", "dismissed", Some(files("cc")));
        card(&db, "c4", "snoozed", Some(files("dd")));
        card(&db, "c5", "open", None);
        card(&db, "c6", "open", Some(json!({"images": ["x"]})));
        card(&db, "c7", "open", Some(json!({"files": [{"name": "no id"}, {"id": "ee"}]})));
        let open = open_card_file_ids(&db).unwrap();
        let mut ids: Vec<&str> = open.iter().map(String::as_str).collect();
        ids.sort();
        assert_eq!(ids, vec!["aa", "dd", "ee"]);
    }

    #[test]
    fn the_overviews_count_what_is_on_disk_and_name_the_oldest() {
        let home = tempfile::tempdir().unwrap();
        let cards = home.path().join("card-files");
        std::fs::create_dir_all(&cards).unwrap();
        let id = "ab".repeat(16);
        std::fs::write(cards.join(format!("{id}.bin")), vec![0u8; 10]).unwrap();
        std::fs::write(cards.join(format!("{id}.smooth.mp4")), vec![0u8; 4]).unwrap();
        let o = card_files_overview(home.path(), CardLimits { days: 30, max_mb: 5120 });
        assert_eq!((o["sizeBytes"].clone(), o["fileCount"].clone(), o["retention_days"].clone()), (json!(14), json!(1), json!(30)));
        assert!(o["oldestTs"].as_i64().is_some());

        let none = baselines_overview(home.path(), BaselineLimits { days: 30, max_mb: None });
        assert_eq!((none["sizeBytes"].clone(), none["sessionCount"].clone(), none["max_size_mb"].clone(), none["oldestTs"].clone()), (json!(0), json!(0), Value::Null, Value::Null));
    }

    const DAY_SECS: u64 = 86_400;

    /// A card file `<id>.bin` with its sidecar, last written `age_days` ago.
    fn card_file(home: &Path, id: &str, age_days: u64) {
        let dir = home.join("card-files");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.bin")), vec![1u8; 16]).unwrap();
        std::fs::write(dir.join(format!("{id}.json")), json!({"id": id, "sha256": id}).to_string()).unwrap();
        let at = std::time::SystemTime::now() - Duration::from_secs(age_days * DAY_SECS);
        std::fs::File::options().write(true).open(dir.join(format!("{id}.bin"))).unwrap().set_modified(at).unwrap();
    }

    fn present(home: &Path, id: &str) -> bool {
        home.join("card-files").join(format!("{id}.bin")).exists()
    }

    fn baseline_dir(home: &Path, id: &str, age_days: u64) {
        let file = home.join("session-baselines").join(id).join("history").join("a.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"{}\n").unwrap();
        let at = std::time::SystemTime::now() - Duration::from_secs(age_days * DAY_SECS);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(at).unwrap();
    }

    async fn file_card(s: &Server, id: &'static str, status: &'static str, file_id: String) {
        db(s.clone(), move |c| {
            c.execute(
                "INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,wake,created_at,updated_at) VALUES(?1,'needs_decision','t','b',?2,?3,'none',1,1)",
                rusqlite::params![id, json!({"files": [{"id": file_id}]}).to_string(), status],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_run_drops_the_files_of_closed_cards_past_the_days_and_keeps_an_open_cards_for_longer() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let (closed, open, unnamed, recent) = ("a1".repeat(16), "b2".repeat(16), "c3".repeat(16), "d4".repeat(16));
        // 40 days old against the default 30: the closed card's and the unnamed file go; the open card's is within 45.
        card_file(home.path(), &closed, 40);
        card_file(home.path(), &open, 40);
        card_file(home.path(), &unnamed, 40);
        card_file(home.path(), &recent, 1);
        file_card(&s, "card-closed", "answered", closed.clone()).await;
        file_card(&s, "card-open", "open", open.clone()).await;
        baseline_dir(home.path(), "chat-old", 60);
        baseline_dir(home.path(), "chat-new", 2);

        run_once(&s).await;

        assert!(!present(home.path(), &closed) && !present(home.path(), &unnamed));
        assert!(present(home.path(), &open) && present(home.path(), &recent));
        assert!(!home.path().join("card-files").join(format!("{closed}.json")).exists(), "the sidecar goes with the copy");
        assert!(!home.path().join("session-baselines").join("chat-old").exists());
        assert!(home.path().join("session-baselines").join("chat-new").exists());
    }

    #[tokio::test]
    async fn the_schedule_prunes_at_start_and_again_every_interval() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let (first, second) = ("e5".repeat(16), "f6".repeat(16));
        card_file(home.path(), &first, 40);
        let task = tokio::spawn(schedule_every(s.clone(), 10, 100));
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(!present(home.path(), &first), "the first run is at start, not a day later");
        // Something that grew old since: gone at a later run.
        card_file(home.path(), &second, 40);
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!present(home.path(), &second), "and it runs again");
        task.abort();
    }

    #[tokio::test]
    async fn saving_a_lower_card_file_limit_prunes_now_and_a_value_under_the_floor_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let old = "a7".repeat(16);
        card_file(home.path(), &old, 5);

        let refused = put_card_files(State(s.clone()), HeaderMap::new(), Bytes::from(r#"{"retention_days":2}"#)).await;
        assert_eq!(refused.unwrap_err().0, StatusCode::BAD_REQUEST);
        assert!(present(home.path(), &old));

        put_card_files(State(s.clone()), HeaderMap::new(), Bytes::from(r#"{"retention_days":3}"#)).await.unwrap();
        assert!(!present(home.path(), &old), "5 days old against a 3-day limit");
        let stored = db(s.clone(), |c| Ok(read_limits(c)?)).await.unwrap();
        assert_eq!(stored.0, CardLimits { days: 3, max_mb: 5120 }, "a field left out keeps its value");
    }

    #[tokio::test]
    async fn the_baseline_size_limit_is_set_and_taken_off_with_null() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        put_baselines(State(s.clone()), HeaderMap::new(), Bytes::from(r#"{"max_size_mb":2048}"#)).await.unwrap();
        assert_eq!(db(s.clone(), |c| Ok(read_limits(c)?)).await.unwrap().1, BaselineLimits { days: 30, max_mb: Some(2048) });
        let too_small = put_baselines(State(s.clone()), HeaderMap::new(), Bytes::from(r#"{"max_size_mb":10}"#)).await;
        assert_eq!(too_small.unwrap_err().0, StatusCode::BAD_REQUEST);
        put_baselines(State(s.clone()), HeaderMap::new(), Bytes::from(r#"{"max_size_mb":null}"#)).await.unwrap();
        assert_eq!(db(s.clone(), |c| Ok(read_limits(c)?)).await.unwrap().1, BaselineLimits { days: 30, max_mb: None });
        let week = put_baselines(State(s), HeaderMap::new(), Bytes::from(r#"{"retention_days":6}"#)).await;
        assert_eq!(week.unwrap_err().0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn a_body_field_must_be_a_whole_number_in_range_and_an_absent_one_keeps_its_value() {
        let body: Map<String, Value> = serde_json::from_value(json!({"retention_days": 10, "max_size_mb": 12.5})).unwrap();
        assert_eq!(field(&body, "retention_days", 30, 3, 3650).ok(), Some(10));
        assert!(field(&body, "max_size_mb", 5120, 1024, 100).is_err());
        assert_eq!(field(&body, "missing", 7, 1, 9).ok(), Some(7));
        let below: Map<String, Value> = serde_json::from_value(json!({"retention_days": 2})).unwrap();
        assert!(field(&below, "retention_days", 30, 3, 3650).is_err());
        assert!(reject_unknown(&serde_json::from_value(json!({"retention_days": 5, "other": 1})).unwrap()).is_err());
    }
}
