//! Scan, caching and the joined answer, against transcripts written into a temp folder.
use super::*;
use std::{fs, io::Write, sync::Arc, time::{Duration, SystemTime}};

/// Forward slashes keep the fixture valid JSON on every platform.
const ALPHA: &str = "D:/Projects/alpha";

fn line(session_msg: &str, ts: &str, model: &str, usage: &str, cwd: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"cwd\":\"{cwd}\",\"uuid\":\"u-{session_msg}\",\"message\":{{\"id\":\"{session_msg}\",\"model\":\"{model}\",\"usage\":{usage}}}}}\n"
    )
}

/// A usage object with no TTL split, as older transcripts have.
fn usage(input: u64, output: u64, read: u64, write: u64) -> String {
    format!("{{\"input_tokens\":{input},\"output_tokens\":{output},\"cache_read_input_tokens\":{read},\"cache_creation_input_tokens\":{write}}}")
}

/// A usage object whose cache writes are split by lifetime: `write_1h` of `write` were one-hour writes.
fn usage_1h(input: u64, output: u64, read: u64, write: u64, write_1h: u64) -> String {
    format!(
        "{{\"input_tokens\":{input},\"output_tokens\":{output},\"cache_read_input_tokens\":{read},\"cache_creation_input_tokens\":{write},\
         \"cache_creation\":{{\"ephemeral_5m_input_tokens\":{},\"ephemeral_1h_input_tokens\":{write_1h}}}}}",
        write - write_1h
    )
}

fn recent(minutes_ago: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::minutes(minutes_ago)).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::File::create(path).unwrap().write_all(text.as_bytes()).unwrap();
}

/// A transcripts folder with one chat on two models, a subagent, an old message, a synthetic one and a duplicated block.
fn fixture(root: &Path) {
    let main = root.join("D--Projects-alpha").join("sess-a.jsonl");
    let mut text = String::new();
    text.push_str("{\"type\":\"ai-title\",\"aiTitle\":\"Fix the alpha bug\"}\n");
    text.push_str("{\"type\":\"user\",\"timestamp\":\"2020-01-01T00:00:00.000Z\",\"message\":{\"content\":\"hello\"}}\n");
    // The same message id twice (one per content block): counted once, with the larger output.
    text.push_str(&line("m1", &recent(30), "claude-opus-5-5", &usage_1h(10, 5, 1000, 100, 30), ALPHA));
    text.push_str(&line("m1", &recent(30), "claude-opus-5-5", &usage_1h(10, 40, 1000, 100, 30), ALPHA));
    text.push_str(&line("m2", &recent(20), "claude-sonnet-5-5", &usage(1, 2, 3, 4), ALPHA));
    text.push_str(&line("m3", &recent(10), "<synthetic>", &usage(99, 99, 99, 99), ALPHA));
    text.push_str(&line("m4", "2020-01-01T00:00:00.000Z", "claude-opus-5-5", &usage(7, 7, 7, 7), ALPHA));
    write(&main, &text);
    write(&root.join("D--Projects-alpha").join("sess-a").join("subagents").join("agent-1.jsonl"), &line("s1", &recent(5), "claude-haiku-5-5", &usage(2, 2, 2, 2), ALPHA));
    write(&root.join("D--Projects-beta").join("sess-b.jsonl"), &line("b1", &recent(15), "claude-opus-5-5", &usage(0, 100, 0, 0), "D:/Projects/beta"));
}

fn cutoff(hours: i64) -> (String, SystemTime) {
    let t = chrono::Utc::now() - chrono::Duration::hours(hours);
    (t.format("%Y-%m-%dT%H:%M:%S").to_string(), SystemTime::now() - Duration::from_secs(hours as u64 * 3600))
}

fn find<'a>(scan: &'a scan::Scan, id: &str) -> &'a scan::SessionUsage {
    scan.sessions.iter().find(|s| s.session_id == id).unwrap_or_else(|| panic!("no session {id}"))
}

