//! `open_for_user` (TS `open-for-user-tool.test.ts`, `user-device-registry.test.ts`, `open-for-user-broker.test.ts`).
use super::*;
use std::sync::Arc;

fn body(result: &Value) -> Value {
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap_or_else(|_| json!(result["content"][0]["text"]))
}

#[test]
fn a_device_is_the_last_one_the_user_spoke_from_while_it_is_recent() {
    let d = UserDevices::default();
    d.note("s", UserDevice::Browser { client_id: "tab-aaaaaaaa".into(), at: 1_000 });
    d.note("s", UserDevice::Telegram { chat_id: "42".into(), at: 2_000 });
    assert_eq!(d.current("s", 2_000), Some(UserDevice::Telegram { chat_id: "42".into(), at: 2_000 }));
    assert_eq!(d.current("s", 2_000 + USER_DEVICE_FRESH_MS), Some(UserDevice::Telegram { chat_id: "42".into(), at: 2_000 }));
    assert_eq!(d.current("s", 2_001 + USER_DEVICE_FRESH_MS), None, "an hour-old answer is no device");
    assert_eq!(d.current("other", 2_000), None);
}

#[test]
fn an_older_tab_with_no_id_leaves_no_earlier_device_standing_in() {
    let d = UserDevices::default();
    d.note("s", UserDevice::Telegram { chat_id: "42".into(), at: 1 });
    d.answered_from_tab("s", None, 2);
    assert_eq!(d.current("s", 2), None);
    d.answered_from_tab("s", Some("tab-aaaaaaaa"), 3);
    assert_eq!(d.current("s", 3), Some(UserDevice::Browser { client_id: "tab-aaaaaaaa".into(), at: 3 }));
}

#[test]
fn a_program_s_socket_moves_nothing() {
    let d = UserDevices::default();
    d.note("s", UserDevice::Telegram { chat_id: "42".into(), at: 1 });
    // A script schedule's `ai.chat` or the CLI: an origin or a non-viewer socket.
    d.from_chat_socket("s", Some("tab-bbbbbbbb"), true, 2);
    assert_eq!(d.current("s", 2), Some(UserDevice::Telegram { chat_id: "42".into(), at: 1 }));
    d.from_chat_socket("s", Some("tab-bbbbbbbb"), false, 3);
    assert_eq!(d.current("s", 3), Some(UserDevice::Browser { client_id: "tab-bbbbbbbb".into(), at: 3 }));
}

#[test]
fn a_card_answer_names_its_device_by_channel() {
    let d = UserDevices::default();
    d.note_actor("s", &json!({"channel":"telegram","telegramChatId":"77"}), 5);
    assert_eq!(d.current("s", 5), Some(UserDevice::Telegram { chat_id: "77".into(), at: 5 }));
    d.note_actor("s", &json!({"channel":"ppm","clientId":"tab-cccccccc"}), 6);
    assert_eq!(d.current("s", 6), Some(UserDevice::Browser { client_id: "tab-cccccccc".into(), at: 6 }));
    // A malformed id is no id.
    d.note_actor("s", &json!({"channel":"ppm","clientId":"x"}), 7);
    assert_eq!(d.current("s", 7), None);
}

#[test]
fn the_oldest_chats_go_first_past_the_cap() {
    let d = UserDevices::default();
    for i in 0..(MAX_SESSIONS + 3) {
        d.note(&format!("s{i}"), UserDevice::Telegram { chat_id: "1".into(), at: 1 });
    }
    assert_eq!(d.current("s0", 1), None);
    assert_eq!(d.current("s2", 1), None);
    assert!(d.current("s3", 1).is_some());
    assert!(d.current(&format!("s{}", MAX_SESSIONS + 2), 1).is_some());
}

