//! `manager_assign` and `manager_unassign` on the Assistant's MCP endpoint
//! (`assistant-manager-{tools,write-tools}.ts` + `assistant-approval-summary-manager.ts`, pin `b22b8718`).
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::{chat_fact, exact_fact, fact, mode_label, provider_label, unnamed_chat};
use super::full_mode::TurnOrigin;
use super::managers;
use super::project_scope::{claude_transcript_path, resolve_in, resolve_session_target, Listed};
use super::settings_write::{not_approved_with, Refusal};
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const ASSIGN: &str = "manager_assign";
pub(crate) const UNASSIGN: &str = "manager_unassign";
pub(crate) const TOOLS: &[&str] = &[ASSIGN, UNASSIGN];

pub(crate) const UNATTENDED_TURN_REFUSAL: &str = "Refused without asking the user: PPM started this turn on its own to report news, so nothing that changes data or needs approval runs in it. Tell the user what you would do and let them ask for it.";
const MANAGER_CLAUDE_ONLY: &str = "Manager chats run on Claude for now";
const MANAGER_ASSIGN_CONSEQUENCE: &str = "After this, PPM Assistant can message this chat without asking, also while you are away.";
const MANAGER_ASSIGN_BYPASS: &str = "This chat runs without approval prompts.";
const MANAGER_RULES_NOTE: &str = "If the project has no manager rules yet, PPM writes them to .ppm/manager.md (and .ppm/.gitignore) in its folder; a file already there is held for you to review.";
const MANAGER_TOOLS_NEXT_START: &str = "Manager tools arrive the next time this chat starts.";
const MANAGER_REPLACED_NOTE: &str = "The chat it replaces keeps its history; you then message it only with a card.";
const MANAGER_UNASSIGN_NOTE: &str = "The chat itself is kept, with its history and mode. PPM Assistant no longer messages it without asking, and .ppm/manager.md stays in the folder.";
const HEADLINE_TITLE_CHARS: usize = 80;

fn cut_headline(text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > HEADLINE_TITLE_CHARS {
        format!("{}…", String::from_utf16_lossy(&units[..HEADLINE_TITLE_CHARS]))
    } else {
        text.to_owned()
    }
}

fn name_of(title: Option<&str>, session_id: &str) -> String {
    match title.filter(|t| !t.is_empty()) {
        Some(t) => cut_headline(t),
        None => cut_headline(&unnamed_chat(session_id)),
    }
}

fn label(title: Option<&str>, session_id: &str) -> String {
    match title.filter(|t| !t.is_empty()) {
        Some(t) => format!("\"{t}\" (session {session_id})"),
        None => format!("session {session_id}"),
    }
}

fn iso_ms(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_else(|_| "Unknown".into())
}

pub(crate) fn assign_summary(
    project: &str,
    session_id: &str,
    title: Option<&str>,
    provider_id: &str,
    last_activity_ms: Option<i64>,
    permission_mode: &str,
    replaces: Option<(&str, Option<&str>)>,
) -> Value {
    let bypass = permission_mode == "bypassPermissions";
    let mut facts = vec![
        exact_fact("Project", project, None),
        chat_fact(title, session_id),
        fact("Provider", provider_label(provider_id), None),
        fact(
            "Last activity",
            &last_activity_ms.map(iso_ms).unwrap_or_else(|| "Unknown".into()),
            None,
        ),
        fact(
            "Mode (unchanged)",
            mode_label(permission_mode),
            bypass.then_some("warning"),
        ),
    ];
    if let Some((old_id, old_title)) = replaces {
        let mut rf = chat_fact(old_title, old_id);
        rf["label"] = json!("Stops being the manager");
        rf["tone"] = json!("warning");
        facts.push(rf);
    }
    let headline = match replaces {
        Some((old_id, old_title)) => format!(
            "Make \"{}\" the manager chat of \"{project}\", replacing \"{}\"",
            name_of(title, session_id),
            name_of(old_title, old_id),
        ),
        None => format!(
            "Make \"{}\" the manager chat of \"{project}\"",
            name_of(title, session_id),
        ),
    };
    let mut parts = vec![MANAGER_ASSIGN_CONSEQUENCE];
    if bypass {
        parts.push(MANAGER_ASSIGN_BYPASS);
    }
    parts.push(MANAGER_RULES_NOTE);
    parts.push(MANAGER_TOOLS_NEXT_START);
    if replaces.is_some() {
        parts.push(MANAGER_REPLACED_NOTE);
    }
    json!({
        "headline": headline,
        "facts": facts,
        "warning": parts.join(" "),
    })
}

