//! Snoozing a card (`card_snooze`): it leaves Waiting on you and its counts without being answered, and comes back on
//! top when due, unless it stopped waiting meanwhile. Written before the implementation (fail first).
use super::card_snooze::{self, Refused, SnoozeReq};
use super::card_store::{self, memory_db};
use super::report_cleanup::list_waiting;
use super::waiting_summary::summarize;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const NOW: i64 = 100 * 24 * HOUR;

fn id(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

/// An open card of `kind`, already sent to Telegram, filed `age` ms before [`NOW`].
fn card(db: &Connection, n: u32, kind: &str, payload: Value, age: i64) -> String {
    let id = id(n);
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,outbound,wake,created_at,updated_at)
         VALUES(?1,?2,'/p/ppm','mgr',?3,'',?4,'open','sent','none',?5,?5)",
        params![id, kind, format!("Card {n}"), payload.to_string(), NOW - age],
    )
    .unwrap();
    id
}

fn req(until: i64) -> SnoozeReq<'static> {
    SnoozeReq { until, by: "user", channel: "ppm", rev: None, confirm_past_deadline: false }
}

fn snooze(db: &mut Connection, id: &str, until: i64) -> Value {
    card_snooze::snooze(db, id, &req(until), NOW).unwrap().expect("the card is snoozed")
}

fn ids(cards: &[Value]) -> Vec<String> {
    cards.iter().map(|c| c["id"].as_str().unwrap().to_owned()).collect()
}

fn read(db: &Connection, id: &str) -> Value {
    card_store::read(db, id).unwrap().expect("the card exists")
}

#[test]
fn a_snoozed_card_leaves_the_waiting_list_and_its_counts_but_stays_open() {
    let mut db = memory_db();
    let decision = card(&db, 1, "needs_decision", json!({}), 10 * MIN);
    let report = card(&db, 2, "done", json!({}), 5 * MIN);

    let shown = snooze(&mut db, &decision, NOW + HOUR);
    assert_eq!(shown["status"], "open", "a snooze answers nothing");
    assert_eq!(shown["snoozedUntil"], NOW + HOUR);
    assert_eq!(shown["snoozedAt"], NOW);
    assert_eq!(shown["snoozeBy"], "user");
    assert!(shown["answer"].is_null());

    assert_eq!(ids(&list_waiting(&db, NOW, false).unwrap()), [report.clone()]);
    assert_eq!(ids(&list_waiting(&db, NOW, true).unwrap()), [report], "nor with the expired reports");
    let counts = summarize(&list_waiting(&db, NOW, false).unwrap());
    assert_eq!((counts["total"].as_i64(), counts["decisions"].as_i64(), counts["reports"].as_i64()), (Some(1), Some(0), Some(1)));

    assert_eq!(ids(&card_snooze::list_snoozed(&db).unwrap()), [decision.clone()]);
    assert!(card_store::is_waiting(&read(&db, &decision)), "the chat that asked still waits on it");
}

#[test]
fn a_snooze_leaves_the_reply_the_chat_waits_for_untouched() {
    let mut db = memory_db();
    let approval = card(&db, 1, "approval", json!({"requestId": "r1"}), MIN);
    db.execute(
        "INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,created_at,updated_at,due_at) VALUES('q1',?1,'mgr','{\"channel\":\"ppm\"}','go?',?2,?2,?2)",
        params![approval, NOW],
    )
    .unwrap();
    snooze(&mut db, &approval, NOW + 3 * HOUR);
    let state: String = db.query_row("SELECT state FROM assistant_card_replies WHERE id='q1'", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "pending");
    assert_eq!(read(&db, &approval)["payload"]["requestId"], "r1");
}

#[test]
fn every_kind_that_waits_can_be_snoozed_and_nothing_else() {
    let mut db = memory_db();
    for (n, kind) in ["needs_decision", "urgent", "approval", "question", "rules_change", "budget", "done", "failed"].iter().enumerate() {
        let c = card(&db, n as u32 + 1, kind, json!({}), MIN);
        assert!(card_snooze::snooze(&mut db, &c, &req(NOW + HOUR), NOW).unwrap().is_ok(), "{kind} can be snoozed");
    }
    let digest = card(&db, 20, "digest", json!({}), MIN);
    let sign_in = card(&db, 21, "failed", json!({"mcpServer": "linear"}), MIN);
    for c in [digest, sign_in] {
        assert_eq!(card_snooze::snooze(&mut db, &c, &req(NOW + HOUR), NOW).unwrap(), Err(Refused::NotSnoozable));
    }
}

