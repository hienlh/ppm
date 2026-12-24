//! The reserve end to end through the pick paths: a new chat, a live chat, a one-shot and the fallback choice.
use super::*;

/// 2026-12-08 10:00Z, in a week that resets 2026-12-14 (so its last two days begin 2026-12-12 00:00Z).
const MID_WEEK: i64 = 1_796_724_000_000;
/// 2026-12-12 06:00Z: six hours into the week's last two days.
const WINDOW_OPEN: i64 = 1_797_055_200_000;

fn weekly(used: f64) -> Value {
    json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-14T00:00:00Z"}})
}

/// One Codex account `c0` with its daily guard off and no reserve set (the default), at `used` of the week.
fn server_without_reserve(dir: &std::path::Path, now: i64, used: f64) -> Server {
    let server = crate::test_server(dir);
    server.account_codex.set_clock(now);
    seed_codex_guarded(&server, "c0", std::path::Path::new("/homes/c0"), false);
    server.account_codex.set_quota("c0", weekly(used));
    server
}

/// Sets account `account`'s reserve the way the user's own setting does.
fn set_reserve(server: &Server, account: &str, percent: u64) {
    let db = server._db_anchor.lock().unwrap();
    let mut a = store::account(&db, "codex", account).unwrap().unwrap();
    codex_reserve::apply_patch(&mut a, &json!({"percent": percent})).unwrap();
    store::update(&db, "codex", &a).unwrap();
}

/// `server_without_reserve` with a 30% reserve on `c0`, so only the reserve can hold anything back.
fn server_at(dir: &std::path::Path, now: i64, used: f64) -> Server {
    let server = server_without_reserve(dir, now, used);
    set_reserve(&server, "c0", 30);
    server
}

/// A chat row plus the kind its creator declared (`None`: nothing declared, as for a chat a person opened).
fn chat(server: &Server, id: &str, kind: Option<(&str, &str)>) {
    let db = server._db_anchor.lock().unwrap();
    db.execute("INSERT INTO chat_sessions(id,title,created) VALUES(?1,'t','now')", [id]).unwrap();
    if let Some((kind, origin)) = kind {
        chat_work_kind::record(&db, id, kind, origin, None).unwrap();
    }
}

const REFUSED: &str = "Codex reserve reached: 75% of the week used.";

/// Nobody set a reserve: however much of the week is used, no chat is refused, moved off its account, rerouted, or
/// told anything about a reserve, whatever kind of work it declared.
#[tokio::test]
async fn with_no_reserve_set_nothing_is_refused_moved_or_told() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_without_reserve(dir.path(), MID_WEEK, 0.99);
    seed_codex_guarded(&server, "c1", std::path::Path::new("/homes/c1"), false);
    server.account_codex.set_quota("c1", weekly(0.10));
    for (id, kind) in [("code", Some(("code", "ai"))), ("ops", Some(("ops", "ai"))), ("media", Some(("media", "ai"))), ("mine", None)] {
        chat(&server, id, kind);
        let db = server._db_anchor.lock().unwrap();
        bind(&db, id, "codex", "c0").unwrap();
    }
    let login = |id: &str| session_login(server.clone(), id.to_owned(), "codex");
    for id in ["code", "ops", "media", "mine"] {
        assert_eq!(login(id).await.unwrap(), Some(("c0".into(), "/homes/c0".into())), "{id} stays on its account");
        assert_eq!(codex_turn_guard(server.clone(), id.to_owned()).await.unwrap(), None, "{id}: the live turn check is silent");
        assert_eq!(codex_reserve_notice(server.clone(), id.to_owned()).await, None, "{id}: no notice about a reserve");
    }
    // A new chat and a one-shot, choosing among the accounts, may use the account that is nearly full.
    server.account_codex.set_quota("c1", weekly(0.99));
    chat(&server, "fresh", Some(("code", "ai")));
    assert!(session_login(server.clone(), "fresh".into(), "codex").await.unwrap().is_some());
    assert!(codex_one_shot_pick(server.clone(), None).await.unwrap().is_some());
    assert!(!codex_reserve::any_account_has_one(&server._db_anchor.lock().unwrap()));
}