#[test]
fn a_tab_gets_a_request_once_on_its_newest_socket_and_only_with_a_current_token() {
    let g = GlobalClients::default();
    let (old_tx, mut old_rx) = mpsc::unbounded_channel();
    let (new_tx, mut new_rx) = mpsc::unbounded_channel();
    let (other_tx, mut other_rx) = mpsc::unbounded_channel();
    g.register("tab-aaaaaaaa".into(), Some("t".into()), old_tx);
    let newest = g.register("tab-aaaaaaaa".into(), Some("t".into()), new_tx);
    g.register("tab-bbbbbbbb".into(), Some("t".into()), other_tx);
    let current = |t: Option<&str>| t == Some("t");
    assert_eq!(g.send_to("tab-aaaaaaaa", "hi", &current), 1);
    assert_eq!(new_rx.try_recv().unwrap(), "hi");
    assert!(old_rx.try_recv().is_err(), "one socket only");
    assert!(other_rx.try_recv().is_err(), "never another tab");
    // A rotated token gets nothing.
    assert_eq!(g.send_to("tab-aaaaaaaa", "hi", &|t| t == Some("rotated")), 0);
    // A socket that went: the older one of the same tab takes it.
    g.unregister(newest);
    assert_eq!(g.send_to("tab-aaaaaaaa", "again", &current), 1);
    assert_eq!(old_rx.try_recv().unwrap(), "again");
    assert_eq!(g.send_to("tab-zzzzzzzz", "x", &current), 0);
}

#[tokio::test]
async fn the_broker_takes_only_the_answer_of_the_tab_it_asked() {
    let broker = Arc::new(Broker::default());
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let asking = {
        let broker = broker.clone();
        tokio::spawn(async move {
            broker.open("tab-aaaaaaaa", json!({"type":"user_open","kind":"file","projectName":"p","filePath":"a.rs"}), Duration::from_secs(5), |f| {
                tx.send(f.to_owned()).unwrap();
                1
            })
            .await
        })
    };
    let sent: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
    let id = sent["requestId"].as_str().unwrap().to_owned();
    assert_eq!(sent["filePath"], "a.rs");
    let answer = json!({"type":USER_OPEN_RESULT_EVENT,"requestId":id,"ok":false,"error":"no such tab"});
    assert!(!broker.settle(Some("tab-bbbbbbbb"), &answer), "another tab's answer is dropped");
    assert!(!broker.settle(None, &answer));
    assert!(!broker.settle(Some("tab-aaaaaaaa"), &json!({"type":USER_OPEN_RESULT_EVENT,"requestId":"bad id!","ok":true})));
    assert!(broker.settle(Some("tab-aaaaaaaa"), &answer));
    assert!(!broker.settle(Some("tab-aaaaaaaa"), &answer), "settled once");
    assert_eq!(asking.await.unwrap(), Outcome::Failed("no such tab".into()));
}

#[tokio::test]
async fn the_broker_answers_no_device_when_nothing_took_it_and_timeout_when_nobody_answered() {
    let broker = Broker::default();
    assert_eq!(broker.open("tab-aaaaaaaa", json!({}), Duration::from_secs(5), |_| 0).await, Outcome::NoDevice);
    assert_eq!(broker.open("tab-aaaaaaaa", json!({}), Duration::from_millis(20), |_| 1).await, Outcome::Timeout);
    assert!(broker.pending.lock().unwrap().is_empty());
}

#[test]
fn six_calls_a_minute_per_chat() {
    let l = Limiter::default();
    for i in 0..PER_MINUTE as i64 {
        assert!(l.take("s", i));
    }
    assert!(!l.take("s", 59_999));
    assert!(l.take("other", 59_999));
    assert!(l.take("s", 60_000), "the first call left the window");
}