#[test]
fn a_snooze_is_refused_for_a_closed_card_a_missing_one_a_misclick_and_a_stale_press() {
    let mut db = memory_db();
    let open = card(&db, 1, "needs_decision", json!({"rev": 3}), MIN);
    let closed = card(&db, 2, "needs_decision", json!({}), MIN);
    db.execute("UPDATE assistant_cards SET status='answered' WHERE id=?", [&closed]).unwrap();

    assert_eq!(card_snooze::snooze(&mut db, &closed, &req(NOW + HOUR), NOW).unwrap(), Err(Refused::NotOpen));
    assert_eq!(card_snooze::snooze(&mut db, &id(99), &req(NOW + HOUR), NOW).unwrap(), Err(Refused::NoSuchCard));
    assert_eq!(card_snooze::snooze(&mut db, &open, &req(NOW + 30_000), NOW).unwrap(), Err(Refused::TooSoon));
    assert_eq!(card_snooze::snooze(&mut db, &open, &req(NOW + 400 * 24 * HOUR), NOW).unwrap(), Err(Refused::TooFar));
    let stale = SnoozeReq { rev: Some(2), ..req(NOW + HOUR) };
    assert_eq!(card_snooze::snooze(&mut db, &open, &stale, NOW).unwrap(), Err(Refused::Stale));
    let fresh = SnoozeReq { rev: Some(3), ..req(NOW + HOUR) };
    assert!(card_snooze::snooze(&mut db, &open, &fresh, NOW).unwrap().is_ok());
}

#[test]
fn a_card_that_expires_before_the_reminder_asks_first() {
    let mut db = memory_db();
    let expires_at = NOW + 40 * MIN;
    let approval = card(&db, 1, "approval", json!({"requestId": "r1", "expiresAt": expires_at}), MIN);

    assert_eq!(card_snooze::snooze(&mut db, &approval, &req(NOW + HOUR), NOW).unwrap(), Err(Refused::PastDeadline { expires_at }));
    assert!(card_snooze::snooze(&mut db, &approval, &req(NOW + 30 * MIN), NOW).unwrap().is_ok(), "before the deadline needs no confirmation");
    let confirmed = SnoozeReq { confirm_past_deadline: true, ..req(NOW + HOUR) };
    assert_eq!(card_snooze::snooze(&mut db, &approval, &confirmed, NOW).unwrap().unwrap()["snoozedUntil"], NOW + HOUR);
}

#[test]
fn a_card_withdrawn_or_replaced_while_snoozed_never_comes_back_even_if_restored() {
    let mut db = memory_db();
    let c = card(&db, 1, "needs_decision", json!({}), MIN);
    snooze(&mut db, &c, NOW + HOUR);
    let withdrawn = json!({"by": "manager", "channel": "chat", "at": NOW + MIN, "withdrawn": {"reason": "replaced"}});
    assert!(card_store::cas(&mut db, &c, "open", "dismissed", Some(&withdrawn), NOW + MIN).unwrap().ok);
    assert!(read(&db, &c)["snoozedUntil"].is_null(), "a change of status clears the snooze");

    assert!(card_store::restore(&mut db, &c, NOW + 2 * MIN).unwrap().ok);
    assert!(read(&db, &c)["snoozedUntil"].is_null(), "a restored card waits now, not at the old time");
    assert!(card_snooze::resurface_due(&mut db, NOW + 2 * HOUR).unwrap().is_empty());
    assert!(card_snooze::list_snoozed(&db).unwrap().is_empty());
}

#[test]
fn a_card_answered_in_its_chat_while_snoozed_does_not_come_back() {
    let mut db = memory_db();
    let c = card(&db, 1, "question", json!({"requestId": "r1"}), MIN);
    snooze(&mut db, &c, NOW + HOUR);
    let answer = json!({"by": "user", "channel": "chat", "at": NOW + MIN});
    assert!(card_store::cas(&mut db, &c, "open", "resolved", Some(&answer), NOW + MIN).unwrap().ok);
    assert!(card_snooze::resurface_due(&mut db, NOW + 2 * HOUR).unwrap().is_empty());
    assert_eq!(read(&db, &c)["status"], "resolved");
    assert_eq!(card_snooze::next_due(&db).unwrap(), None);
}