/// Setting a reserve on one account turns it on for that account only.
#[tokio::test]
async fn a_reserve_on_one_account_holds_back_only_that_account() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_without_reserve(dir.path(), MID_WEEK, 0.75);
    seed_codex_guarded(&server, "c1", std::path::Path::new("/homes/c1"), false);
    server.account_codex.set_quota("c1", weekly(0.75));
    chat(&server, "on-c0", Some(("code", "ai")));
    chat(&server, "on-c1", Some(("code", "ai")));
    {
        let db = server._db_anchor.lock().unwrap();
        bind(&db, "on-c0", "codex", "c0").unwrap();
        bind(&db, "on-c1", "codex", "c1").unwrap();
    }
    set_reserve(&server, "c0", 30);
    assert!(codex_reserve::any_account_has_one(&server._db_anchor.lock().unwrap()));
    let on_c1 = Some(("c1".to_owned(), "/homes/c1".to_owned()));
    // c0 has a reserve and is past its line, so its ordinary chat moves to c1, which has none; c1's own chat stays.
    assert_eq!(session_login(server.clone(), "on-c0".into(), "codex").await.unwrap(), on_c1);
    assert_eq!(session_login(server.clone(), "on-c1".into(), "codex").await.unwrap(), on_c1);
    // With a reserve on c1 as well, both are past their line and there is nowhere to go: refused.
    set_reserve(&server, "c1", 30);
    assert!(session_login(server.clone(), "on-c1".into(), "codex").await.is_err());
    // A patch of 0 puts one account back off, and the chat is not held back any more.
    set_reserve(&server, "c1", 0);
    assert_eq!(session_login(server.clone(), "on-c1".into(), "codex").await.unwrap(), on_c1);
    set_reserve(&server, "c0", 0);
    assert!(!codex_reserve::any_account_has_one(&server._db_anchor.lock().unwrap()));
}

#[tokio::test]
async fn an_ordinary_chat_is_refused_past_the_reserve_line_and_others_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    chat(&server, "code", Some(("code", "ai")));
    chat(&server, "media", Some(("media", "ai")));
    chat(&server, "mine", None);
    chat(&server, "mine-declared", Some(("code", "user")));
    let login = |id: &str| session_login(server.clone(), id.to_owned(), "codex");
    let refused = login("code").await.unwrap_err();
    assert!(refused.1.starts_with(REFUSED) && refused.1.contains("Start it on Claude"), "{}", refused.1);
    assert_eq!(login("media").await.unwrap(), Some(("c0".into(), "/homes/c0".into())), "reserved work may spend the reserve");
    assert_eq!(login("mine").await.unwrap(), Some(("c0".into(), "/homes/c0".into())), "a chat the user opened is never blocked");
    assert_eq!(login("mine-declared").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));
}

#[tokio::test]
async fn below_the_line_an_ordinary_chat_runs_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.69);
    chat(&server, "code", Some(("code", "ai")));
    assert_eq!(session_login(server.clone(), "code".into(), "codex").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));
    server.account_codex.set_quota("c0", weekly(0.70));
    // The chat is bound to c0 now; at the line it lets go and, with no other account, is refused.
    let refused = session_login(server.clone(), "code".into(), "codex").await.unwrap_err();
    assert!(refused.1.starts_with("Codex reserve reached: 70%"), "{}", refused.1);
}

