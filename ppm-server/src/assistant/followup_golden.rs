//! Replays tests/contracts/followup-traces against the Rust port: the block predicates, the text cut, the answer taken from a
//! turn's blocks, the Telegram follow-up text and a tracker driven through scripted events on a fake clock must equal what the
//! pinned TypeScript printed (`followup-trace.ts`).
#![cfg(test)]
use super::{
    card_followup_tracker::*,
    telegram::{
        card_format::Detail,
        followup_format::*,
        ports::{Delivery, Outcome},
    },
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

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

fn name(c: &Value) -> Value {
    c.get("name").cloned().unwrap_or(Value::Null)
}

fn origin_of(v: &Value) -> Origin {
    Origin::from_value(v).expect("an origin")
}

fn delivery_of(v: &Value) -> Option<Delivery> {
    match v.as_str() {
        Some("inserted") => Some(Delivery::Inserted),
        Some("queued") => Some(Delivery::Queued),
        Some("started") => Some(Delivery::Started),
        _ => None,
    }
}

fn pure(scenario: &Value) -> Value {
    let mut out = json!({"blocks": [], "cuts": [], "answers": [], "urls": [], "formats": [], "pointers": [], "answerCards": [], "trackers": []});
    let push = |out: &mut Value, key: &str, v: Value| out[key].as_array_mut().unwrap().push(v);
    for (i, b) in list(scenario, "blocks").iter().enumerate() {
        let b = b.as_str().unwrap();
        push(&mut out, "blocks", json!({"i": i, "throwaway": is_throwaway_block(b), "confirmation": is_confirmation_block(b)}));
    }
    for (i, c) in list(scenario, "cuts").iter().enumerate() {
        let (text, truncated) = cut_followup_text(c["text"].as_str().unwrap(), c["max"].as_u64().unwrap() as usize, c["overflow"] == true);
        push(&mut out, "cuts", json!({"i": i, "text": text, "truncated": truncated}));
    }
    for (i, c) in list(scenario, "answers").iter().enumerate() {
        let collected = Collected {
            blocks: c["blocks"].as_array().unwrap().iter().map(|b| b.as_str().unwrap().to_owned()).collect(),
            size: 0,
            saw_tool: c["sawTool"] == true,
            overflow: c["overflow"] == true,
        };
        let b = answer_of(Some(&collected), c["openedCard"] == true);
        push(&mut out, "answers", json!({"i": i, "name": name(c), "text": b.text, "overflow": b.overflow}));
    }
    for (i, u) in list(scenario, "urls").iter().enumerate() {
        let u = u.as_str().unwrap();
        push(&mut out, "urls", json!({"i": i, "url": u, "public": is_public_https_url(u), "placed": place_link(u, OPEN_IN_PPM).to_value()}));
    }
    for (i, c) in list(scenario, "formats").iter().enumerate() {
        let input = &c["input"];
        let mut f = FollowupFormatInput::new(input["text"].as_str().unwrap(), if input["detail"] == "full" { Detail::Full } else { Detail::Title });
        f.overflow = input["overflow"] == true;
        f.project_name = input["projectName"].as_str();
        f.url = input["url"].as_str();
        f.stopped = input["stopped"] == true;
        f.label_html = input["labelHtml"].as_str();
        f.title_only_note = input["titleOnlyNote"].as_str();
        let mut v = format_card_followup(&f).to_value();
        v["i"] = json!(i);
        v["name"] = name(c);
        push(&mut out, "formats", v);
    }
    for (i, c) in list(scenario, "pointers").iter().enumerate() {
        let titles: Vec<String> = c["newCards"].as_array().unwrap().iter().map(|n| n["title"].as_str().unwrap().to_owned()).collect();
        let mut v = format_new_card_pointer(c["projectName"].as_str(), &titles, c["url"].as_str()).to_value();
        v["i"] = json!(i);
        push(&mut out, "pointers", v);
    }
    for (i, c) in list(scenario, "answerCards").iter().enumerate() {
        push(&mut out, "answerCards", json!({"i": i, "answer": is_answer_card(&CardCandidate::from_card(c))}));
    }
    out
}

/// A fake clock the script moves, timers in due order, and the facts the tracker asks about a chat.
struct Fake {
    t: Mutex<i64>,
    timers: Mutex<Vec<(i64, u64, Arc<AtomicBool>, Option<Box<dyn FnOnce() + Send>>)>>,
    canonical: Value,
    turns: Mutex<std::collections::HashMap<String, Option<String>>>,
    busy: Mutex<std::collections::HashSet<String>>,
    delivered: Mutex<Vec<Value>>,
    unanswered: Mutex<Vec<Value>>,
    wants_unanswered: bool,
}

impl Deps for Fake {
    fn canonical(&self, s: &str) -> String {
        self.canonical[s].as_str().unwrap_or(s).to_owned()
    }
    fn is_idle(&self, s: &str) -> bool {
        !self.busy.lock().unwrap().contains(s)
    }
    fn turn_id(&self, s: &str) -> Option<String> {
        self.turns.lock().unwrap().get(s).cloned().flatten()
    }
    fn now(&self) -> i64 {
        *self.t.lock().unwrap()
    }
    fn set_timer(&self, f: Box<dyn FnOnce() + Send>, ms: i64) -> Cancel {
        let live = Arc::new(AtomicBool::new(true));
        let mut timers = self.timers.lock().unwrap();
        let seq = timers.len() as u64;
        timers.push((self.now() + ms.max(0), seq, live.clone(), Some(f)));
        Box::new(move || live.store(false, Ordering::SeqCst))
    }
    fn deliver(&self, r: FollowupResult) {
        self.delivered.lock().unwrap().push(r.to_value());
    }
    fn wants_unanswered(&self) -> bool {
        self.wants_unanswered
    }
    fn on_unanswered(&self, r: Unanswered) {
        self.unanswered.lock().unwrap().push(r.to_value());
    }
}

fn tracker(c: &Value) -> Value {
    let fake = Arc::new(Fake {
        t: Mutex::new(c["start"].as_i64().unwrap_or(1_000_000)),
        timers: Mutex::new(Vec::new()),
        canonical: c.get("canonical").cloned().unwrap_or(json!({})),
        turns: Mutex::new(Default::default()),
        busy: Mutex::new(Default::default()),
        delivered: Mutex::new(Vec::new()),
        unanswered: Mutex::new(Vec::new()),
        wants_unanswered: c["onUnanswered"] == true,
    });
    let config = Config {
        grace_ms: c["graceMs"].as_i64().unwrap_or(FOLLOWUP_GRACE_MS),
        max_age_ms: c["maxAgeMs"].as_i64().unwrap_or(FOLLOWUP_MAX_AGE_MS),
        deliver_empty: c["deliverEmpty"] == true,
    };
    let tracker = FollowupTracker::new(fake.clone(), config);
    let mut handles = std::collections::HashMap::<String, FollowupHandle>::new();
    let mut steps = Vec::new();
    for s in c["steps"].as_array().unwrap() {
        let mut result = Value::Null;
        if let Some(e) = s.get("expect") {
            let h = tracker.expect(Expect {
                card_id: e["cardId"].as_str().unwrap().to_owned(),
                client_message_id: e["clientMessageId"].as_str().unwrap().to_owned(),
                origin: origin_of(&e["origin"]),
                session_id: e["sessionId"].as_str().unwrap().to_owned(),
                reply: e["reply"].as_str().map(str::to_owned),
            });
            handles.insert(s["as"].as_str().unwrap_or(e["clientMessageId"].as_str().unwrap()).to_owned(), h);
        } else if let Some(f) = s.get("flood") {
            for n in 0..f["n"].as_u64().unwrap() {
                tracker.expect(Expect { card_id: format!("c{n}"), client_message_id: format!("f{n}"), origin: Origin::Ppm, session_id: f["session"].as_str().unwrap().to_owned(), reply: None });
            }
        } else if let Some(h) = s.get("attach") {
            handles[h.as_str().unwrap()].attach(delivery_of(&s["delivered"]));
        } else if let Some(h) = s.get("abandon") {
            handles[h.as_str().unwrap()].abandon();
        } else if let Some(a) = s.get("stream") {
            tracker.on_stream(a[0].as_str().unwrap(), &a[1]);
        } else if let Some(a) = s.get("ended") {
            let how = &a[1];
            tracker.on_turn_ended(
                a[0].as_str().unwrap(),
                TurnEnd {
                    outcome: how["outcome"].as_str().map(|o| match o {
                        "stopped" => Outcome::Stopped,
                        "failed" => Outcome::Failed,
                        _ => Outcome::Done,
                    }),
                    turn_still_running: how["turnStillRunning"] == true,
                    error: how["error"].as_str().map(str::to_owned),
                },
            );
        } else if let Some(card) = s.get("card") {
            tracker.on_card_created(&CardCandidate::from_card(card));
        } else if let Some(m) = s.get("migrated") {
            tracker.on_migrated(m[0].as_str().unwrap(), m[1].as_str().unwrap());
        } else if let Some(t) = s.get("turn") {
            fake.turns.lock().unwrap().insert(t[0].as_str().unwrap().to_owned(), t[1].as_str().map(str::to_owned));
        } else if let Some(i) = s.get("idle") {
            let session = i[0].as_str().unwrap().to_owned();
            if i[1] == true {
                fake.busy.lock().unwrap().remove(&session);
            } else {
                fake.busy.lock().unwrap().insert(session);
            }
        } else if let Some(session) = s.get("answering") {
            result = Value::Array(
                tracker.answering(session.as_str()).into_iter().map(|a| json!({"origin": a.origin.to_value(), "repliedAt": a.replied_at})).collect(),
            );
        } else if s.get("clear").is_some() {
            tracker.clear();
        } else if let Some(ms) = s.get("advance") {
            let until = *fake.t.lock().unwrap() + ms.as_i64().unwrap();
            loop {
                let due = {
                    let mut timers = fake.timers.lock().unwrap();
                    let mut best: Option<usize> = None;
                    for (n, (at, seq, live, f)) in timers.iter().enumerate() {
                        if f.is_none() || !live.load(Ordering::SeqCst) || *at > until {
                            continue;
                        }
                        if best.is_none_or(|b| (*at, *seq) < (timers[b].0, timers[b].1)) {
                            best = Some(n);
                        }
                    }
                    best.map(|n| {
                        timers[n].2.store(false, Ordering::SeqCst);
                        (timers[n].0, timers[n].3.take().unwrap())
                    })
                };
                let Some((at, f)) = due else { break };
                {
                    let mut t = fake.t.lock().unwrap();
                    *t = (*t).max(at);
                }
                f();
            }
            *fake.t.lock().unwrap() = until;
        } else if let Some(at) = s.get("at") {
            *fake.t.lock().unwrap() = at.as_i64().unwrap();
        }
        let delivered = std::mem::take(&mut *fake.delivered.lock().unwrap());
        let unanswered = std::mem::take(&mut *fake.unanswered.lock().unwrap());
        steps.push(json!({"delivered": delivered, "unanswered": unanswered, "size": tracker.size(), "result": result}));
    }
    json!({"name": name(c), "steps": steps})
}

fn replay_pure(scenario: &str) -> Value {
    pure(&resolve(serde_json::from_str(scenario).unwrap()))
}

fn replay_trackers(scenario: &str) -> Value {
    let scenario = resolve(serde_json::from_str(scenario).unwrap());
    let trackers: Vec<Value> = list(&scenario, "trackers")
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut v = tracker(c);
            v["i"] = json!(i);
            v
        })
        .collect();
    json!({"trackers": trackers})
}

fn same(got: &Value, want: &Value, sections: &[&str]) {
    for key in sections {
        let (g, w) = (got[*key].as_array().unwrap(), want[*key].as_array().unwrap());
        assert_eq!(g.len(), w.len(), "{key}: how many");
        for (n, (g, w)) in g.iter().zip(w).enumerate() {
            assert_eq!(g, w, "{key} #{n}");
        }
    }
}

#[test]
fn the_predicates_cut_answers_and_formats_equal_the_pinned_typescript() {
    let got = replay_pure(include_str!("../../../tests/contracts/followup-traces/pure.json"));
    let want: Value = serde_json::from_str(include_str!("../../../tests/contracts/followup-traces/pure.golden.json")).unwrap();
    same(&got, &want, &["blocks", "cuts", "answers", "urls", "formats", "pointers", "answerCards"]);
}

#[test]
fn the_tracker_follows_the_scripted_events_as_the_pinned_typescript_does() {
    let got = replay_trackers(include_str!("../../../tests/contracts/followup-traces/tracker.json"));
    let want: Value = serde_json::from_str(include_str!("../../../tests/contracts/followup-traces/tracker.golden.json")).unwrap();
    same(&got, &want, &["trackers"]);
}
