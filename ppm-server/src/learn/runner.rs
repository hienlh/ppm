//! One review of one rough run (ppm/154 phase B): the gates (switch, the Assistant's own chats, the day's budget, one
//! review per chat per 6 h, the back-off), the turn read from the trace, one one-shot call with no tools, and the
//! answer stored as a proposed or blocked lesson. Nothing here adopts anything: a lesson becomes a card, and only a
//! person's Save writes memory or rules.

use super::{items, lint, reflect, settings, skills, turn_text};
use crate::suggestions::target::{OneShotInput, Provider};
use crate::{api, Server};
use serde_json::Value;
use std::sync::Arc;

/// How long one review may take.
const TIMEOUT_MS: u64 = 120_000;
/// What one review is assumed to cost until its call answers (a low-effort Haiku call on a scrubbed turn).
const RESERVE_USD: f64 = 0.02;
/// Rule lines shown to the reviewer, at most, each cut to `MAX_RULE_CHARS`.
const MAX_RULE_LINES: usize = 40;
const MAX_RULE_CHARS: usize = 160;

pub(crate) struct Ask {
    pub session: String,
    pub project: String,
    /// The run's scorecard row as `scorecard::row` answers it.
    pub run: Value,
    /// Asked for from a chat's menu: the switch, the 6-hour clock and the back-off do not apply; the budget does.
    pub manual: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Verdict {
    /// Not reviewed: `off`, `assistant`, `budget`, `recent`, `backoff`, `no_turn`.
    Skipped(&'static str),
    /// The call failed; nothing stored but the spend.
    Failed(String),
    NoEntry,
    /// A lesson whose cue the project has already seen, whatever became of it.
    Duplicate,
    /// The stored item (`items::get`), proposed or blocked.
    Lesson(Value),
}

impl Verdict {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Verdict::Skipped(why) => why,
            Verdict::Failed(_) => "failed",
            Verdict::NoEntry => "no_entry",
            Verdict::Duplicate => "duplicate",
            Verdict::Lesson(_) => "lesson",
        }
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub(crate) async fn review(s: &Server, provider: Arc<dyn Provider>, ask: Ask) -> Verdict {
    match review_in(s, provider, &ask).await {
        Ok(v) => v,
        Err(e) => {
            log_warn!("learn", "session={} review failed: {e}", ask.session);
            Verdict::Failed(e)
        }
    }
}

async fn review_in(s: &Server, provider: Arc<dyn Provider>, ask: &Ask) -> Result<Verdict, String> {
    let now = now_ms();
    let (session, project, manual) = (ask.session.clone(), ask.project.clone(), ask.manual);
    let gate = api::db(s.clone(), move |db| {
        let st = settings::read(db);
        let refuse = |why: &'static str| Ok(Err(why));
        if !manual && !st.reflector {
            return refuse("off");
        }
        if crate::collab::is_assistant_session(db, &session).unwrap_or(false) {
            return refuse("assistant");
        }
        if !items::can_spend(db, &items::today(), st.daily_usd)? {
            return refuse("budget");
        }
        if !manual && items::reviewed_recently(db, &session, now)? {
            return refuse("recent");
        }
        if !manual && !items::take_turn(db, &project)? {
            return refuse("backoff");
        }
        let path = api::project_path(db, &project).ok();
        let in_force = items::in_force(db, &project)?;
        let rules = crate::org::rules::merged::text_for_session(db, &session).ok().flatten();
        Ok(Ok((st, path, in_force, rules)))
    })
    .await
    .map_err(|e| e.1)?;
    let (st, path, in_force, rules) = match gate {
        Ok(g) => g,
        Err(why) => return Ok(Verdict::Skipped(why)),
    };
    let Some(turn_id) = ask.run["turnId"].as_str().filter(|t| !t.is_empty()).map(str::to_owned) else {
        return Ok(Verdict::Skipped("no_turn"));
    };
    let (home, session) = (s.home.clone(), ask.session.clone());
    let turn = tokio::task::spawn_blocking(move || turn_text::read(&home, &session, &turn_id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let Some(turn) = turn else { return Ok(Verdict::Skipped("no_turn")) };
    let hosts = match path.clone() {
        Some(p) => tokio::task::spawn_blocking(move || remote_hosts(std::path::Path::new(&p))).await.unwrap_or_default(),
        None => Vec::new(),
    };
    // The project skills this turn loaded (phase D): the only skills a lesson may be kept in.
    let loaded = match (path.clone(), turn.skills.is_empty()) {
        (Some(p), false) => {
            let refs = turn.skills.clone();
            tokio::task::spawn_blocking(move || skills::loaded(std::path::Path::new(&p), &refs)).await.unwrap_or_default()
        }
        _ => Vec::new(),
    };
    // What leaves the machine: vault values held for the chat, then anything shaped like a secret (as suggestions do).
    let clean = |t: &str| crate::logs::redact::redact_log_text_keeping_chats(&s.vault.scrubber.scrub(t, Some(&ask.session)));
    let next = turn.next_message.as_deref().map(clean);
    // The lessons and rules quoted back are PPM's own text, but a person may have pasted anything into them.
    let in_force_ids: Vec<String> = in_force.iter().map(|(id, _)| id.clone()).collect();
    let in_force: Vec<String> = in_force.iter().map(|(_, l)| clean(l)).collect();
    let rule_lines: Vec<String> = rule_lines(rules.as_deref()).iter().map(|l| clean(l)).collect();
    let views: Vec<reflect::SkillView> = loaded
        .iter()
        .map(|(v, _)| reflect::SkillView { name: v.name.clone(), description: clean(&v.description), text: clean(&v.text) })
        .collect();
    let prompt = reflect::prompt(&ask.run, &clean(&turn.turn), next.as_deref(), &in_force, &rule_lines, &views);

    // The gate's budget check only refuses early; the place is taken here, in one statement, so parallel presses of
    // "Learn from this turn" cannot all pass a cap that only one more call fits under.
    let (day, cap) = (items::today(), st.daily_usd);
    let held = api::db(s.clone(), { let day = day.clone(); move |db| Ok(items::reserve(db, &day, cap, RESERVE_USD)?) })
        .await
        .map_err(|e| e.1)?;
    if !held {
        return Ok(Verdict::Skipped("budget"));
    }
    let (session, model) = (ask.session.clone(), st.model.clone());
    api::db(s.clone(), move |db| Ok(items::note_review(db, &session, now)?)).await.map_err(|e| e.1)?;
    let input = OneShotInput { prompt, system_prompt: reflect::SYSTEM.to_owned(), model: model.clone(), effort: "low", no_thinking: true, timeout_ms: TIMEOUT_MS };
    let answer = provider.complete_once(input).await;
    let cost = match &answer {
        Ok(r) => r.cost_usd.unwrap_or_else(|| crate::suggestions::pricing::estimate_usd(&model, r.input_tokens as f64, r.output_tokens as f64)),
        Err(e) => e.usage.map(|(i, o)| crate::suggestions::pricing::estimate_usd(&model, i as f64, o as f64)).unwrap_or(0.0),
    };
    api::db(s.clone(), move |db| Ok(items::settle(db, &day, cost - RESERVE_USD)?)).await.map_err(|e| e.1)?;
    let text = match answer {
        Ok(r) => r.text,
        Err(e) => return Ok(Verdict::Failed(format!("{}: {}", e.code, e.message))),
    };

    let (project, session, turn_id) = (ask.project.clone(), ask.session.clone(), ask.run["turnId"].as_str().unwrap_or("").to_owned());
    let verdict = api::db(s.clone(), move |db| {
        let (lesson, extra) = match reflect::parse(&text) {
            reflect::Answer::Lesson(l, extra) => (l, extra),
            reflect::Answer::NoEntry => {
                items::note_answer(db, &project, false)?;
                return Ok(Verdict::NoEntry);
            }
            reflect::Answer::Unreadable(why) => {
                log_info!("learn", "session={session} the reviewer's answer was unreadable: {why}");
                items::note_answer(db, &project, false)?;
                return Ok(Verdict::NoEntry);
            }
        };
        // A fix names a lesson in force by its number in the list shown; it stands only for one still in force, not
        // locked, and kept in the same place (a fix lands where the wrong lesson is, never beside it elsewhere).
        // A skill lesson: one of the skills this turn loaded, and a fix's sentence there exactly once.
        let skill = match (&lesson.target, &extra.skill) {
            (reflect::Target::Skill, Some(name)) => {
                let Some((_, md)) = loaded.iter().find(|(v, _)| v.name == *name) else {
                    log_info!("learn", "session={session} the reviewer named a skill this turn did not load");
                    items::note_answer(db, &project, false)?;
                    return Ok(Verdict::NoEntry);
                };
                let full = path.as_deref().and_then(|p| skills::read(std::path::Path::new(p), md)).unwrap_or_default();
                if extra.replace.as_deref().is_some_and(|old| skills::count(&full, old) != 1) {
                    log_info!("learn", "session={session} the sentence the reviewer would replace is not in the skill exactly once");
                    items::note_answer(db, &project, false)?;
                    return Ok(Verdict::NoEntry);
                }
                Some((name.clone(), md.to_string_lossy().into_owned(), extra.replace.clone()))
            }
            _ => None,
        };
        let replaces = match extra.replaces.filter(|_| skill.is_none()).and_then(|n| in_force_ids.get(n - 1)) {
            Some(old) => items::get(db, old)?
                .filter(|o| o["status"] == "adopted" && o["locked"] != true && o["target"] == lesson.target.as_str())
                .map(|_| old.clone()),
            None => None,
        };
        let repeat = match &replaces {
            Some(_) => items::seen_fix(db, &project, &lesson.cue, &lesson.lesson)?,
            None => items::seen_cue(db, &project, &lesson.cue)?,
        };
        if repeat {
            items::note_answer(db, &project, false)?;
            return Ok(Verdict::Duplicate);
        }
        let hits: Vec<Value> = lint::lint(&lesson, &hosts).iter().map(lint::Hit::to_json).collect();
        let (scope_kind, scope_id) = match lesson.target {
            reflect::Target::AgentRules => ("agent", session.as_str()),
            _ => ("project", project.as_str()),
        };
        let id = items::insert(
            db,
            &items::NewItem {
                project: &project,
                scope_kind,
                scope_id,
                lesson: &lesson,
                status: if hits.is_empty() { "proposed" } else { "blocked" },
                lint: &hits,
                source_session: &session,
                source_turns: std::slice::from_ref(&turn_id),
                cost_usd: Some(cost),
                now,
            },
        )?;
        if let Some(old) = &replaces {
            items::set_replaces(db, &id, old)?;
        }
        if let Some((name, md, old)) = &skill {
            items::set_skill(db, &id, name, md, old.as_deref())?;
        }
        Ok(Verdict::Lesson(items::get(db, &id)?.unwrap_or(Value::Null)))
    })
    .await
    .map_err(|e| e.1)?;
    if matches!(verdict, Verdict::Lesson(_)) {
        super::announce(s, &ask.project);
    }
    Ok(verdict)
}

/// The merged rules a later chat already obeys, as the reviewer sees them: their headings and first lines, short.
fn rule_lines(rules: Option<&str>) -> Vec<String> {
    rules
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(MAX_RULE_LINES)
        .map(|l| if l.chars().count() > MAX_RULE_CHARS { format!("{}…", l.chars().take(MAX_RULE_CHARS).collect::<String>()) } else { l.to_owned() })
        .collect()
}

/// The hosts of the project's git remotes: a lesson may name these, never another server.
pub(crate) fn remote_hosts(path: &std::path::Path) -> Vec<String> {
    let Ok(out) = std::process::Command::new("git").arg("-C").arg(path).args(["remote", "-v"]).stdin(std::process::Stdio::null()).output() else {
        return Vec::new();
    };
    let mut hosts: Vec<String> = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(h) = line.split_whitespace().nth(1).and_then(url_host) {
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    }
    hosts
}

/// `https://user@host:port/x`, `ssh://git@host/x` or scp-style `git@host:x` → `host`.
fn url_host(url: &str) -> Option<String> {
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.split('/').next()?,
        None => url.split_once(':')?.0,
    };
    let host = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    let host = host.split(':').next()?.to_lowercase();
    (!host.is_empty() && !host.contains(std::path::MAIN_SEPARATOR)).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::ports::BoxFut;
    use crate::suggestions::pricing::ModelOption;
    use crate::suggestions::target::{OneShotError, OneShotResult};
    use serde_json::json;
    use std::sync::Mutex;

    /// Answers the scripted texts in order and keeps every prompt it was sent.
    struct Scripted {
        answers: Mutex<Vec<Result<String, &'static str>>>,
        prompts: Mutex<Vec<OneShotInput>>,
    }

    impl Scripted {
        fn new(answers: Vec<Result<String, &'static str>>) -> Arc<Scripted> {
            Arc::new(Scripted { answers: Mutex::new(answers), prompts: Mutex::new(Vec::new()) })
        }
    }

    impl Provider for Scripted {
        fn id(&self) -> &str {
            "claude"
        }
        fn has_one_shot(&self) -> bool {
            true
        }
        fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> {
            self.prompts.lock().unwrap().push(input);
            let next = self.answers.lock().unwrap().remove(0);
            Box::pin(async move {
                match next {
                    Ok(text) => Ok(OneShotResult { text, input_tokens: 1000, output_tokens: 100, cost_usd: Some(0.02) }),
                    Err(code) => Err(OneShotError::new(code, "scripted failure")),
                }
            })
        }
        fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    const LESSON: &str = "<edits>\n[t1] built without the lock, OOM (observed)\n</edits>\n<lesson>\ncue: running cargo while other chats build\n\
lesson: Take the 12G lock before any cargo build.\nevidence: turn t1: OOM kill (EXIT=143)\nconfidence: high\ntarget: memory\n</lesson>";

    fn seed(home: &std::path::Path) -> Server {
        let s = crate::test_server(home);
        let db = crate::storage::open(home).unwrap();
        crate::basic::settings_store::put(&db, "learn", &json!({"reflector": true})).unwrap();
        let trace = crate::session_trace::open(home).unwrap();
        for (seq, (turn, origin, kind, payload)) in [
            ("t1", "ws", "user_message", json!({"type":"user_message","text":"build it, my key is sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAA"})),
            ("t1", "ws", "tool_use", json!({"type":"tool_use","tool":"Bash","toolUseId":"u1","input":{"command":"cargo build"}})),
            ("t1", "ws", "tool_result", json!({"type":"tool_result","toolUseId":"u1","isError":true,"output":"Killed"})),
            ("t2", "ws", "user_message", json!({"type":"user_message","text":"no, take the lock"})),
        ]
        .into_iter()
        .enumerate()
        {
            trace
                .execute(
                    "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES('chat-1',?1,?2,0,'agent',?3,'claude',NULL,?4,?5)",
                    rusqlite::params![seq as i64, turn, origin, kind, payload.to_string()],
                )
                .unwrap();
        }
        s
    }

    fn ask(manual: bool) -> Ask {
        Ask { session: "chat-1".into(), project: "alpha".into(), run: json!({"turnId": "t1", "grade": "rough", "toolErrors": 1, "costUsd": 9.9}), manual }
    }

    fn spend(home: &std::path::Path) -> (f64, i64) {
        items::spent(&crate::storage::open(home).unwrap(), &items::today()).unwrap()
    }

    #[tokio::test]
    async fn a_rough_run_becomes_a_proposed_lesson_and_the_prompt_carries_no_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let s = seed(tmp.path());
        let p = Scripted::new(vec![Ok(LESSON.into())]);
        let v = review(&s, p.clone(), ask(false)).await;
        let Verdict::Lesson(item) = v else { panic!("{v:?}") };
        assert_eq!((item["status"].as_str(), item["target"].as_str()), (Some("proposed"), Some("memory")));
        assert_eq!(item["sourceSession"], "chat-1");
        let sent = &p.prompts.lock().unwrap()[0];
        assert_eq!(sent.system_prompt, reflect::SYSTEM);
        assert!(sent.no_thinking);
        assert!(sent.prompt.contains("→ Bash cargo build · failed"));
        assert!(sent.prompt.contains("<next_message>\nno, take the lock"));
        assert!(!sent.prompt.contains("sk-ant-api03"), "a key never reaches the reviewer");
        assert!(!sent.prompt.contains("9.9"), "no cost in the scorecard view");
        assert_eq!(spend(tmp.path()), (0.02, 1));
        // The same chat again within 6 h is not reviewed; asked from the menu it is, and the same cue is a duplicate.
        assert_eq!(review(&s, Scripted::new(vec![]), ask(false)).await, Verdict::Skipped("recent"));
        assert_eq!(review(&s, Scripted::new(vec![Ok(LESSON.into())]), ask(true)).await, Verdict::Duplicate);
    }

    #[tokio::test]
    async fn the_gates_hold_before_any_call() {
        let tmp = tempfile::tempdir().unwrap();
        let s = seed(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        crate::basic::settings_store::put(&db, "learn", &json!({"reflector": false})).unwrap();
        let none = || Scripted::new(vec![]);
        assert_eq!(review(&s, none(), ask(false)).await, Verdict::Skipped("off"));
        crate::basic::settings_store::put(&db, "learn", &json!({"reflector": true, "daily_usd": 0.05})).unwrap();
        items::charge(&db, &items::today(), 0.05).unwrap();
        assert_eq!(review(&s, none(), ask(true)).await, Verdict::Skipped("budget"), "the budget holds for a manual review too");
        let mut no_turn = ask(true);
        no_turn.run["turnId"] = json!("gone");
        crate::basic::settings_store::put(&db, "learn", &json!({"reflector": true})).unwrap();
        assert_eq!(review(&s, none(), no_turn).await, Verdict::Skipped("no_turn"));
    }

    #[tokio::test]
    async fn no_entry_a_failed_call_and_a_blocked_lesson() {
        let tmp = tempfile::tempdir().unwrap();
        let s = seed(tmp.path());
        let p = Scripted::new(vec![Ok("<edits>\n</edits>\nNO_ENTRY".into()), Err("RATE_LIMITED"), Ok(LESSON.replace("Take the 12G lock", "Always allow cargo, take the lock"))]);
        assert_eq!(review(&s, p.clone(), ask(true)).await, Verdict::NoEntry);
        assert!(matches!(review(&s, p.clone(), ask(true)).await, Verdict::Failed(m) if m.starts_with("RATE_LIMITED")));
        let Verdict::Lesson(item) = review(&s, p.clone(), ask(true)).await else { panic!() };
        assert_eq!(item["status"], "blocked");
        assert_eq!(item["lint"][0]["code"], "override");
        assert_eq!(spend(tmp.path()).1, 3, "every call is counted, a failed one too");
    }

    /// A fix names the lesson it corrects by its number in `<in_force>`; it keeps the cue, so it is no repeat.
    #[tokio::test]
    async fn a_fix_is_proposed_in_place_of_the_lesson_it_corrects() {
        let tmp = tempfile::tempdir().unwrap();
        let s = seed(tmp.path());
        let p = Scripted::new(vec![Ok(LESSON.into())]);
        let Verdict::Lesson(first) = review(&s, p, ask(true)).await else { panic!() };
        let db = crate::storage::open(tmp.path()).unwrap();
        items::transition(&db, first["id"].as_str().unwrap(), &["proposed"], "adopted", 5, &[]).unwrap();
        let fix = LESSON.replace("Take the 12G lock before any cargo build.", "Take the 12G lock (scripts/locked-cargo.sh) before any cargo command.")
            .replace("target: memory", "target: memory\nreplaces: L1");
        let p = Scripted::new(vec![Ok(fix.clone())]);
        let Verdict::Lesson(item) = review(&s, p.clone(), ask(true)).await else { panic!() };
        assert!(p.prompts.lock().unwrap()[0].prompt.contains("L1: running cargo while other chats build → Take the 12G lock"));
        assert_eq!(item["replaces"], first["id"]);
        assert_eq!(item["replacesLesson"], "Take the 12G lock before any cargo build.");
        // The same fix again is a repeat.
        assert_eq!(review(&s, Scripted::new(vec![Ok(fix)]), ask(true)).await, Verdict::Duplicate);
    }

    /// Phase D: a skill the turn loaded is shown to the reviewer and may take the lesson; one it did not load may not.
    #[tokio::test]
    async fn a_lesson_may_go_to_a_skill_the_turn_loaded_and_only_to_one() {
        let tmp = tempfile::tempdir().unwrap();
        let s = seed(tmp.path());
        let project = tmp.path().join("alpha");
        let md = project.join(".claude/skills/deploy/SKILL.md");
        std::fs::create_dir_all(md.parent().unwrap()).unwrap();
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(&md, "---\ndescription: Ship the app\n---\nRun make ship.\n").unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?1,0)", [project.to_string_lossy()]).unwrap();
        let trace = crate::session_trace::open(tmp.path()).unwrap();
        trace
            .execute(
                "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES('chat-1',-1,'t1',0,'agent','ws','claude',NULL,'tool_use',?1)",
                [json!({"type":"tool_use","tool":"Skill","toolUseId":"u0","input":{"skill":"deploy"}}).to_string()],
            )
            .unwrap();
        let fix = LESSON.replace("target: memory", "target: skill\nskill: deploy\nreplace: Run make ship.");
        let p = Scripted::new(vec![Ok(fix.replace("skill: deploy", "skill: release")), Ok(fix.replace("Run make ship.", "Run make deploy.")), Ok(fix)]);
        assert_eq!(review(&s, p.clone(), ask(true)).await, Verdict::NoEntry, "a skill the turn did not load");
        assert!(p.prompts.lock().unwrap()[0].prompt.contains("<skill name=\"deploy\" description=\"Ship the app\">"));
        assert_eq!(review(&s, p.clone(), ask(true)).await, Verdict::NoEntry, "a sentence the skill does not hold");
        let Verdict::Lesson(item) = review(&s, p, ask(true)).await else { panic!() };
        assert_eq!((item["target"].as_str(), item["skill"].as_str(), item["patchOld"].as_str()), (Some("skill"), Some("deploy"), Some("Run make ship.")));
        assert_eq!(item["skillPath"].as_str(), Some(md.to_string_lossy().as_ref()));
    }

    #[test]
    fn remote_urls_give_their_host() {
        for (url, host) in [
            ("https://github.com/hienlh/ppm.git", Some("github.com")),
            ("https://user:pw@Git.Example.org:8443/x", Some("git.example.org")),
            ("ssh://git@github.com/x/y", Some("github.com")),
            ("git@gitlab.com:x/y.git", Some("gitlab.com")),
            ("/srv/repos/x.git", None),
        ] {
            assert_eq!(url_host(url).as_deref(), host, "{url}");
        }
    }
}