#[test]
fn exactly_one_of_chat_and_file_and_nothing_else() {
    assert_eq!(parse_args(&json!({"chat":" abc "})), Ok(Ask::Chat("abc".into())));
    assert_eq!(parse_args(&json!({"file":"src/a.rs"})), Ok(Ask::File("src/a.rs".into())));
    assert!(parse_args(&json!({})).unwrap_err().contains("exactly one"));
    assert!(parse_args(&json!({"chat":"a","file":"b"})).unwrap_err().contains("exactly one"));
    assert!(parse_args(&json!({"url":"https://x"})).unwrap_err().starts_with("Unknown field `url`"));
    assert!(parse_args(&json!({"chat":"x".repeat(257)})).unwrap_err().contains("session id"));
}

#[test]
fn links_open_the_chat_or_the_file_from_the_phone_s_address() {
    let chat = Target::Chat { project_name: "my app".into(), session_id: "s1".into(), provider_id: "codex".into(), title: "T".into() };
    assert_eq!(link_of("https://ppm.example/", &chat), format!("https://ppm.example{}", crate::notifications::format::notification_path("my app", "s1", Some("codex"), None)));
    let file = Target::File { project_name: "my app".into(), file_path: "src/a b.rs".into() };
    assert_eq!(link_of("http://h:1", &file), "http://h:1/project/my%20app/editor/src/a%20b.rs");
    assert_eq!(file.label(), "Open a b.rs");
    assert_eq!(chat.label(), "Open chat · T");
    assert_eq!(chat.request()["type"], USER_OPEN_EVENT);
    assert_eq!(file.request(), json!({"type":"user_open","kind":"file","projectName":"my app","filePath":"src/a b.rs"}));
}

#[test]
fn every_answer_names_what_it_was_about() {
    let chat = Target::Chat { project_name: "p".into(), session_id: "s1".into(), provider_id: "claude".into(), title: "Fix".into() };
    let opened = body(&browser_answer(&chat, Outcome::Opened));
    assert_eq!(opened, json!({"kind":"chat","chat":"s1","title":"Fix","status":"opened","message":"The chat \"Fix\" is open on the user's screen."}));
    let failed = browser_answer(&chat, Outcome::Failed("nope".into()));
    assert_eq!(failed["isError"], true);
    assert_eq!(body(&failed)["status"], "failed");
    assert_eq!(body(&browser_answer(&chat, Outcome::Timeout))["status"], "timeout");
    assert_eq!(body(&browser_answer(&chat, Outcome::NoDevice))["status"], "no-device");
    assert_eq!(body(&no_recent_device(&chat))["status"], "no-device");
    assert_eq!(body(&telegram_answer(&chat, true))["status"], "link_sent");
    assert_eq!(body(&telegram_answer(&chat, false))["status"], "no-device");
    assert_eq!(body(&rate_limited())["status"], "refused");
}

struct Rig {
    _tmp: tempfile::TempDir,
    s: crate::Server,
    project: std::path::PathBuf,
    manager: String,
}

async fn session(s: &crate::Server, project: &'static str, title: &'static str, codex: bool) -> String {
    crate::api::db(s.clone(), move |db| Ok(crate::chat::sessions::insert_session(db, project, title, codex)?.0)).await.unwrap()
}

async fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("demo");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/a.rs"), "fn main() {}").unwrap();
    let s = crate::test_server(tmp.path().join("home"));
    let (demo, other) = (project.to_string_lossy().into_owned(), tmp.path().join("other").to_string_lossy().into_owned());
    crate::api::db(s.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&demo])?;
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('other',?1,1)", [&other])?;
        Ok(())
    })
    .await
    .unwrap();
    let manager = session(&s, "demo", "Manager", false).await;
    let (key, id) = (project.to_string_lossy().into_owned(), manager.clone());
    crate::api::db(s.clone(), move |db| {
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES (?1,?1,?2,'claude','user',1)",
            rusqlite::params![key, id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    Rig { _tmp: tmp, s, project, manager }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_manager_opens_and_only_its_own_project_s_chats_and_files() {
    let r = rig().await;
    let worker = session(&r.s, "demo", "Worker", true).await;
    let foreign = session(&r.s, "other", "Elsewhere", false).await;
    let plain = session(&r.s, "demo", "Plain", false).await;
    let refused = call(&r.s, "demo", &plain, json!({"chat":worker})).await.unwrap();
    assert_eq!(refused["content"][0]["text"], NOT_A_MANAGER);
    let other = body(&call(&r.s, "demo", &r.manager, json!({"chat":foreign})).await.unwrap());
    assert_eq!(other["status"], "refused");
    assert!(other["message"].as_str().unwrap().contains("you can open only this project's chats"), "{other}");
    std::fs::write(r.project.parent().unwrap().join("secret.txt"), "x").unwrap();
    let escaped = body(&call(&r.s, "demo", &r.manager, json!({"file":"../secret.txt"})).await.unwrap());
    assert_eq!(escaped["status"], "refused", "{escaped}");
    let folder = body(&call(&r.s, "demo", &r.manager, json!({"file":"src"})).await.unwrap());
    assert_eq!(folder["status"], "refused", "{folder}");
    // The manager's own project's chat, with no device the user spoke from: nothing opens.
    let none = body(&call(&r.s, "demo", &r.manager, json!({"chat":worker})).await.unwrap());
    assert_eq!(none["status"], "no-device", "{none}");
    assert_eq!(none["title"], "Worker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_opens_on_the_tab_the_user_answered_from_and_waits_for_that_tab() {
    let r = rig().await;
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    r.s.open_for_user.globals.register("tab-aaaaaaaa".into(), Some(r.s.token.get()), tx);
    r.s.open_for_user.devices.answered_from_tab(&r.manager, Some("tab-aaaaaaaa"), chrono::Utc::now().timestamp_millis());
    let tab = {
        let s = r.s.clone();
        tokio::spawn(async move {
            let ask: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
            assert_eq!((ask["type"].as_str(), ask["kind"].as_str(), ask["filePath"].as_str()), (Some("user_open"), Some("file"), Some("src/a.rs")));
            assert!(s.open_for_user.broker.settle(Some("tab-aaaaaaaa"), &json!({"type":"user_open_result","requestId":ask["requestId"],"ok":true})));
        })
    };
    let opened = body(&call(&r.s, "demo", &r.manager, json!({"file":"src/a.rs"})).await.unwrap());
    tab.await.unwrap();
    assert_eq!(opened, json!({"kind":"file","file":"src/a.rs","status":"opened","message":"The src/a.rs is open on the user's screen."}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_tab_is_no_device_and_the_seventh_call_in_a_minute_is_refused() {
    let r = rig().await;
    r.s.open_for_user.devices.answered_from_tab(&r.manager, Some("tab-gone0000"), chrono::Utc::now().timestamp_millis());
    for _ in 0..PER_MINUTE {
        let gone = body(&call(&r.s, "demo", &r.manager, json!({"file":"src/a.rs"})).await.unwrap());
        assert_eq!(gone["status"], "no-device");
        assert!(gone["message"].as_str().unwrap().contains("closed or offline"));
    }
    let limited = body(&call(&r.s, "demo", &r.manager, json!({"file":"src/a.rs"})).await.unwrap());
    assert_eq!(limited["status"], "refused");
    assert!(limited["message"].as_str().unwrap().starts_with("At most 6 tabs a minute"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn answered_from_telegram_with_no_bot_running_sends_nothing() {
    let r = rig().await;
    r.s.open_for_user.devices.note(&r.manager, UserDevice::Telegram { chat_id: "42".into(), at: chrono::Utc::now().timestamp_millis() });
    let answer = body(&call(&r.s, "demo", &r.manager, json!({"file":"src/a.rs"})).await.unwrap());
    assert_eq!(answer["status"], "no-device");
    assert!(answer["message"].as_str().unwrap().contains("Telegram bot is not running"));
}