/// The live-turn check does not judge the reserve (it cannot move a chat): that is left to `session_login`, which
/// runs at every turn, so an ordinary chat over the line moves to an account below it, or is refused when none is.
#[tokio::test]
async fn a_live_turn_leaves_the_reserve_to_the_login_which_can_move_the_chat() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    for id in ["code", "media", "mine"] {
        chat(&server, id, match id { "code" => Some(("review", "ai")), "media" => Some(("script", "ai")), _ => None });
        let db = server._db_anchor.lock().unwrap();
        bind(&db, id, "codex", "c0").unwrap();
    }
    let check = |id: &str| codex_turn_guard(server.clone(), id.to_owned());
    for id in ["code", "media", "mine", "unbound"] {
        assert_eq!(check(id).await.unwrap(), None, "{id}: the turn check says nothing about the reserve");
    }
    // The login that follows it holds the ordinary chat back, with no other account to go to.
    let refused = session_login(server.clone(), "code".into(), "codex").await.unwrap_err();
    assert!(refused.1.starts_with(REFUSED), "{}", refused.1);
    assert!(session_login(server.clone(), "media".into(), "codex").await.unwrap().is_some());
}

/// Two Codex accounts, A over its line and B under it: an ordinary chat bound to A moves to B at its next turn, and
/// a chat a person opened stays where it is.
#[tokio::test]
async fn an_ordinary_chat_over_the_line_moves_to_an_account_below_it() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    seed_codex_guarded(&server, "c1", std::path::Path::new("/homes/c1"), false);
    server.account_codex.set_quota("c1", weekly(0.20));
    for (id, kind) in [("code", Some(("code", "ai"))), ("mine", None)] {
        chat(&server, id, kind);
        let db = server._db_anchor.lock().unwrap();
        bind(&db, id, "codex", "c0").unwrap();
    }
    assert_eq!(session_login(server.clone(), "code".into(), "codex").await.unwrap(), Some(("c1".into(), "/homes/c1".into())));
    assert_eq!(session_login(server.clone(), "mine".into(), "codex").await.unwrap(), Some(("c0".into(), "/homes/c0".into())));
}

#[tokio::test]
async fn a_one_shot_is_ordinary_work_and_names_the_reserve_when_nothing_else_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    let refused = codex_one_shot_pick(server.clone(), None).await.unwrap_err();
    assert_eq!(refused.code, "NO_ACCOUNT");
    assert!(refused.message.starts_with(REFUSED), "{}", refused.message);
    server.account_codex.set_quota("c0", weekly(0.5));
    assert_eq!(codex_one_shot_pick(server.clone(), None).await, Ok(Some(("c0".into(), "/homes/c0".into()))));
}

#[tokio::test]
async fn a_percent_of_zero_switches_the_reserve_off_and_a_higher_one_holds_back_sooner() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    chat(&server, "code", Some(("code", "ai")));
    let set = |percent: u64| {
        let db = server._db_anchor.lock().unwrap();
        let mut a = store::account(&db, "codex", "c0").unwrap().unwrap();
        codex_reserve::apply_patch(&mut a, &json!({"percent": percent})).unwrap();
        store::update(&db, "codex", &a).unwrap();
    };
    set(0);
    assert!(session_login(server.clone(), "code".into(), "codex").await.unwrap().is_some());
    set(40);
    server.account_codex.set_quota("c0", weekly(0.61));
    let refused = session_login(server.clone(), "code".into(), "codex").await.unwrap_err();
    assert!(refused.1.contains("The last 40%"), "{}", refused.1);
}

/// The waiver is decided once, from the first reading inside the last two days: half the week used then lets ordinary
/// work spend the rest, and the answer is not taken back when it has.
#[tokio::test]
async fn the_waiver_latches_on_the_first_reading_in_the_last_two_days() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), WINDOW_OPEN, 0.5);
    chat(&server, "code", Some(("code", "ai")));
    assert!(session_login(server.clone(), "code".into(), "codex").await.unwrap().is_some());
    server.account_codex.set_quota("c0", weekly(0.95));
    assert!(session_login(server.clone(), "code".into(), "codex").await.unwrap().is_some(), "still waived at 95%");
    assert_eq!(codex_turn_guard(server.clone(), "code".into()).await.unwrap(), None);

    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), WINDOW_OPEN, 0.8);
    chat(&server, "code", Some(("code", "ai")));
    assert!(session_login(server.clone(), "code".into(), "codex").await.is_err(), "20% left when the window opens: not waived");
}

