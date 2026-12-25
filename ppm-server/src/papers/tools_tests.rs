//! The time forms `paper_propose` takes. Its terms and card are tested in `propose_tests.rs`.
use super::*;

const NOW: i64 = 1_800_000_000_000;

#[test]
fn times_are_iso_with_an_offset_or_epoch_milliseconds() {
    assert_eq!(parse_time(&Value::Null, "validFrom"), Ok(None));
    let at = "2027-01-15T08:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
    assert_eq!(parse_time(&json!("2027-01-15T08:00:00Z"), "x"), Ok(Some(at)));
    assert_eq!(parse_time(&json!("2027-01-15T15:00:00+07:00"), "x"), Ok(Some(at)), "the offset is honoured");
    assert_eq!(parse_time(&json!(NOW), "x"), Ok(Some(NOW)));
    for bad in [json!("tomorrow 7:30"), json!("2027-01-15 08:00"), json!(1_800_000_000), json!(true), json!(-5)] {
        assert!(parse_time(&bad, "validUntil").is_err(), "{bad}");
    }
}

#[test]
fn the_session_tools_are_paper_use_and_blind_check_submit() {
    assert_eq!(SESSION_TOOLS, ["paper_use", "blind_check_submit"]);
    let defs: Vec<Value> = serde_json::from_str(include_str!("../collab/tools.json")).unwrap();
    for name in SESSION_TOOLS {
        assert!(defs.iter().any(|d| d["name"] == name), "{name} is served on ppm-sessions");
    }
}
