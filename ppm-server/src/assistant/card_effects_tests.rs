use super::*;
use serde_json::json;

fn args(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn option(id: &str, effects: Value) -> Value {
    json!({"id": id, "label": format!("Pick {id}"), "does": "Does it now.", "effects": effects})
}

const LONDON: &str = "Europe/London";

/// A database with every migration, as the server opens it.
fn server() -> (tempfile::TempDir, crate::Server) {
    let dir = tempfile::tempdir().unwrap();
    let server = crate::test_server(dir.path());
    (dir, server)
}

#[test]
fn effects_go_on_one_choice_or_on_the_ok_of_a_decision_card() {
    let tz = json!([{"setting": "assistant.timezone", "value": LONDON}]);
    // On an option of a single-choice card, and on the OK of a card with no options: fine.
    assert_eq!(field_error(&args(json!({"kind": "needs_decision", "options": [option("a", tz.clone()), {"id": "b", "label": "B", "does": "x"}]}))), None);
    assert_eq!(field_error(&args(json!({"kind": "urgent", "does": "x", "effects": tz.clone()}))), None);
    // Not on a report, not beside options, not with a draft, not on a multi-select card.
    assert!(field_error(&args(json!({"kind": "done", "effects": tz.clone()}))).unwrap().contains("only with needs_decision"));
    assert!(field_error(&args(json!({"kind": "needs_decision", "options": [option("a", json!(null))], "effects": tz.clone()}))).unwrap().contains("put `effects` on the option"));
    assert!(field_error(&args(json!({"kind": "needs_decision", "draft": {"to": "x", "text": "y"}, "effects": tz.clone()}))).unwrap().contains("draft"));
    let multi = json!({"kind": "needs_decision", "multiple": true, "options": [option("a", tz.clone()), option("b", tz.clone())]});
    assert!(field_error(&args(multi)).unwrap().contains("not with `multiple`"));
}

#[test]
fn effects_must_be_a_short_list_of_setting_and_value() {
    let bad = [
        json!("assistant.timezone=Europe/London"),
        json!([]),
        json!([{"setting": "assistant.timezone"}]),
        json!([{"setting": "", "value": 1}]),
        json!([{"setting": "a.b", "value": 1, "approve": true}]),
        json!([{"setting": "a.b", "value": 1}, {"setting": "a.b", "value": 2}]),
        Value::Array((0..=EFFECTS_MAX).map(|i| json!({"setting": format!("k{i}"), "value": i})).collect()),
    ];
    for effects in bad {
        let card = args(json!({"kind": "needs_decision", "does": "x", "effects": effects}));
        assert!(field_error(&card).is_some(), "{effects}");
        let on_option = args(json!({"kind": "needs_decision", "options": [option("a", effects.clone()), option("b", json!(null))]}));
        assert!(field_error(&on_option).is_some(), "{effects}");
    }
}

#[test]
fn ppm_checks_each_effect_against_the_catalog_and_writes_its_own_line() {
    let (_dir, server) = server();
    let db = server._db_anchor.lock().unwrap();
    let stored = checked(&db, &json!([{"setting": "assistant.timezone", "value": LONDON}, {"setting": "assistant.timezone_secondary", "value": "Asia/Saigon"}])).unwrap();
    assert_eq!(stored[0]["setting"], "assistant.timezone");
    assert_eq!(stored[0]["value"], LONDON);
    assert!(stored[0]["label"].as_str().unwrap().starts_with("PPM Assistant → Time zone"), "the catalog's label, not the manager's: {}", stored[0]);
    let line = text(&stored);
    assert!(line.starts_with(EFFECTS_PREFIX), "{line}");
    assert!(line.contains("→ Europe/London") && line.contains("→ Asia/Saigon"), "{line}");

    // An unknown key, a key the Assistant never changes, and a value the setting does not take are refused.
    assert!(checked(&db, &json!([{"setting": "assistant.no_such_thing", "value": 1}])).unwrap_err().contains("not a setting"));
    let refused = crate::assistant::settings_refused::REFUSED_SETTINGS[0].key;
    assert!(checked(&db, &json!([{"setting": refused, "value": "x"}])).unwrap_err().contains("not changed by the Assistant"));
    assert!(checked(&db, &json!([{"setting": "assistant.timezone", "value": 5}])).is_err());
    // A change that asks on a card of its own even in Full mode cannot ride on a button (ai_messaging_level up a step).
    let up = checked(&db, &json!([{"setting": "assistant.ai_messaging_level", "value": "managers"}])).unwrap_err();
    assert!(up.contains("asks the user on a card of its own"), "{up}");
    // The same setting a step down runs without a card, so a button may carry it.
    assert!(checked(&db, &json!([{"setting": "assistant.ai_messaging_level", "value": "off"}])).is_ok());
}

#[test]
fn attach_puts_the_checked_effects_on_the_option_by_id_and_on_the_ok() {
    let (_dir, server) = server();
    let db = server._db_anchor.lock().unwrap();
    let report = args(json!({"kind": "needs_decision", "options": [
        {"id": "keep", "label": "Keep", "does": "Nothing changes."},
        option("london", json!([{"setting": "assistant.timezone", "value": LONDON}])),
    ]}));
    let mut payload = args(json!({"options": [{"id": "keep", "label": "Keep"}, {"id": "london", "label": "Pick london"}]}));
    attach(&db, &report, &mut payload).unwrap();
    let options = payload["options"].as_array().unwrap();
    assert!(options[0].get("effects").is_none() && options[0].get("effectsText").is_none());
    assert_eq!(options[1]["effects"][0]["value"], LONDON);
    assert!(line_of(&options[1]).unwrap().starts_with(EFFECTS_PREFIX));

    let ok = args(json!({"kind": "urgent", "does": "x", "effects": [{"setting": "assistant.timezone", "value": LONDON}]}));
    let mut payload = Map::new();
    attach(&db, &ok, &mut payload).unwrap();
    assert_eq!(payload["effects"][0]["setting"], "assistant.timezone");
    assert!(payload["effectsText"].as_str().unwrap().contains("Europe/London"));

    // A refused effect stops the whole card; an update carries the stored effects back as { setting, value }.
    let wrong = args(json!({"kind": "urgent", "does": "x", "effects": [{"setting": "nope.nope", "value": 1}]}));
    assert!(attach(&db, &wrong, &mut Map::new()).is_err());
    assert_eq!(as_args(&options[1]["effects"]).unwrap(), json!([{"setting": "assistant.timezone", "value": LONDON}]));
    assert_eq!(as_args(&json!([])), None);
}

#[test]
fn a_press_takes_the_effects_of_the_button_pressed_only() {
    let card = json!({"payload": {"options": [
        {"id": "a", "effects": [{"setting": "assistant.timezone", "value": LONDON}]},
        {"id": "b"},
    ], "effects": [{"setting": "x", "value": 1}]}});
    assert_eq!(pressed(&card, Some("a")).unwrap()[0]["value"], LONDON);
    assert_eq!(pressed(&card, Some("b")), None);
    assert_eq!(pressed(&card, Some("c")), None);
    let ok = json!({"payload": {"effects": [{"setting": "assistant.timezone", "value": LONDON}]}});
    assert_eq!(pressed(&ok, None).unwrap()[0]["setting"], "assistant.timezone");
    assert_eq!(pressed(&json!({"payload": {"effects": []}}), None), None);
}