pub(crate) fn unassign_summary(project: &str, session_id: &str, title: Option<&str>) -> Value {
    json!({
        "headline": format!("Stop \"{}\" being the manager chat of \"{project}\"", name_of(title, session_id)),
        "facts": [
            exact_fact("Project", project, None),
            chat_fact(title, session_id),
        ],
        "warning": MANAGER_UNASSIGN_NOTE,
    })
}

fn is_unattended_turn(s: &Server, caller: &str) -> bool {
    let canon = s.chats.assistant_canonical(caller);
    s.chats.turn_origin(super::ASSISTANT_PROJECT, caller).is_some_and(TurnOrigin::is_unattended)
        || s.chats.turn_origin(super::ASSISTANT_PROJECT, &canon).is_some_and(TurnOrigin::is_unattended)
}

fn projects_in_db(db: &Connection) -> rusqlite::Result<Vec<Listed>> {
    let mut st = db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
    let rows = st.query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?.collect();
    rows
}

fn transcript_title_fallback(path: &std::path::Path) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};
    let file = crate::platform::open_regular_nofollow(path).ok()?;
    let mut custom: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut first_user: Option<String> = None;
    for line in BufReader::new(file.take(128 * 1024)).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(t) = v["customTitle"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            custom = Some(t.to_owned());
        }
        if let Some(t) = v["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            summary = Some(t.to_owned());
        }
        if first_user.is_none() && v["type"] == "user" && v["isMeta"] != true {
            let content = &v["message"]["content"];
            let raw = if let Some(s) = content.as_str() {
                Some(s.to_owned())
            } else if let Some(arr) = content.as_array() {
                arr.iter()
                    .find_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
                    .map(str::to_owned)
            } else {
                None
            };
            if let Some(text) = raw {
                let first = text.lines().next().unwrap_or("").trim();
                if !first.is_empty() {
                    first_user = Some(first.chars().take(200).collect());
                }
            }
        }
    }
    custom.or(summary).or(first_user)
}