#[test]
fn a_scan_counts_each_message_once_inside_the_window_and_folds_in_the_subagents() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let (text, time) = cutoff(24);
    let scan = scan::scan(tmp.path(), &text, time);
    assert_eq!(scan.sessions.len(), 2);
    let a = find(&scan, "sess-a");
    assert_eq!(a.title.as_deref(), Some("Fix the alpha bug"));
    assert_eq!(a.cwd.as_deref(), Some(ALPHA));
    assert_eq!(a.messages, 3, "m1 once, m2, and the subagent's s1; the synthetic and the old one are out");
    let opus = tokens::Tokens { input: 10, output: 40, cache_read: 1000, cache_write: 100, cache_write_1h: 30 };
    assert_eq!(a.per_model["claude-opus-5-5"].tokens, opus, "the one-hour part of the cache writes is kept");
    assert_eq!(a.per_model["claude-sonnet-5-5"].tokens, tokens::Tokens { input: 1, output: 2, cache_read: 3, cache_write: 4, cache_write_1h: 0 });
    assert_eq!(a.per_model["claude-haiku-5-5"].tokens.all(), 8);
    assert!(!a.per_model.contains_key("<synthetic>"));
    assert_eq!(find(&scan, "sess-b").per_model["claude-opus-5-5"].tokens.output, 100);
    // Each message is priced on its own, with the one-hour writes at the higher rate.
    assert!((a.per_model["claude-opus-5-5"].cost - tokens::message_cost("claude-opus-5-5", &opus)).abs() < 1e-12);
    assert!(a.per_model["claude-opus-5-5"].cost > tokens::message_cost("claude-opus-5-5", &tokens::Tokens { cache_write_1h: 0, ..opus }));
}

#[test]
fn a_message_takes_its_time_from_its_own_timestamp_not_from_one_inside_a_tool_input() {
    let tmp = tempfile::tempdir().unwrap();
    // The record's own timestamp comes last; another `timestamp` key sits earlier in the line, inside a tool call's input.
    let decoy_line = |id: &str, own: &str, decoy: &str| {
        format!(
            "{{\"type\":\"assistant\",\"message\":{{\"id\":\"{id}\",\"model\":\"claude-opus-5-5\",\"usage\":{},\"content\":[{{\"type\":\"tool_use\",\"input\":{{\"timestamp\":\"{decoy}\"}}}}]}},\"timestamp\":\"{own}\",\"cwd\":\"{ALPHA}\"}}\n",
            usage(1, 2, 3, 4)
        )
    };
    // Recent record, old decoy: counted. Old record, recent decoy: not counted.
    write(&tmp.path().join("D--Projects-alpha").join("sess-d.jsonl"), &decoy_line("d1", &recent(3), "2020-01-01T00:00:00Z"));
    write(&tmp.path().join("D--Projects-alpha").join("sess-e.jsonl"), &decoy_line("e1", "2020-01-01T00:00:00.000Z", &recent(3)));
    let (text, time) = cutoff(24);
    let scan = scan::scan(tmp.path(), &text, time);
    assert_eq!(find(&scan, "sess-d").messages, 1);
    assert!(scan.sessions.iter().all(|s| s.session_id != "sess-e"));
}

#[test]
fn a_file_older_than_the_window_is_never_opened_and_a_short_window_drops_older_messages() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(tmp.path());
    let old = tmp.path().join("D--Projects-beta").join("sess-b.jsonl");
    fs::File::options().write(true).open(&old).unwrap().set_modified(SystemTime::now() - Duration::from_secs(72 * 3600)).unwrap();
    let (text, time) = cutoff(24);
    let scan = scan::scan(tmp.path(), &text, time);
    assert_eq!(scan.files_skipped_old, 1);
    assert!(scan.sessions.iter().all(|s| s.session_id != "sess-b"));
    // Only the last 12 minutes: m1 (30 min ago) and m2 (20 min) fall out, the subagent's (5 min) stays.
    let narrow_from = (chrono::Utc::now() - chrono::Duration::minutes(12)).format("%Y-%m-%dT%H:%M:%S").to_string();
    let narrow = scan::scan(tmp.path(), &narrow_from, SystemTime::now() - Duration::from_secs(3600));
    assert_eq!(narrow.sessions.iter().find(|s| s.session_id == "sess-a").unwrap().messages, 1);
}