#[test]
fn a_due_card_comes_back_on_top_and_rings_again_and_a_later_one_keeps_waiting() {
    let mut db = memory_db();
    let older = card(&db, 1, "needs_decision", json!({}), 3 * HOUR);
    let soon = card(&db, 2, "needs_decision", json!({}), 10 * MIN);
    let later = card(&db, 3, "done", json!({}), 5 * MIN);
    snooze(&mut db, &soon, NOW + HOUR);
    snooze(&mut db, &later, NOW + 3 * HOUR);
    assert_eq!(card_snooze::next_due(&db).unwrap(), Some(NOW + HOUR));

    let back = card_snooze::resurface_due(&mut db, NOW + HOUR).unwrap();
    assert_eq!(ids(&back), [soon.clone()]);
    let now = read(&db, &soon);
    assert!(now["snoozedUntil"].is_null());
    assert_eq!(now["resurfacedAt"], NOW + HOUR);
    assert_eq!(now["outbound"], "pending", "Telegram still owes the reminder until it is sent");
    assert_eq!(read(&db, &later)["snoozedUntil"], NOW + 3 * HOUR);
    assert_eq!(card_snooze::next_due(&db).unwrap(), Some(NOW + 3 * HOUR));

    assert_eq!(ids(&list_waiting(&db, NOW + HOUR, false).unwrap()), [soon, older], "the reminder is first, before older cards");
}

#[test]
fn a_snooze_that_fell_due_while_ppm_was_off_comes_back_at_the_first_sweep() {
    let mut db = memory_db();
    let c = card(&db, 1, "failed", json!({}), MIN);
    snooze(&mut db, &c, NOW + HOUR);
    // PPM was off from NOW + 30 min to NOW + 5 h: the first sweep after it starts brings the card back.
    let back = card_snooze::resurface_due(&mut db, NOW + 5 * HOUR).unwrap();
    assert_eq!(ids(&back), [c.clone()]);
    assert_eq!(read(&db, &c)["resurfacedAt"], NOW + 5 * HOUR);
    assert!(card_snooze::resurface_due(&mut db, NOW + 5 * HOUR + MIN).unwrap().is_empty(), "brought back once");
}

#[test]
fn show_now_brings_the_card_back_without_ringing_and_only_once() {
    let mut db = memory_db();
    let c = card(&db, 1, "needs_decision", json!({}), MIN);
    snooze(&mut db, &c, NOW + 3 * HOUR);
    let back = card_snooze::unsnooze(&mut db, &c, NOW + MIN).unwrap().expect("it was snoozed");
    assert!(back["snoozedUntil"].is_null());
    assert_eq!(back["resurfacedAt"], NOW + MIN);
    assert_eq!(back["outbound"], "sent", "the user brought it back themselves: nothing new rings");
    assert!(card_snooze::unsnooze(&mut db, &c, NOW + 2 * MIN).unwrap().is_none());
    assert_eq!(ids(&list_waiting(&db, NOW + 2 * MIN, false).unwrap()), [c]);
}

#[test]
fn snoozing_a_card_that_came_back_takes_it_off_the_top_again() {
    let mut db = memory_db();
    let c = card(&db, 1, "needs_decision", json!({}), MIN);
    snooze(&mut db, &c, NOW + HOUR);
    card_snooze::resurface_due(&mut db, NOW + HOUR).unwrap();
    let again = card_snooze::snooze(&mut db, &c, &req(NOW + 3 * HOUR), NOW + HOUR).unwrap().unwrap();
    assert!(again["resurfacedAt"].is_null());
    assert_eq!(again["snoozedUntil"], NOW + 3 * HOUR);
}

#[test]
fn an_urgent_card_its_manager_rewrites_comes_back_but_a_rewritten_decision_stays_snoozed() {
    let mut db = memory_db();
    let urgent = card(&db, 1, "urgent", json!({"rev": 1}), MIN);
    let decision = card(&db, 2, "needs_decision", json!({"rev": 1}), MIN);
    snooze(&mut db, &urgent, NOW + 3 * HOUR);
    snooze(&mut db, &decision, NOW + 3 * HOUR);

    // As `report_update` decides it from the card as rewritten.
    assert!(card_snooze::wakes_on_update(&read(&db, &urgent)));
    assert!(!card_snooze::wakes_on_update(&read(&db, &decision)));
    let back = card_snooze::resurface_now(&db, &urgent, NOW + MIN).unwrap().expect("the urgent card comes back");
    assert!(back["snoozedUntil"].is_null());
    assert_eq!(back["resurfacedAt"], NOW + MIN);
    assert_eq!(back["outbound"], "pending", "it rings again");
    assert!(card_snooze::resurface_now(&db, &urgent, NOW + 2 * MIN).unwrap().is_none(), "once");
    assert_eq!(ids(&list_waiting(&db, NOW + MIN, false).unwrap()), [urgent]);
    assert_eq!(ids(&card_snooze::list_snoozed(&db).unwrap()), [decision]);
}