fn chat_title_in_db(db: &Connection, session_id: &str, project_path: &str) -> Option<String> {
    let own: Option<String> = db
        .query_row(
            "SELECT coalesce(nullif(t.title,''), CASE WHEN started.id IS NOT NULL THEN nullif(c.title,'') END)
               FROM (SELECT ?1 AS id) q
               LEFT JOIN session_titles t ON t.session_id=q.id
               LEFT JOIN chat_sessions c ON c.id=q.id
               LEFT JOIN claude_started_sessions started ON started.id=q.id",
            [session_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    if own.as_deref().is_some_and(|t| !t.trim().is_empty()) {
        return own.map(|t| t.trim().to_owned());
    }
    claude_transcript_path(session_id, project_path)
        .and_then(|p| transcript_title_fallback(&p))
        .filter(|t| !t.trim().is_empty())
}

fn claude_last_activity_ms(session_id: &str, provider_id: &str, project_path: &str) -> Option<i64> {
    if provider_id != "claude" { // provider-lint: allow(reads a Claude transcript; no other provider has one here)
        return None;
    }
    let path = claude_transcript_path(session_id, project_path)?;
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as i64)
}

fn chat_mode_in_db(db: &Connection, session_id: &str) -> String {
    let explicit: Option<String> = db
        .query_row("SELECT mode FROM chat_permission_modes WHERE id=?1", [session_id], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    if let Some(m) = explicit {
        return m;
    }
    crate::chat::prepare::config(db)
        .ok()
        .and_then(|c| c["providers"]["claude"]["permission_mode"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "bypassPermissions".into())
}

fn manager_of_in_db(db: &Connection, project_path: &str) -> Option<(String, String)> {
    db.query_row(
        "SELECT session_id,provider_id FROM manager_chats WHERE project_key=?1",
        [project_path],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

struct AssignSnap {
    project: Listed,
    session_id: String,
    provider_id: &'static str,
    title: Option<String>,
    last_activity_ms: Option<i64>,
    permission_mode: String,
    replaces: Option<(String, Option<String>)>,
}

fn check_assign_target(
    db: &Connection,
    ppm_home: &std::path::Path,
    project: &Listed,
    session_id: &Value,
    provider_id: Option<&Value>,
) -> Result<(String, &'static str, Option<String>), String> {
    let target = resolve_session_target(db, ppm_home, project, session_id, provider_id)?;
    if target.provider_id != "claude" { // provider-lint: allow(a manager chat must be Claude)
        return Err(format!("{MANAGER_CLAUDE_ONLY}; that chat runs on Codex."));
    }
    managers::check_assign_in_db(db, &project.name, &project.path, &target.session_id)
        .map_err(|e| e.1)?;
    let title = chat_title_in_db(db, &target.session_id, &project.path);
    Ok((target.session_id, target.provider_id, title))
}

async fn run_assign(s: &Server, caller: &str, args: Value) -> Result<Value, Refusal> {
    if is_unattended_turn(s, caller) {
        return Err(Refusal::Text(UNATTENDED_TURN_REFUSAL.into()));
    }
    let ppm_home = s.home.clone();
    let snap: Result<AssignSnap, String> = api::db(s.clone(), move |db| {
        let projects = projects_in_db(db)?;
        let project = match resolve_in(&args["project"], &projects) {
            Ok(p) => p.clone(),
            Err(e) => return Ok(Err(e)),
        };
        if let Some(p) = args.get("providerId") {
            if p.as_str() != Some("claude") { // provider-lint: allow(a manager chat must be Claude)
                return Ok(Err(format!("Not assigned: {MANAGER_CLAUDE_ONLY}.")));
            }
        }
        let replace = match args.get("replace") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Ok(Err("`replace`, when given, must be true or false.".into())),
        };
        let (session_id, provider_id, title) = match check_assign_target(
            db,
            &ppm_home,
            &project,
            &args["sessionId"],
            args.get("providerId"),
        ) {
            Ok(v) => v,
            Err(e) => return Ok(Err(format!("Not assigned: {e}"))),
        };
        let current = manager_of_in_db(db, &project.path);
        if current.as_ref().is_some_and(|(sid, _)| sid == &session_id) {
            return Ok(Err(format!(
                "{} already is the manager chat of \"{}\"; nothing to do.",
                label(title.as_deref(), &session_id),
                project.name
            )));
        }
        let replaces = if let Some((cur_id, _)) = current {
            let cur_title = chat_title_in_db(db, &cur_id, &project.path);
            if !replace {
                return Ok(Err(format!(
                    "Not assigned: \"{}\" already has a manager chat, {}. Unassign it first with manager_unassign, or call again with `replace: true` if the user wants this chat to take its place.",
                    project.name,
                    label(cur_title.as_deref(), &cur_id),
                )));
            }
            Some((cur_id, cur_title))
        } else {
            None
        };
        let last_activity_ms = claude_last_activity_ms(&session_id, provider_id, &project.path);
        let permission_mode = chat_mode_in_db(db, &session_id);
        Ok(Ok(AssignSnap {
            project,
            session_id,
            provider_id,
            title,
            last_activity_ms,
            permission_mode,
            replaces,
        }))
    })
    .await
    .map_err(|e| Refusal::Text(format!("The manager tool failed: {}. Nothing more was done.", e.1)))?;
    let snap = snap.map_err(Refusal::Text)?;

    let mut input = json!({"project": snap.project.name, "sessionId": snap.session_id});
    if snap.replaces.is_some() {
        input["replace"] = json!(true);
    }
    let summary = assign_summary(
        &snap.project.name,
        &snap.session_id,
        snap.title.as_deref(),
        snap.provider_id,
        snap.last_activity_ms,
        &snap.permission_mode,
        snap.replaces.as_ref().map(|(id, t)| (id.as_str(), t.as_deref())),
    );
    let verdict = broker::request(
        s,
        super::ASSISTANT_PROJECT,
        caller,
        Ask { tool: ASSIGN, input, summary, connection_id: None, touches_private: false, always_ask: None },
    )
    .await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved_with(
            ASSIGN,
            &verdict,
            &json!({"project": snap.project.name, "sessionId": snap.session_id}),
        ));
    }

    // Atomically re-verify target + expected manager and write inside one IMMEDIATE transaction.
    let expected_cur = snap.replaces.as_ref().map(|(id, _)| id.clone());
    let outcome = managers::assign_by_assistant_expected(
        s.clone(),
        snap.project.name.clone(),
        snap.project.path.clone(),
        snap.session_id.clone(),
        expected_cur,
    )
    .await
    .map_err(|e| Refusal::Text(format!("Not assigned: {}", e.1)))?;

    let replaced = match outcome {
        managers::AssignExpected::StaleTarget(msg) => {
            return Err(Refusal::Text(format!("Not assigned (stale): {msg}")));
        }
        managers::AssignExpected::StaleManager(now_id) => {
            let suffix = match now_id {
                Some(id) => format!(" (it is session {id} now)"),
                None => String::new(),
            };
            return Err(Refusal::Text(format!(
                "Not assigned (stale): the manager chat of \"{}\" changed while the card waited{suffix}. Nothing was changed; ask again if this chat should still be the manager.",
                snap.project.name
            )));
        }
        managers::AssignExpected::Assigned { replaced } => replaced,
    };

    let mut map = serde_json::Map::new();
    map.insert("outcome".into(), json!("assigned"));
    map.insert("project".into(), json!(snap.project.name));
    map.insert("sessionId".into(), json!(snap.session_id));
    if let Some(old) = replaced {
        map.insert("replaced".into(), json!(old));
    }
    map.insert("note".into(), json!("Message it with send_to_session. Its manager tools arrive the next time it starts."));
    Ok(Value::Object(map))
}

async fn run_unassign(s: &Server, caller: &str, args: Value) -> Result<Value, Refusal> {
    if is_unattended_turn(s, caller) {
        return Err(Refusal::Text(UNATTENDED_TURN_REFUSAL.into()));
    }
    let snap: Result<(Listed, String, Option<String>), String> = api::db(s.clone(), move |db| {
        let projects = projects_in_db(db)?;
        let project = match resolve_in(&args["project"], &projects) {
            Ok(p) => p.clone(),
            Err(e) => return Ok(Err(e)),
        };
        let Some((cur_id, _)) = manager_of_in_db(db, &project.path) else {
            return Ok(Err(format!(
                "\"{}\" has no manager chat; there is nothing to unassign.",
                project.name
            )));
        };
        let title = chat_title_in_db(db, &cur_id, &project.path);
        Ok(Ok((project, cur_id, title)))
    })
    .await
    .map_err(|e| Refusal::Text(format!("The manager tool failed: {}. Nothing more was done.", e.1)))?;
    let (project, cur_id, title) = snap.map_err(Refusal::Text)?;

    let summary = unassign_summary(&project.name, &cur_id, title.as_deref());
    let verdict = broker::request(
        s,
        super::ASSISTANT_PROJECT,
        caller,
        Ask {
            tool: UNASSIGN,
            input: json!({"project": project.name}),
            summary,
            connection_id: None,
            touches_private: false,
            always_ask: None,
        },
    )
    .await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved_with(
            UNASSIGN,
            &verdict,
            &json!({"project": project.name}),
        ));
    }

    // Atomically compare expected (project_key, session_id) and delete inside one IMMEDIATE transaction.
    let outcome = managers::unassign_by_assistant_expected(
        s.clone(),
        project.name.clone(),
        project.path.clone(),
        cur_id.clone(),
    )
    .await
    .map_err(|e| Refusal::Text(format!("The manager tool failed: {}. Nothing more was done.", e.1)))?;
    if matches!(outcome, managers::UnassignExpected::Stale) {
        return Err(Refusal::Text(format!(
            "Not unassigned (stale): the manager chat of \"{}\" changed while the card waited. Nothing was changed; read the managers again and ask the user.",
            project.name
        )));
    }
    Ok(json!({
        "outcome": "unassigned",
        "project": project.name,
        "sessionId": cur_id,
        "note": "The chat is kept; it is no longer the manager.",
    }))
}