#[test]
fn a_missing_folder_scans_to_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (text, time) = cutoff(1);
    let scan = scan::scan(&tmp.path().join("nope"), &text, time);
    assert!(scan.sessions.is_empty() && scan.files_read == 0);
}

#[test]
fn arguments_are_checked() {
    assert_eq!(parse(&json!({})).unwrap(), (48, By::Project, 10));
    assert_eq!(parse(&json!({"hours": 168, "group_by": "chat", "top": 50})).unwrap(), (168, By::Chat, 50));
    for bad in [json!({"hours": 0}), json!({"hours": 169}), json!({"hours": 1.5}), json!({"hours": "48"}), json!({"top": 0}), json!({"top": 51}), json!({"group_by": "weekday"}), json!({"group_by": 3})] {
        assert!(parse(&bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn the_answer_joins_projects_titles_and_accounts_and_states_that_it_is_an_estimate() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let s = crate::test_server(&home);
    let transcripts = tmp.path().join("claude-projects");
    fixture(&transcripts);
    {
        let db = s._db_anchor.lock().unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('Alpha','D:/Projects/alpha',0)", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('sess-a','Alpha','QL Alpha chat','now')", []).unwrap();
        db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude','acc-1','{\"label\":\"Alden (Nxsys)\"}','x')", []).unwrap();
        db.execute("INSERT INTO managed_session_accounts(session,provider,account) VALUES('sess-a','claude','acc-1')", []).unwrap();
    }
    let by_chat = answer_at(&s, &transcripts, &json!({"group_by": "chat", "hours": 24}), &Scope::All).await.unwrap();
    assert_eq!(by_chat["estimate"], true);
    assert_eq!(by_chat["prices"]["prices"][0]["model"], "claude-opus-5-6");
    assert_eq!(by_chat["prices"]["prices"][0]["input"], 4.0);
    assert_eq!(by_chat["window"]["hours"], 24);
    let groups = by_chat["groups"].as_array().unwrap();
    let chat = |id: &str| groups.iter().find(|g| g["session_id"] == id).unwrap_or_else(|| panic!("no chat {id}"));
    let (a, b) = (chat("sess-a"), chat("sess-b"));
    assert_eq!(a["label"], "QL Alpha chat", "PPM's own title wins over the transcript's");
    assert_eq!(a["project"], "Alpha");
    assert_eq!(a["account"], "Alden (Nxsys)");
    assert_eq!(b["account"], "(not recorded)");
    assert!(b["label"].as_str().unwrap().starts_with("(untitled)"));
    assert!(b["share_pct"].as_f64().unwrap() > a["share_pct"].as_f64().unwrap(), "sess-b's 100 Opus output tokens outweigh sess-a");

    let by_project = answer_at(&s, &transcripts, &json!({"group_by": "project"}), &Scope::All).await.unwrap();
    let projects: Vec<&str> = by_project["groups"].as_array().unwrap().iter().map(|g| g["label"].as_str().unwrap()).collect();
    assert!(projects.contains(&"Alpha"));
    assert!(projects.iter().any(|p| p.starts_with("(no project)")), "a chat in a folder that is no project is placed by its folder: {projects:?}");

    let by_account = answer_at(&s, &transcripts, &json!({"group_by": "account"}), &Scope::All).await.unwrap();
    assert_eq!(by_account["groups"].as_array().unwrap().len(), 2);
    assert!(by_account["total"]["tokens"]["all"].as_u64().unwrap() > 0);
    let text = by_account.to_string();
    assert!(!text.contains("claude-projects") && !text.contains(&tmp.path().to_string_lossy().to_string()), "no local path in the answer");
}

#[tokio::test]
async fn a_second_call_inside_five_minutes_reuses_the_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::test_server(tmp.path().join("home"));
    let transcripts = tmp.path().join("cache-projects");
    fixture(&transcripts);
    let first = answer_at(&s, &transcripts, &json!({"hours": 6}), &Scope::All).await.unwrap();
    assert_eq!(first["scan"]["cached"], false);
    // A new transcript written after the first scan is not seen while the cache holds.
    write(&transcripts.join("D--Projects-gamma").join("sess-c.jsonl"), &line("c1", &recent(1), "claude-opus-5-5", &usage(0, 1, 0, 0), "D:/Projects/gamma"));
    let second = answer_at(&s, &transcripts, &json!({"hours": 6, "group_by": "model"}), &Scope::All).await.unwrap();
    assert_eq!(second["scan"]["cached"], true);
    assert_eq!(second["total"]["sessions"], first["total"]["sessions"]);
    // Another window length is its own scan, and sees the new file.
    let other = answer_at(&s, &transcripts, &json!({"hours": 7}), &Scope::All).await.unwrap();
    assert_eq!(other["scan"]["cached"], false);
    assert_eq!(other["total"]["sessions"].as_u64().unwrap(), first["total"]["sessions"].as_u64().unwrap() + 1);
}

/// Two projects whose chat titles and ids must not cross: "Alpha" (sess-a) and "Beta" (sess-b).
async fn two_projects(tmp: &Path) -> (Server, PathBuf) {
    let s = crate::test_server(tmp.join("home"));
    let transcripts = tmp.join("scope-projects");
    fixture(&transcripts);
    // A chat in a folder that is no registered project, whose name stands for a client.
    write(&transcripts.join("D--Projects-client-secret-corp").join("sess-f.jsonl"), &line("f1", &recent(8), "claude-sonnet-5-5", &usage(0, 50, 0, 0), "D:/Projects/client-secret-corp"));
    let db = s._db_anchor.lock().unwrap();
    db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude','acc-b','{\"label\":\"Beta Account\"}','x')", []).unwrap();
    db.execute("INSERT INTO managed_session_accounts(session,provider,account) VALUES('sess-b','claude','acc-b')", []).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('Alpha','D:/Projects/alpha',0)", []).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('Beta','D:/Projects/beta',1)", []).unwrap();
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('sess-a','Alpha','Alpha payroll chat','now')", []).unwrap();
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('sess-b','Beta','Beta client secret chat','now')", []).unwrap();
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES('__assistant__','D:/assistant-home',2)", []).unwrap();
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('assistant-chat','__assistant__','Assistant','now')", []).unwrap();
    drop(db);
    (s, transcripts)
}