#[test]
fn an_urgent_card_that_replaces_a_snoozed_one_waits_at_once_and_the_old_one_never_comes_back() {
    let mut db = memory_db();
    let old = card(&db, 1, "needs_decision", json!({}), HOUR);
    snooze(&mut db, &old, NOW + 3 * HOUR);
    // The manager files an urgent card that supersedes it: the old one is withdrawn, the new one is new.
    let new = card(&db, 2, "urgent", json!({}), 0);
    let withdrawn = json!({"by": "manager", "channel": "chat", "at": NOW, "withdrawn": {"reason": "superseded", "by": new.clone()}});
    assert!(card_store::cas(&mut db, &old, "open", "dismissed", Some(&withdrawn), NOW).unwrap().ok);
    assert_eq!(ids(&list_waiting(&db, NOW, false).unwrap()), [new]);
    assert!(card_snooze::list_snoozed(&db).unwrap().is_empty());
    assert!(card_snooze::resurface_due(&mut db, NOW + 4 * HOUR).unwrap().is_empty());
}

#[test]
fn a_report_filed_again_wakes_an_urgent_snoozed_card_and_tells_the_manager_about_any_other() {
    let mut db = memory_db();
    let urgent = card(&db, 1, "urgent", json!({}), MIN);
    let decision = card(&db, 2, "needs_decision", json!({}), MIN);
    snooze(&mut db, &urgent, NOW + 3 * HOUR);
    snooze(&mut db, &decision, NOW + 3 * HOUR);
    let back = card_snooze::wake_refiled_urgent(&db, &read(&db, &urgent), NOW + MIN).unwrap().expect("urgent comes back");
    assert!(back["snoozedUntil"].is_null());
    assert!(card_snooze::wake_refiled_urgent(&db, &read(&db, &decision), NOW + MIN).unwrap().is_none());
    let note = super::card_snooze_service::snoozed_note(&db, &read(&db, &decision), NOW + MIN).expect("the manager is told");
    assert!(note.contains("snoozed that card until"), "{note}");
    assert!(super::card_snooze_service::snoozed_note(&db, &back, NOW + MIN).is_none());
}

#[test]
fn a_card_back_from_a_snooze_stays_on_top_for_twelve_hours_only() {
    let mut db = memory_db();
    let older = card(&db, 1, "needs_decision", json!({}), 5 * HOUR);
    let c = card(&db, 2, "needs_decision", json!({}), MIN);
    snooze(&mut db, &c, NOW + HOUR);
    card_snooze::resurface_due(&mut db, NOW + HOUR).unwrap();
    assert_eq!(ids(&list_waiting(&db, NOW + 2 * HOUR, false).unwrap()), [c.clone(), older.clone()]);
    assert_eq!(ids(&list_waiting(&db, NOW + 14 * HOUR, false).unwrap()), [older, c], "back in its usual place");
}

#[test]
fn the_assistant_has_a_card_snooze_tool_it_may_call_without_asking() {
    let tools: Value = serde_json::from_str(include_str!("hub-tools.json")).unwrap();
    let tool = tools.as_array().unwrap().iter().find(|t| t["name"] == "card_snooze").expect("card_snooze is listed");
    let props = tool["inputSchema"]["properties"].as_object().unwrap();
    for key in ["cards", "until", "choice", "unsnooze"] {
        assert!(props.contains_key(key), "card_snooze takes `{key}`");
    }
    assert!(!props.contains_key("pastDeadline"), "the Assistant never snoozes a card past its deadline");
    assert_eq!(tool["annotations"]["destructiveHint"], false, "a snooze decides nothing and can be undone");
    assert!(super::tool_policy::OWN_MCP_TOOLS.contains("mcp__ppm-assistant__card_snooze"));
    let attention = tools.as_array().unwrap().iter().find(|t| t["name"] == "chats_attention").unwrap();
    assert!(attention["description"].as_str().unwrap().contains("snoozed"), "chats_attention says it lists snoozed cards");
}

#[test]
fn the_snoozed_section_lists_the_soonest_back_first_and_only_open_cards() {
    let mut db = memory_db();
    let a = card(&db, 1, "needs_decision", json!({}), MIN);
    let b = card(&db, 2, "done", json!({}), MIN);
    let c = card(&db, 3, "approval", json!({"requestId": "r"}), MIN);
    snooze(&mut db, &a, NOW + 3 * HOUR);
    snooze(&mut db, &b, NOW + HOUR);
    snooze(&mut db, &c, NOW + 2 * HOUR);
    db.execute("UPDATE assistant_cards SET status='gone' WHERE id=?", [&c]).unwrap();
    assert_eq!(ids(&card_snooze::list_snoozed(&db).unwrap()), [b, a]);
}
