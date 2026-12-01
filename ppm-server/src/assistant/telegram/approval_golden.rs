//! Replays tests/contracts/approval-format-traces against the Rust port: every card, question, wizard step, press, resolution
//! line and typed-answer line must equal what the pinned TypeScript printed (`approval-format-trace.ts`).
#![cfg(test)]
use super::{
    approval_format::*,
    deciding_input::deciding_input,
    question_wizard::{self as wiz, Press, Selection, WizardState},
    typed_answers as typed,
};
use crate::assistant::card_actions::answers_by_id_error;
use serde_json::{json, Value};

/// `{"$repeat": ["ab ", 3]}` stands for `"ab ab ab "`, as the TS runner reads it.
fn resolve(v: Value) -> Value {
    match v {
        Value::Object(o) if o.get("$repeat").is_some_and(Value::is_array) => {
            let r = o["$repeat"].as_array().unwrap();
            Value::String(r[0].as_str().unwrap().repeat(r[1].as_u64().unwrap() as usize))
        }
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, resolve(v))).collect()),
        Value::Array(a) => Value::Array(a.into_iter().map(resolve).collect()),
        other => other,
    }
}

fn list(scenario: &Value, key: &str) -> Vec<Value> {
    scenario[key].as_array().cloned().unwrap_or_default()
}

fn questions_of(c: &Value) -> Vec<Value> {
    c["questions"].as_array().cloned().unwrap_or_default()
}

fn selection_of(v: &Value) -> Selection {
    v.as_object().map_or(Selection::new(), |m| m.iter().map(|(k, v)| (k.clone(), v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect())).collect())
}

fn selection_json(s: &Selection) -> Value {
    json!(s)
}

fn mint(p: Press) -> String {
    format!("{}|{}|{}|{}", p.op, p.question_id.unwrap_or_default(), p.option.unwrap_or_default(), p.step.map(|s| s.to_string()).unwrap_or_default())
}