/// Before the window opens nothing is waived, however little of the week is left.
#[tokio::test]
async fn before_the_last_two_days_the_reserve_is_not_waived() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), WINDOW_OPEN - 24 * 60 * 60 * 1000, 0.9);
    chat(&server, "code", Some(("code", "ai")));
    assert!(session_login(server.clone(), "code".into(), "codex").await.is_err());
}

/// A chat the user opened is told once a day, never stopped, when its account passes the line; no other chat is
/// told, and nothing is said below the line.
#[tokio::test]
async fn a_chat_the_user_opened_is_told_once_a_day_and_never_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    chat(&server, "mine", None);
    chat(&server, "mine-declared", Some(("code", "user")));
    chat(&server, "code", Some(("code", "ai")));
    chat(&server, "media", Some(("media", "ai")));
    for id in ["mine", "mine-declared", "code", "media"] {
        let db = server._db_anchor.lock().unwrap();
        bind(&db, id, "codex", "c0").unwrap();
    }
    let notice = |id: &str| codex_reserve_notice(server.clone(), id.to_owned());
    let first = notice("mine").await.expect("told the first time");
    assert!(first.contains("75%") && first.contains("nothing is stopped"), "{first}");
    assert_eq!(notice("mine").await, None, "once a day");
    assert!(notice("mine-declared").await.is_some(), "each chat has its own day");
    assert_eq!(notice("code").await, None, "an AI-made ordinary chat is held back, not told");
    assert_eq!(notice("media").await, None);
    assert_eq!(notice("unbound").await, None);
    // The chat is never refused, whatever it was told.
    assert!(session_login(server.clone(), "mine".into(), "codex").await.unwrap().is_some());
    assert_eq!(codex_turn_guard(server.clone(), "mine".into()).await.unwrap(), None);
    // The next UTC day it is told again, and below the line it is told nothing.
    server.account_codex.set_clock(MID_WEEK + 24 * 60 * 60 * 1000);
    assert!(notice("mine").await.is_some());
    server.account_codex.set_quota("c0", weekly(0.40));
    assert_eq!(notice("mine-declared").await, None);
}

/// The Daily guard's pre-flights (ppm/232) keep the reserve: a new chat is checked with the class its creator declared
/// (`create_session`), an existing one with the class it was recorded with (`send_to_session`), so ordinary work past
/// the line is refused before anything is made or sent, and reserved work or a chat the user opened is not.
#[tokio::test]
async fn the_first_turn_pre_flights_hold_ordinary_work_to_the_reserve() {
    use codex_reserve::WorkClass;
    let dir = tempfile::tempdir().unwrap();
    let server = server_at(dir.path(), MID_WEEK, 0.75);
    let (name, why) = cold_refusal_for(&server, "codex", "new-chat", WorkClass::Ordinary).await.unwrap().expect("ordinary work is refused");
    assert_eq!(name, "Codex");
    assert!(why.starts_with(REFUSED), "{why}");
    assert_eq!(cold_refusal_for(&server, "codex", "new-chat", WorkClass::Reserved).await.unwrap(), None, "media, script and codex-only may spend it");
    assert_eq!(cold_refusal_for(&server, "codex", "new-chat", WorkClass::UserOwned).await.unwrap(), None, "a chat the user opened is never held back");
    // An existing chat is read back with the class it was recorded with.
    chat(&server, "code", Some(("code", "ai")));
    chat(&server, "media", Some(("media", "ai")));
    chat(&server, "mine", None);
    assert!(codex_cold_refusal(&server, "code").await.unwrap().expect("refused").starts_with(REFUSED));
    assert_eq!(codex_cold_refusal(&server, "media").await.unwrap(), None);
    assert_eq!(codex_cold_refusal(&server, "mine").await.unwrap(), None);
    // Below the line nothing is refused.
    server.account_codex.set_quota("c0", weekly(0.5));
    assert_eq!(cold_refusal_for(&server, "codex", "new-chat", WorkClass::Ordinary).await.unwrap(), None);
    assert_eq!(codex_cold_refusal(&server, "code").await.unwrap(), None);
}
