//! What `paper_propose` reads before its card: the time forms it takes and the terms it refuses outright.
use super::*;

const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn args(until: Value) -> Value {
    json!({"tool": "settings_run", "call": {"action": "claude_limit_reset", "accountId": "a-1"}, "validUntil": until, "reason": "reset at 07:30"})
}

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
fn terms_default_to_one_use_from_now_and_refuse_what_cannot_be_signed() {
    let t = terms(&args(json!(NOW + HOUR)), NOW).unwrap();
    assert_eq!((t.from, t.until, t.uses, t.reason.as_str()), (NOW, NOW + HOUR, 1, "reset at 07:30"));
    let mut earlier = args(json!(NOW + HOUR));
    earlier["validFrom"] = json!(NOW - HOUR);
    assert_eq!(terms(&earlier, NOW).unwrap().from, NOW, "a start in the past opens now");

    let refused = |mut a: Value, edit: fn(&mut Value)| {
        edit(&mut a);
        terms(&a, NOW).err().unwrap_or_default()
    };
    assert!(refused(args(json!(NOW + HOUR)), |a| a["call"]["action"] = json!("query_log_clear")).contains("only when it happens"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["tool"] = json!("Bash")).contains("only settings_run"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["uses"] = json!(0)).contains("1 to 5"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["uses"] = json!("two")).contains("whole number"));
    assert!(refused(args(json!(NOW + 7 * 24 * HOUR + 1)), |_| {}).contains("7 days"));
    assert!(refused(args(Value::Null), |_| {}).contains("`validUntil` is required"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["reason"] = json!("  ")).contains("`reason` is required"));
    assert!(refused(args(json!(NOW + HOUR)), |a| a["call"]["grantId"] = json!(7)).contains("grantId"));
}

#[test]
fn the_card_says_what_is_signed_for_whom_and_why_it_asks() {
    let t = terms(&args(json!(NOW + HOUR)), NOW).unwrap();
    let card = summary(&t, "miu-main-0123");
    assert!(card["headline"].as_str().unwrap().starts_with("Sign a paper: "));
    let facts = card["facts"].as_array().unwrap();
    let fact = |label: &str| facts.iter().find(|f| f["label"] == label).map(|f| f["value"].as_str().unwrap_or("").to_owned()).unwrap_or_default();
    assert!(fact("Allows").contains("a-1"));
    assert!(fact("Only for").contains("miu-main"));
    assert_eq!(fact("Uses"), "1");
    assert!(fact("Asks because").contains("even in Full mode"));
    assert!(fact("Sign it").contains("on Telegram"), "the card says where a press signs");
}