fn replay(scenario: &str) -> Value {
    let scenario = resolve(serde_json::from_str(scenario).unwrap());
    let mut out = json!({"approvals": [], "questions": [], "wizards": [], "resolutions": [], "lines": [], "answers": []});
    let push = |out: &mut Value, key: &str, v: Value| out[key].as_array_mut().unwrap().push(v);

    for (i, c) in list(&scenario, "approvals").iter().enumerate() {
        let mut card = json!({"requestId": "r1", "isQuestion": false});
        card.as_object_mut().unwrap().extend(c["card"].as_object().unwrap().clone());
        let headline = c["headline"].as_str().unwrap_or("PPM Assistant wants to");
        let f = format_approval_card(&card, headline);
        push(&mut out, "approvals", json!({"i": i, "name": c.get("name").cloned().unwrap_or(Value::Null), "deciding": deciding_input(&card).to_value(), "formatted": {"html": f.html, "allow": f.allow}}));
    }

    for (i, c) in list(&scenario, "questions").iter().enumerate() {
        let qs = questions_of(c);
        let headline = c["headline"].as_str().unwrap_or("PPM Assistant asks");
        let labels: Vec<Value> = qs.iter().flat_map(|q| q["options"].as_array().unwrap().iter().map(|o| json!(wiz::button_label(o["label"].as_str().unwrap())))).collect();
        push(&mut out, "questions", json!({
            "i": i, "name": c.get("name").cloned().unwrap_or(Value::Null),
            "needsPpm": qs.iter().map(needs_ppm).collect::<Vec<_>>(),
            "other": qs.iter().map(other_button_label).collect::<Vec<_>>(),
            "plain": format_question_card(&qs, headline, false),
            "withWords": format_question_card(&qs, headline, true),
            "stepByStep": wiz::asks_step_by_step(&qs),
            "list": wiz::list_html(&qs, headline),
            "worst": wiz::worst_case_steps(&qs, headline),
            "labels": labels,
        }));
    }

    for (i, c) in list(&scenario, "wizards").iter().enumerate() {
        let qs = questions_of(c);
        let headline = c["headline"].as_str().unwrap_or("PPM Assistant asks");
        let codes = wiz::mint_codes(&qs, &mint);
        let selection = selection_of(&c["selection"]);
        let steps: Vec<Value> = (0..=qs.len()).map(|step| json!({"html": wiz::step_html(&qs, step, &selection, headline), "rows": wiz::step_rows(&qs, step, &selection, &codes)})).collect();
        let mut state = WizardState { step: c["step"].as_u64().unwrap_or(0) as usize, codes: codes.clone() };
        let mut live = selection_of(&c["start"]);
        let mut applied = vec![];
        for a in list(c, "actions") {
            let mut one = if let Some(text) = a["typed"].as_str() {
                let r = wiz::apply_typed(&qs, &mut state, &mut live, a["questionId"].as_str(), text);
                json!({"toast": r.toast, "redraw": r.redraw, "taken": r.taken})
            } else {
                let p = &a["press"];
                let press = Press {
                    op: p["op"].as_str().unwrap().to_owned(),
                    question_id: p["questionId"].as_str().map(str::to_owned),
                    option: p["option"].as_str().map(str::to_owned),
                    step: p["step"].as_u64().map(|s| s as usize),
                };
                let (toast, redraw) = wiz::apply_press(&qs, &mut state, &mut live, &press);
                json!({"toast": toast, "redraw": redraw})
            };
            one["step"] = json!(state.step);
            one["selection"] = selection_json(&live);
            applied.push(one);
        }
        push(&mut out, "wizards", json!({
            "i": i, "name": c.get("name").cloned().unwrap_or(Value::Null),
            "codes": {"choices": codes.choices, "next": codes.next, "other": codes.other, "back": codes.back, "send": codes.send},
            "steps": steps, "applied": applied,
        }));
    }

    for (i, r) in list(&scenario, "resolutions").iter().enumerate() {
        push(&mut out, "resolutions", json!({"i": i, "line": resolution_line(&r["resolved"], r["isQuestion"] == true)}));
    }

    let lines = &scenario["lines"];
    for r in list(lines, "remember") {
        push(&mut out, "lines", json!({"remember": remember_line(r["label"].as_str().unwrap(), r["suggest"] == true)}));
    }
    for e in list(lines, "expiry") {
        push(&mut out, "lines", json!({"expiry": expiry_line(e["expiresAt"].as_i64().unwrap(), e["now"].as_i64().unwrap(), e["zone"].as_str())}));
    }
    for h in list(lines, "expired") {
        push(&mut out, "lines", json!({"expired": expired_notice_html(h.as_str().unwrap())}));
    }
    for q in list(lines, "prompts") {
        let ended: Vec<String> = typed::WAIT_ENDED_ALL.iter().map(|(_, why)| typed::prompt_ended_html(&typed::prompt_head(&q), *why)).collect();
        push(&mut out, "lines", json!({"prompt": typed::prompt_html(&q), "head": typed::prompt_head(&q), "ended": ended}));
    }
    for t in list(lines, "echo") {
        let t = t.as_str().unwrap();
        push(&mut out, "lines", json!({"echo": typed::answer_echo(t), "sent": typed::answer_sent_html(t)}));
    }

    for (i, a) in list(&scenario, "answers").iter().enumerate() {
        let error = answers_by_id_error(&questions_of(a), &a["raw"], a["requireAll"] == true);
        push(&mut out, "answers", json!({"i": i, "error": error}));
    }
    out
}

/// Compares one entry at a time so a failure names the card that differs.
fn same(got: &Value, want: &Value, what: &str) {
    let (g, w) = (got[what].as_array().unwrap(), want[what].as_array().unwrap());
    assert_eq!(g.len(), w.len(), "{what} count");
    for (i, (g, w)) in g.iter().zip(w).enumerate() {
        assert_eq!(g, w, "{what} #{i} {}", w["name"]);
    }
}

#[test]
fn approval_and_question_cards_match_the_pinned_formatter() {
    let got = replay(include_str!("../../../../tests/contracts/approval-format-traces/cards.json"));
    let want: Value = serde_json::from_str(include_str!("../../../../tests/contracts/approval-format-traces/cards.golden.json")).unwrap();
    for what in ["approvals", "questions", "wizards", "resolutions", "lines", "answers"] {
        same(&got, &want, what);
    }
}
