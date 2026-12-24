//! The snooze times (`card_snooze_choices`): in the user's zone, past ones left out, a card's deadline marked.
//! Written before the implementation (fail first).
use super::card_snooze_choices::{choices, resolve, SnoozeChoice};

fn at(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}

fn ids(list: &[SnoozeChoice]) -> Vec<&'static str> {
    list.iter().map(|c| c.id).collect()
}

fn find<'a>(list: &'a [SnoozeChoice], id: &str) -> &'a SnoozeChoice {
    list.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("no choice {id}"))
}

const LONDON: &str = "Europe/London";

#[test]
fn a_thursday_afternoon_in_london_offers_every_time_in_order() {
    // Thu 24 Dec 2026 15:30 in London (GMT, so the same as UTC).
    let now = at("2026-12-24T15:30:00Z");
    let list = choices(now, LONDON, None);
    assert_eq!(ids(&list), ["1h", "3h", "evening", "tomorrow", "monday"]);
    let want = [
        ("1h", "2026-12-24T16:30:00Z", "In 1 hour", "16:30"),
        ("3h", "2026-12-24T18:30:00Z", "In 3 hours", "18:30"),
        ("evening", "2026-12-24T19:00:00Z", "This evening", "19:00"),
        ("tomorrow", "2026-12-25T09:00:00Z", "Tomorrow morning", "Fri 09:00"),
        ("monday", "2026-12-28T09:00:00Z", "Monday morning", "Mon 28 Dec 09:00"),
    ];
    for (id, when, label, detail) in want {
        let c = find(&list, id);
        assert_eq!((c.at, c.label.as_str(), c.detail.as_str(), c.after_deadline), (at(when), label, detail, false), "{id}");
    }
}

#[test]
fn this_evening_is_left_out_once_it_is_less_than_half_an_hour_away() {
    assert!(ids(&choices(at("2026-12-24T18:30:00Z"), LONDON, None)).contains(&"evening"), "30 minutes away is still offered");
    assert!(!ids(&choices(at("2026-12-24T18:31:00Z"), LONDON, None)).contains(&"evening"));
    assert!(!ids(&choices(at("2026-12-24T21:00:00Z"), LONDON, None)).contains(&"evening"));
}

#[test]
fn on_a_sunday_monday_morning_is_tomorrow_morning_and_shown_once() {
    // Sun 27 Dec 2026, 10:00 in London.
    let list = choices(at("2026-12-27T10:00:00Z"), LONDON, None);
    assert_eq!(ids(&list), ["1h", "3h", "evening", "tomorrow"]);
    assert_eq!(find(&list, "tomorrow").at, at("2026-12-28T09:00:00Z"));
}

#[test]
fn times_are_read_in_the_users_zone() {
    // The same instant is 22:30 in Saigon: this evening has gone, tomorrow 09:00 is 02:00 UTC.
    let list = choices(at("2026-12-24T15:30:00Z"), "Asia/Saigon", None);
    assert!(!ids(&list).contains(&"evening"));
    assert_eq!(find(&list, "tomorrow").at, at("2026-12-25T02:00:00Z"));
    assert_eq!(find(&list, "1h").detail, "23:30");
}

#[test]
fn tomorrow_morning_keeps_its_wall_clock_time_across_a_clock_change() {
    // Sat 27 Mar 2027 20:00 GMT; the clocks go forward that night, so Sun 09:00 is 08:00 UTC.
    let list = choices(at("2027-03-27T20:00:00Z"), LONDON, None);
    assert_eq!(find(&list, "tomorrow").at, at("2027-03-28T08:00:00Z"));
    assert_eq!(find(&list, "tomorrow").detail, "Sun 09:00");
}

#[test]
fn a_card_with_a_deadline_offers_a_reminder_before_it_and_marks_the_times_after_it() {
    let now = at("2026-12-24T15:30:00Z");
    let expires = at("2026-12-24T16:10:00Z");
    let list = choices(now, LONDON, Some(expires));
    assert_eq!(list[0].id, "before_deadline");
    assert_eq!((list[0].at, list[0].label.as_str(), list[0].detail.as_str()), (at("2026-12-24T16:00:00Z"), "10 min before it expires", "16:00"));
    assert!(!list[0].after_deadline);
    for c in &list[1..] {
        assert!(c.after_deadline, "{} comes after the deadline", c.id);
    }
    // A deadline further away than every choice marks nothing and adds nothing.
    let far = choices(now, LONDON, Some(at("2027-01-10T00:00:00Z")));
    assert_eq!(ids(&far), ["1h", "3h", "evening", "tomorrow", "monday"]);
    assert!(far.iter().all(|c| !c.after_deadline));
}

#[test]
fn a_deadline_too_close_for_a_reminder_before_it_offers_none() {
    let now = at("2026-12-24T15:30:00Z");
    // Ten minutes before 15:38 is already past.
    let list = choices(now, LONDON, Some(at("2026-12-24T15:38:00Z")));
    assert!(!ids(&list).contains(&"before_deadline"));
    assert!(list.iter().all(|c| c.after_deadline));
}

#[test]
fn a_choice_id_resolves_to_the_time_it_shows_and_only_while_it_is_offered() {
    let now = at("2026-12-24T15:30:00Z");
    assert_eq!(resolve("evening", now, LONDON, None), Some(at("2026-12-24T19:00:00Z")));
    assert_eq!(resolve("1h", now, LONDON, None), Some(at("2026-12-24T16:30:00Z")));
    assert_eq!(resolve("evening", at("2026-12-24T20:00:00Z"), LONDON, None), None, "no longer offered");
    assert_eq!(resolve("before_deadline", now, LONDON, None), None, "no deadline, no such choice");
    assert_eq!(resolve("someday", now, LONDON, None), None);
}

#[test]
fn an_unreadable_zone_falls_back_to_the_machine_zone_rather_than_failing() {
    let list = choices(at("2026-12-24T15:30:00Z"), "Not/AZone", None);
    assert!(!list.is_empty());
    assert_eq!(find(&list, "1h").at, at("2026-12-24T16:30:00Z"));
}