#[tokio::test]
async fn a_chat_sees_its_own_projects_chats_and_other_projects_only_as_one_line_each() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, transcripts) = two_projects(tmp.path()).await;
    let alpha = Scope::Project("Alpha".into());
    let by_chat = answer_at(&s, &transcripts, &json!({"group_by": "chat"}), &alpha).await.unwrap();
    let text = by_chat.to_string();
    assert!(text.contains("Alpha payroll chat") && text.contains("sess-a"), "its own chat is named: {text}");
    for secret in ["Beta client secret chat", "sess-b"] {
        assert!(!text.contains(secret), "{secret} leaked to another project's chat: {text}");
    }
    let groups = by_chat["groups"].as_array().unwrap();
    let beta = groups.iter().find(|g| g["project"] == "Beta").expect("Beta is one aggregated line");
    assert_eq!(beta["aggregated"], true);
    assert_eq!(beta["label"], "Beta (other project, all its chats)");
    assert!(beta.get("session_id").is_none() && beta.get("account").is_none());
    assert_eq!(by_chat["total"]["sessions"], 3, "the totals still count every project");

    // The other groupings carry counts only, so another project appears by name and tokens and nothing else.
    let by_project = answer_at(&s, &transcripts, &json!({"group_by": "project"}), &alpha).await.unwrap();
    let labels: Vec<&str> = by_project["groups"].as_array().unwrap().iter().map(|g| g["label"].as_str().unwrap()).collect();
    assert!(labels.contains(&"Alpha") && labels.contains(&"Beta"), "{labels:?}");
    assert!(!by_project.to_string().contains("sess-b") && !by_project.to_string().contains("Beta client secret chat"));
    let by_model = answer_at(&s, &transcripts, &json!({"group_by": "model"}), &alpha).await.unwrap();
    assert!(!by_model.to_string().contains("Beta client secret chat"));
}