pub(crate) async fn call(s: &Server, caller: &str, name: &str, args: Value) -> Result<Value, Refusal> {
    match name {
        ASSIGN => run_assign(s, caller, args).await,
        UNASSIGN => run_unassign(s, caller, args).await,
        other => Err(Refusal::Text(format!("Unknown manager tool: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assign_and_unassign_summaries_match_ts_wording() {
        let s1 = assign_summary(
            "demo",
            "11111111-1111-4111-8111-111111111111",
            Some("My Chat"),
            "claude",
            Some(1_700_000_000_000),
            "bypassPermissions",
            Some(("22222222-2222-4222-8222-222222222222", None)),
        );
        assert_eq!(
            s1["headline"],
            "Make \"My Chat\" the manager chat of \"demo\", replacing \"Session 22222222\""
        );
        assert!(s1["warning"].as_str().unwrap().contains(MANAGER_ASSIGN_BYPASS));
        assert!(s1["warning"].as_str().unwrap().contains(MANAGER_REPLACED_NOTE));
        assert_eq!(s1["facts"][4]["tone"], "warning");
        assert_eq!(s1["facts"][5]["label"], "Stops being the manager");

        let s2 = unassign_summary("demo", "11111111-1111-4111-8111-111111111111", None);
        assert_eq!(s2["headline"], "Stop \"Session 11111111\" being the manager chat of \"demo\"");
        assert_eq!(s2["warning"], MANAGER_UNASSIGN_NOTE);
    }

    fn setup_project_with_chats(s: &Server, root: &std::path::Path, sessions: &[&str]) -> (String, std::path::PathBuf) {
        let proj_dir = root.join("demo");
        let claude_projects = root.join("claude-projects");
        std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
        let path = proj_dir.to_string_lossy().into_owned();
        let slug: String = path.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '.') { '-' } else { c }).collect();
        let slug_dir = claude_projects.join(&slug);
        std::fs::create_dir_all(&slug_dir).expect("mkdir claude slug");
        let db = crate::storage::open(&s.home).expect("open db");
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [&path],
        )
        .expect("insert project");
        for sid in sessions {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo',?1,'2026-12-02T00:00:00.000Z')",
                [sid],
            )
            .expect("insert chat");
            std::fs::write(slug_dir.join(format!("{sid}.jsonl")), "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n")
                .expect("write transcript");
        }
        (path, claude_projects)
    }

    fn current_manager_id(s: &Server, project_key: &str) -> Option<String> {
        let db = crate::storage::open(&s.home).expect("open db");
        manager_of_in_db(&db, project_key).map(|(id, _)| id)
    }

    #[tokio::test]
    async fn two_writers_replace_keeps_new_manager_and_refuses_stale_snapshot() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let s = crate::test_server(tmp.path());
        let a = "11111111-1111-4111-8111-111111111111";
        let b = "22222222-2222-4222-8222-222222222222";
        let c = "33333333-3333-4333-8333-333333333333";
        let d = "44444444-4444-4444-8444-444444444444";
        let (key, claude_root) = setup_project_with_chats(&s, tmp.path(), &[a, b, c, d]);

        // Seed initial manager = A.
        let r0 = managers::assign_by_assistant_expected_in(s.clone(), "demo".into(), key.clone(), a.into(), None, claude_root.clone())
            .await
            .expect("seed A");
        assert!(matches!(r0, managers::AssignExpected::Assigned { replaced: None }), "got {r0:?}");
        assert_eq!(current_manager_id(&s, &key).as_deref(), Some(a));

        // 1) Two concurrent replace writers both expect A: one wins (B or C), the other gets StaleManager(Some(winner)),
        // and the winning manager stays stored.
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let t1 = {
            let (s, key, barrier, claude_root) = (s.clone(), key.clone(), barrier.clone(), claude_root.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                managers::assign_by_assistant_expected_in(s, "demo".into(), key, b.into(), Some(a.into()), claude_root).await
            })
        };
        let t2 = {
            let (s, key, barrier, claude_root) = (s.clone(), key.clone(), barrier.clone(), claude_root.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                managers::assign_by_assistant_expected_in(s, "demo".into(), key, c.into(), Some(a.into()), claude_root).await
            })
        };
        let (res_b, res_c) = tokio::join!(t1, t2);
        let res_b = res_b.expect("join t1").expect("db b");
        let res_c = res_c.expect("join t2").expect("db c");
        let winner = match (&res_b, &res_c) {
            (managers::AssignExpected::Assigned { replaced: Some(old) }, managers::AssignExpected::StaleManager(Some(now))) => {
                assert_eq!(old, a);
                assert_eq!(now, b);
                b
            }
            (managers::AssignExpected::StaleManager(Some(now)), managers::AssignExpected::Assigned { replaced: Some(old) }) => {
                assert_eq!(old, a);
                assert_eq!(now, c);
                c
            }
            other => panic!("expected exactly one winner and one stale loser, got {other:?}"),
        };
        assert_eq!(current_manager_id(&s, &key).as_deref(), Some(winner));

        // 2) Explicit interleaving: writer carrying stale snapshot `expected = A` trying to replace with D
        // must be refused as stale and leave `winner` intact.
        let stale = managers::assign_by_assistant_expected_in(s.clone(), "demo".into(), key.clone(), d.into(), Some(a.into()), claude_root)
            .await
            .expect("stale replace");
        assert!(matches!(stale, managers::AssignExpected::StaleManager(Some(ref now)) if now == winner));
        assert_eq!(current_manager_id(&s, &key).as_deref(), Some(winner));
    }

    #[tokio::test]
    async fn two_writers_unassign_vs_replace_keeps_new_manager_and_refuses_stale_unassign() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let s = crate::test_server(tmp.path());
        let a = "11111111-1111-4111-8111-111111111111";
        let b = "22222222-2222-4222-8222-222222222222";
        let c = "33333333-3333-4333-8333-333333333333";
        let (key, claude_root) = setup_project_with_chats(&s, tmp.path(), &[a, b, c]);

        // Seed initial manager = A.
        let r0 = managers::assign_by_assistant_expected_in(s.clone(), "demo".into(), key.clone(), a.into(), None, claude_root.clone())
            .await
            .expect("seed A");
        assert!(matches!(r0, managers::AssignExpected::Assigned { replaced: None }), "got {r0:?}");

        // 1) Explicit interleaving: writer 2 replaces A -> B, then writer 1 executes unassign with snapshot expected = A.
        // Writer 1 must get Stale BEFORE deleting, and B must remain the manager.
        let r1 = managers::assign_by_assistant_expected_in(s.clone(), "demo".into(), key.clone(), b.into(), Some(a.into()), claude_root.clone())
            .await
            .expect("replace A->B");
        assert!(matches!(r1, managers::AssignExpected::Assigned { replaced: Some(ref old) } if old == a));

        let stale_unassign = managers::unassign_by_assistant_expected(s.clone(), "demo".into(), key.clone(), a.into())
            .await
            .expect("stale unassign");
        assert!(matches!(stale_unassign, managers::UnassignExpected::Stale));
        assert_eq!(current_manager_id(&s, &key).as_deref(), Some(b));

        // 2) Concurrent Barrier race between unassign(expected = B) and replace(expected = B -> C):
        // exactly one wins; if replace wins, unassign gets Stale and C stays intact; if unassign wins, replace gets StaleManager(None).
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let t_unassign = {
            let (s, key, barrier) = (s.clone(), key.clone(), barrier.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                managers::unassign_by_assistant_expected(s, "demo".into(), key, b.into()).await
            })
        };
        let t_replace = {
            let (s, key, barrier, claude_root) = (s.clone(), key.clone(), barrier.clone(), claude_root.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                managers::assign_by_assistant_expected_in(s, "demo".into(), key, c.into(), Some(b.into()), claude_root).await
            })
        };
        let (u_res, r_res) = tokio::join!(t_unassign, t_replace);
        let u_res = u_res.expect("join unassign").expect("db unassign");
        let r_res = r_res.expect("join replace").expect("db replace");
        match (&u_res, &r_res) {
            (managers::UnassignExpected::Stale, managers::AssignExpected::Assigned { replaced: Some(old) }) => {
                assert_eq!(old, b);
                assert_eq!(current_manager_id(&s, &key).as_deref(), Some(c));
            }
            (managers::UnassignExpected::Unassigned, managers::AssignExpected::StaleManager(None)) => {
                assert_eq!(current_manager_id(&s, &key), None);
            }
            other => panic!("unexpected concurrent unassign/replace result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn stale_project_key_refuses_assign_and_unassign_without_modifying_other_project() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let s = crate::test_server(tmp.path());
        let a = "11111111-1111-4111-8111-111111111111";
        let b = "22222222-2222-4222-8222-222222222222";
        let (key, claude_root) = setup_project_with_chats(&s, tmp.path(), &[a, b]);
        let r0 = managers::assign_by_assistant_expected_in(s.clone(), "demo".into(), key.clone(), a.into(), None, claude_root.clone())
            .await
            .expect("seed A");
        assert!(matches!(r0, managers::AssignExpected::Assigned { replaced: None }), "got {r0:?}");

        let wrong_key = tmp.path().join("other").to_string_lossy().into_owned();
        let bad_assign = managers::assign_by_assistant_expected_in(s.clone(), "demo".into(), wrong_key.clone(), b.into(), Some(a.into()), claude_root)
            .await
            .expect("wrong key assign");
        assert!(matches!(bad_assign, managers::AssignExpected::StaleTarget(_)));
        let bad_unassign = managers::unassign_by_assistant_expected(s.clone(), "demo".into(), wrong_key, a.into())
            .await
            .expect("wrong key unassign");
        assert!(matches!(bad_unassign, managers::UnassignExpected::Stale));
        assert_eq!(current_manager_id(&s, &key).as_deref(), Some(a));
    }

    #[tokio::test]
    async fn unassign_returns_stale_when_project_path_moved_after_snapshot_keeping_row_and_settings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let s = crate::test_server(tmp.path());
        let a = "11111111-1111-4111-8111-111111111111";
        let b = "22222222-2222-4222-8222-222222222222";
        let (old_key, claude_root) = setup_project_with_chats(&s, tmp.path(), &[a, b]);

        // Seed initial manager = A under old_key.
        let r0 = managers::assign_by_assistant_expected_in(
            s.clone(),
            "demo".into(),
            old_key.clone(),
            a.into(),
            None,
            claude_root.clone(),
        )
        .await
        .expect("seed A");
        assert!(matches!(r0, managers::AssignExpected::Assigned { replaced: None }), "got {r0:?}");
        assert_eq!(current_manager_id(&s, &old_key).as_deref(), Some(a));

        // Simulate PATCH /api/projects/demo moving projects.path to a new folder while the card waited,
        // leaving manager_chats still holding the old manager row under old_key.
        let moved_path = tmp.path().join("demo-moved");
        std::fs::create_dir_all(&moved_path).expect("mkdir moved");
        let new_key = moved_path.to_string_lossy().into_owned();
        {
            let db = crate::storage::open(&s.home).expect("open db");
            db.execute("UPDATE projects SET path=?1 WHERE name='demo'", [&new_key])
                .expect("move project path");
        }

        // Unassign carrying the pre-move snapshot `(demo, old_key, a)` must see the path mismatch
        // in the same IMMEDIATE transaction and return Stale without touching manager_chats or
        // copying into manager_project_settings.
        let unassign_res = managers::unassign_by_assistant_expected(
            s.clone(),
            "demo".into(),
            old_key.clone(),
            a.into(),
        )
        .await
        .expect("stale moved unassign");
        assert!(matches!(unassign_res, managers::UnassignExpected::Stale), "got {unassign_res:?}");

        // Assign carrying the same stale pre-move snapshot must also return StaleTarget.
        let assign_res = managers::assign_by_assistant_expected_in(
            s.clone(),
            "demo".into(),
            old_key.clone(),
            b.into(),
            Some(a.into()),
            claude_root,
        )
        .await
        .expect("stale moved assign");
        assert!(matches!(assign_res, managers::AssignExpected::StaleTarget(_)), "got {assign_res:?}");

        // Verify the manager_chats row under old_key and manager_project_settings stayed completely intact.
        assert_eq!(current_manager_id(&s, &old_key).as_deref(), Some(a));
        let db = crate::storage::open(&s.home).expect("open db");
        let settings_count: i64 = db
            .query_row(
                "SELECT count(*) FROM manager_project_settings WHERE project_key=?1",
                [&old_key],
                |r| r.get(0),
            )
            .expect("count manager_project_settings");
        assert_eq!(settings_count, 0, "stale unassign must not copy row into manager_project_settings");
        let row_still_there: i64 = db
            .query_row(
                "SELECT count(*) FROM manager_chats WHERE project_key=?1 AND session_id=?2",
                rusqlite::params![&old_key, a],
                |r| r.get(0),
            )
            .expect("count manager_chats");
        assert_eq!(row_still_there, 1, "stale unassign must leave manager_chats row untouched");
    }
}