#[tokio::test]
async fn another_projects_account_and_a_folder_that_is_no_project_are_not_named() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, transcripts) = two_projects(tmp.path()).await;
    let alpha = Scope::Project("Alpha".into());
    let labels = |v: &Value| -> Vec<String> { v["groups"].as_array().unwrap().iter().map(|g| g["label"].as_str().unwrap().to_owned()).collect() };

    // An account only another project's chat used is counted in one "(other projects)" bucket.
    let by_account = answer_at(&s, &transcripts, &json!({"group_by": "account"}), &alpha).await.unwrap();
    assert!(!by_account.to_string().contains("Beta Account"), "{by_account}");
    let accounts = labels(&by_account);
    assert!(accounts.contains(&"(other projects)".to_owned()) && accounts.contains(&"(not recorded)".to_owned()), "{accounts:?}");

    // A folder that is no project is just "(no project)", by project and inside a chat line.
    let by_project = answer_at(&s, &transcripts, &json!({"group_by": "project"}), &alpha).await.unwrap();
    assert!(labels(&by_project).contains(&"(no project)".to_owned()), "{by_project}");
    let by_chat = answer_at(&s, &transcripts, &json!({"group_by": "chat"}), &alpha).await.unwrap();
    for text in [by_account.to_string(), by_project.to_string(), by_chat.to_string()] {
        assert!(!text.contains("client-secret-corp"), "a folder name leaked: {text}");
    }

    // The user's own view names both.
    let all_account = answer_at(&s, &transcripts, &json!({"group_by": "account"}), &Scope::All).await.unwrap();
    assert!(labels(&all_account).contains(&"Beta Account".to_owned()));
    let all_project = answer_at(&s, &transcripts, &json!({"group_by": "project"}), &Scope::All).await.unwrap();
    assert!(labels(&all_project).iter().any(|l| l.contains("client-secret-corp")), "{all_project}");
}

#[tokio::test]
async fn callers_that_arrive_together_share_one_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shared-scan");
    fixture(&root);
    let (a, b, c) = tokio::join!(cache::scanned(&root, 5), cache::scanned(&root, 5), cache::scanned(&root, 5));
    let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
    assert!(Arc::ptr_eq(&a.scan, &b.scan) && Arc::ptr_eq(&b.scan, &c.scan), "three callers, one scan");
    assert!(a.age_s.is_none(), "this run waited for the scan it started");
}

#[tokio::test]
async fn a_scan_whose_caller_gave_up_still_finishes_and_is_kept_for_the_next_call() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("abandoned-scan");
    fixture(&root);
    // The caller's future is dropped as soon as it has started the scan.
    drop(tokio::time::timeout(Duration::ZERO, cache::scanned(&root, 9)).await);
    let next = cache::scanned(&root, 9).await.unwrap();
    let again = cache::scanned(&root, 9).await.unwrap();
    assert!(Arc::ptr_eq(&next.scan, &again.scan), "the next call reads the scan the dropped one started, not a second one");
    assert!(again.age_s.is_some() && !again.stale);
}

#[tokio::test]
async fn the_assistant_and_the_user_see_every_projects_chats_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, transcripts) = two_projects(tmp.path()).await;
    let all = answer_at(&s, &transcripts, &json!({"group_by": "chat"}), &Scope::All).await.unwrap().to_string();
    assert!(all.contains("Beta client secret chat") && all.contains("sess-b") && all.contains("Alpha payroll chat"), "{all}");
    assert_eq!(scope_for_session(&s, "assistant-chat").await, Scope::All);
    assert_eq!(scope_for_session(&s, "sess-a").await, Scope::Project("Alpha".into()));
    assert_eq!(scope_for_session(&s, "sess-b").await, Scope::Project("Beta".into()));
}

#[tokio::test]
async fn a_chat_with_no_project_on_record_sees_no_chat_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, transcripts) = two_projects(tmp.path()).await;
    let scope = scope_for_session(&s, "never-recorded").await;
    assert_eq!(scope, Scope::Project(String::new()));
    let text = answer_at(&s, &transcripts, &json!({"group_by": "chat"}), &scope).await.unwrap().to_string();
    for hidden in ["Alpha payroll chat", "Beta client secret chat", "sess-a", "sess-b"] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
}
