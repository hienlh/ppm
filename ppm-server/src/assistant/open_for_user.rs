//! `open_for_user` (ppm-sessions, `open-for-user-tool.ts`): a project's manager chat opens a chat of its own project, or a
//! file inside its own project, for the user — on the device the user last answered or wrote to it from
//! (`user_devices.rs`), never on every device. Answered from Telegram, the user gets a link in that Telegram chat instead;
//! with no recent device the call answers `no-device` and nothing opens.
//!
//! Deliberately narrow: no URL, no terminal, no folder, nothing of another project, and nothing is read back from the
//! screen. A file goes through the editor's own read rules (`tab_target.rs`: the PPM folder and `~/.cloudflared` refused)
//! and must resolve, links followed, inside the project. Only a project's manager chat has the tool (`specs/mcp.rs`).
use super::{
    card_open_chat::ChatInfo,
    project_scope::Listed,
    tab_target::{resolve_target, Rules},
    user_devices::{OpenOutcome, UserDevice, USER_OPEN_EVENT},
};
use crate::{mcp_http::text_result, Server};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, future::Future, path::Path, sync::Mutex};

pub(crate) const OPEN_FOR_USER_TOOL: &str = "open_for_user";
pub(crate) const NOT_A_MANAGER: &str = "Only a project's manager chat can open a tab for the user.";
/// Calls a manager chat may make in a minute.
pub(crate) const PER_MINUTE: usize = 6;

/// A per-chat limit on calls, over the last minute.
#[derive(Default)]
pub(crate) struct Limiter(Mutex<HashMap<String, Vec<i64>>>);

impl Limiter {
    pub(crate) fn take(&self, session: &str, now: i64) -> bool {
        let mut calls = self.0.lock().unwrap();
        // A chat with no call in the last minute holds nothing: the map does not grow with every manager ever seen.
        calls.retain(|_, at| at.iter().any(|t| now - t < 60_000));
        let recent = calls.entry(session.to_owned()).or_default();
        recent.retain(|at| now - at < 60_000);
        if recent.len() >= PER_MINUTE {
            return false;
        }
        recent.push(now);
        true
    }
}

static LIMITER: std::sync::LazyLock<Limiter> = std::sync::LazyLock::new(Limiter::default);

/// What the call opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Chat { project: String, session_id: String, provider_id: String, title: String },
    File { project: String, file_path: String },
}

impl Target {
    fn describe(&self) -> String {
        match self {
            Self::Chat { title, .. } => format!("chat \"{title}\""),
            Self::File { file_path, .. } => file_path.clone(),
        }
    }
    fn base(&self) -> Map<String, Value> {
        let v = match self {
            Self::Chat { session_id, title, .. } => json!({"kind":"chat","chat":session_id,"title":title}),
            Self::File { file_path, .. } => json!({"kind":"file","file":file_path}),
        };
        v.as_object().unwrap().clone()
    }
    /// The `user_open` a tab is asked to open, before the broker names it.
    pub(crate) fn request(&self) -> Value {
        match self {
            Self::Chat { project, session_id, provider_id, title } => json!({
                "type":USER_OPEN_EVENT,"kind":"chat","projectName":project,"sessionId":session_id,"providerId":provider_id,"title":title}),
            Self::File { project, file_path } => json!({"type":USER_OPEN_EVENT,"kind":"file","projectName":project,"filePath":file_path}),
        }
    }
}

/// Which chat or file the arguments name, or why the call is refused (worded for the agent).
pub(crate) fn plan(
    sessions: &dyn Fn(&str) -> Option<ChatInfo>,
    rules: &Rules,
    user_home: &Path,
    project: &Listed,
    args: &Value,
) -> Result<Target, String> {
    let empty = Map::new();
    let fields = args.as_object().unwrap_or(&empty);
    if let Some(key) = fields.keys().find(|k| *k != "chat" && *k != "file") {
        return Err(format!("Unknown field `{}`: give `chat` or `file`.", key.chars().take(40).collect::<String>()));
    }
    let text = |k: &str| fields.get(k).and_then(Value::as_str).map(|s| crate::database::js_trim(s).to_owned()).unwrap_or_default();
    let (chat, file) = (text("chat"), text("file"));
    if chat.is_empty() == file.is_empty() {
        return Err("Give exactly one of `chat` (a session id of this project) or `file` (a file inside this project).".into());
    }
    let key = crate::chat::remembered_approvals::project_key;
    if !chat.is_empty() {
        if chat.chars().count() > 256 {
            return Err("`chat` is a chat's session id.".into());
        }
        let found = sessions(&chat).filter(|f| key(&f.project_key) == key(&project.path));
        let Some(found) = found else {
            return Err(format!("{} is not a chat of {}: you can open only this project's chats.", chat.chars().take(60).collect::<String>(), project.name));
        };
        return Ok(Target::Chat { project: project.name.clone(), session_id: found.session_id, provider_id: found.provider_id, title: found.title });
    }
    let target = resolve_target(rules, user_home, Some(project), &Value::String(file), None)?;
    // Inside the project, the link followed too: `tab_target` names any other file absolutely.
    if target.folder || target.project_name.as_deref() != Some(project.name.as_str()) {
        return Err(format!("{} is not a file inside {}: you can open only this project's files.", target.display, project.name));
    }
    Ok(Target::File { project: project.name.clone(), file_path: target.file_path })
}

fn answer(base: Map<String, Value>, status: &str, message: &str, failed: bool) -> Value {
    let mut body = base;
    body.insert("status".into(), json!(status));
    body.insert("message".into(), json!(message));
    text_result(&Value::Object(body).to_string(), failed)
}

pub(crate) fn refuse(message: &str) -> Value {
    answer(Map::new(), "refused", message, true)
}

/// `encodeURIComponent`.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// PPM's path for a chat or a file: `/project/<name>/editor/<path>` opens a project's file.
pub(crate) fn open_path(target: &Target) -> String {
    match target {
        Target::Chat { project, session_id, provider_id, .. } => {
            crate::notifications::format::notification_path(project, session_id, Some(provider_id), None)
        }
        Target::File { project, file_path } => {
            format!("/project/{}/editor/{}", encode(project), file_path.split('/').map(encode).collect::<Vec<_>>().join("/"))
        }
    }
}

/// Opens `target` on `device`: a link to a Telegram chat (`telegram` false when the bot is not running there), else the
/// tab through `open`.
pub(crate) async fn deliver<F, Fut>(
    target: &Target,
    device: Option<UserDevice>,
    link_base: &str,
    telegram: impl FnOnce(&str, &str, &str) -> bool,
    open: F,
) -> Value
where
    F: FnOnce(String, Value) -> Fut,
    Fut: Future<Output = OpenOutcome>,
{
    let base = target.base();
    let Some(device) = device else {
        return answer(base, "no-device", "The user has not answered or written to you from any device in the last 15 minutes, so nothing was opened. Tell them where it is instead.", false);
    };
    match device {
        UserDevice::Telegram { chat_id, .. } => {
            let url = format!("{}{}", link_base.trim_end_matches('/'), open_path(target));
            let label = match target {
                Target::Chat { title, .. } => format!("Open chat · {title}"),
                Target::File { file_path, .. } => format!("Open {}", file_path.rsplit('/').next().unwrap_or(file_path)),
            };
            if !telegram(&chat_id, &label, &url) {
                return answer(base, "no-device", "The user answered from Telegram, and PPM's Telegram bot is not running now, so nothing was sent.", false);
            }
            answer(base, "link_sent", &format!("The user answered from Telegram: a link to the {} was sent there.", target.describe()), false)
        }
        UserDevice::Browser { client_id, .. } => match open(client_id, target.request()).await {
            OpenOutcome::Opened => answer(base, "opened", &format!("The {} is open on the user's screen.", target.describe()), false),
            OpenOutcome::Failed(error) => answer(base, "failed", &error, true),
            OpenOutcome::Timeout => answer(base, "timeout", "The user's screen did not answer in time; it may or may not have opened.", true),
            OpenOutcome::NoDevice => answer(
                base,
                "no-device",
                "The PPM tab the user answered from is closed or offline, so nothing was opened. Tell them where it is instead.",
                false,
            ),
        },
    }
}

/// The tool against the live server. The caller is a project's manager chat (`specs/mcp.rs` lists the tool for no one
/// else).
pub(crate) async fn call(s: Server, project: String, session: String, args: Value) -> Result<Value, crate::api::Failure> {
    let now = jiff::Timestamp::now().as_millisecond();
    if !LIMITER.take(&session, now) {
        return Ok(refuse(&format!("At most {PER_MINUTE} tabs a minute are opened for the user. Wait, or tell them where it is.")));
    }
    let planned = crate::api::db(s.clone(), {
        let (home, guard, session) = (s.home.clone(), s.protected.clone(), session.clone());
        move |db| {
            let path = crate::api::project_path(db, &project)?;
            let listed = Listed { name: project, path };
            let user_home = crate::platform::user_home_dir().unwrap_or_default();
            let rules = Rules::new(&home, &user_home, Some(guard));
            let sessions = |id: &str| super::card_open_chat::session_info(db, id);
            // The device is keyed by the chat's id now: a renamed Codex manager is still itself.
            let caller = super::hub_tools::resolve_migrated_in_db(db, &session);
            Ok((plan(&sessions, &rules, &user_home, &listed, &args), caller))
        }
    })
    .await?;
    let (target, caller) = match planned {
        (Ok(t), caller) => (t, caller),
        (Err(message), _) => return Ok(refuse(&message)),
    };
    let devices = &super::user_devices::DEVICES;
    // A renamed Codex manager may have been answered under either id: the latest answer is the device.
    let device = [devices.current(&caller, now), devices.current(&session, now)].into_iter().flatten().max_by_key(UserDevice::at);
    let link_base = match device {
        Some(UserDevice::Telegram { .. }) => crate::notifications::public_base_url(&s)
            .await
            .unwrap_or_else(|| format!("http://localhost:{}", crate::notifications::port())),
        _ => String::new(),
    };
    let auth_on = crate::api::auth_enabled(&s).await;
    let token = s.token.clone();
    Ok(deliver(&target, device, &link_base, super::telegram::bridge::send_link, |client, request| async move {
        super::user_devices::BROKER
            .open(&client, request, |payload| {
                super::user_devices::TABS.send(&client, payload, |t| !auth_on || token.is(t))
            })
            .await
    })
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture {
        _tmp: tempfile::TempDir,
        project: Listed,
        other: std::path::PathBuf,
        home: std::path::PathBuf,
        user_home: std::path::PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::platform::strip_windows_verbatim_path(&tmp.path().canonicalize().unwrap());
        let (demo, other, home, user_home) = (root.join("demo"), root.join("other"), root.join("ppm-home"), root.join("user"));
        for d in [demo.join("src"), other.clone(), home.clone(), user_home.clone()] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(demo.join("src/app.ts"), "export {}\n").unwrap();
        fs::write(other.join("secret.ts"), "export {}\n").unwrap();
        let project = Listed { name: "demo".into(), path: demo.to_string_lossy().into_owned() };
        Fixture { _tmp: tmp, project, other, home, user_home }
    }

    impl Fixture {
        fn plan(&self, args: Value) -> Result<Target, String> {
            let demo = self.project.path.clone();
            let other = self.other.to_string_lossy().into_owned();
            let sessions = move |id: &str| -> Option<ChatInfo> {
                let info = |sid: &str, path: &str, provider: &str, title: &str| ChatInfo {
                    session_id: sid.into(), project_key: path.into(), provider_id: provider.into(), title: title.into(),
                };
                match id {
                    "mgr" => Some(info("mgr", &demo, "claude", "demo · manager")),
                    "worker" => Some(info("worker", &demo, "codex", "Fix the login")),
                    "foreign" => Some(info("foreign", &other, "claude", "Other project's chat")),
                    _ => None,
                }
            };
            let rules = Rules::new(&self.home, &self.user_home, None);
            plan(&sessions, &rules, &self.user_home, &self.project, &args)
        }
    }

    fn body(result: &Value) -> (Value, bool) {
        let text = result["content"][0]["text"].as_str().unwrap();
        (serde_json::from_str(text).unwrap_or(json!(text)), result["isError"] == true)
    }

    fn browser() -> Option<UserDevice> {
        Some(UserDevice::Browser { client_id: "tab-abcdef12".into(), at: 0 })
    }

    async fn run(target: &Target, device: Option<UserDevice>, outcome: OpenOutcome, telegram_ok: bool) -> (Value, bool, Vec<(String, Value)>, Vec<(String, String, String)>) {
        let opened = std::sync::Mutex::new(Vec::new());
        let sent = std::sync::Mutex::new(Vec::new());
        let result = deliver(
            target,
            device,
            "https://ppm.example.com",
            |chat, label, url| {
                sent.lock().unwrap().push((chat.to_owned(), label.to_owned(), url.to_owned()));
                telegram_ok
            },
            |client, request| {
                opened.lock().unwrap().push((client, request));
                async move { outcome }
            },
        )
        .await;
        let (b, failed) = body(&result);
        (b, failed, opened.into_inner().unwrap(), sent.into_inner().unwrap())
    }

    #[tokio::test]
    async fn opens_a_chat_of_its_own_project_on_the_tab_the_user_answered_from() {
        let f = fixture();
        let target = f.plan(json!({"chat":"worker"})).unwrap();
        let (b, failed, opened, _) = run(&target, browser(), OpenOutcome::Opened, true).await;
        assert!(!failed);
        assert_eq!(b["status"], "opened");
        assert_eq!((b["kind"].as_str(), b["chat"].as_str(), b["title"].as_str()), (Some("chat"), Some("worker"), Some("Fix the login")));
        assert_eq!(opened, vec![("tab-abcdef12".to_owned(), json!({
            "type":"user_open","kind":"chat","projectName":"demo","sessionId":"worker","providerId":"codex","title":"Fix the login"}))]);
    }

    #[test]
    fn refuses_a_chat_of_another_project_and_an_unknown_one() {
        let f = fixture();
        for chat in ["foreign", "nope"] {
            let err = f.plan(json!({ "chat": chat })).unwrap_err();
            assert!(err.contains("not a chat of demo"), "{err}");
        }
    }

    #[tokio::test]
    async fn opens_a_file_inside_the_project_named_relative_to_it() {
        let f = fixture();
        let target = f.plan(json!({"file":"src/app.ts"})).unwrap();
        let (b, _, opened, _) = run(&target, browser(), OpenOutcome::Opened, true).await;
        assert_eq!((b["status"].as_str(), b["kind"].as_str(), b["file"].as_str()), (Some("opened"), Some("file"), Some("src/app.ts")));
        assert_eq!(opened[0].1, json!({"type":"user_open","kind":"file","projectName":"demo","filePath":"src/app.ts"}));
    }

    #[test]
    fn refuses_a_file_outside_the_project_and_one_reached_through_a_link_out_of_it() {
        let f = fixture();
        let outside = f.plan(json!({"file": f.other.join("secret.ts").to_string_lossy()})).unwrap_err();
        assert!(outside.contains("not a file inside demo"), "{outside}");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&f.other, Path::new(&f.project.path).join("linked")).unwrap();
            let linked = f.plan(json!({"file":"linked/secret.ts"})).unwrap_err();
            assert!(linked.contains("not a file inside demo"), "{linked}");
        }
    }

    #[test]
    fn refuses_ppms_own_files() {
        let f = fixture();
        fs::write(f.home.join("probe.db"), "x").unwrap();
        assert!(f.plan(json!({"file": f.home.join("probe.db").to_string_lossy()})).unwrap_err().contains("keeps private"));
    }

    #[test]
    fn refuses_a_folder_both_targets_none_and_unknown_fields() {
        let f = fixture();
        for args in [json!({"file":"src"}), json!({"chat":"worker","file":"src/app.ts"}), json!({}), json!({"url":"https://example.com"})] {
            assert!(f.plan(args.clone()).is_err(), "{args}");
        }
    }

    #[tokio::test]
    async fn answers_no_device_with_no_recent_device_or_a_closed_tab() {
        let f = fixture();
        let target = f.plan(json!({"chat":"worker"})).unwrap();
        let (b, _, opened, _) = run(&target, None, OpenOutcome::Opened, true).await;
        assert_eq!(b["status"], "no-device");
        assert!(opened.is_empty());
        let (b, _, _, _) = run(&target, browser(), OpenOutcome::NoDevice, true).await;
        assert_eq!(b["status"], "no-device");
    }

    #[tokio::test]
    async fn sends_a_link_to_the_telegram_chat_the_user_answered_from() {
        let f = fixture();
        let tg = || Some(UserDevice::Telegram { chat_id: "42".into(), at: 0 });
        let chat = f.plan(json!({"chat":"worker"})).unwrap();
        let (b, _, opened, sent) = run(&chat, tg(), OpenOutcome::Opened, true).await;
        assert_eq!((b["status"].as_str(), b["kind"].as_str()), (Some("link_sent"), Some("chat")));
        assert!(opened.is_empty());
        assert_eq!(sent, vec![("42".into(), "Open chat · Fix the login".into(), "https://ppm.example.com/project/demo?openChat=codex%2Fworker".into())]);
        let file = f.plan(json!({"file":"src/app.ts"})).unwrap();
        let (b, _, _, sent) = run(&file, tg(), OpenOutcome::Opened, true).await;
        assert_eq!(b["status"], "link_sent");
        assert_eq!(sent[0], ("42".into(), "Open app.ts".into(), "https://ppm.example.com/project/demo/editor/src/app.ts".into()));
        let (b, _, _, _) = run(&chat, tg(), OpenOutcome::Opened, false).await;
        assert_eq!(b["status"], "no-device");
    }

    #[test]
    fn opens_at_most_six_a_minute() {
        let limiter = Limiter::default();
        for _ in 0..PER_MINUTE {
            assert!(limiter.take("mgr", 1_000_000));
        }
        assert!(!limiter.take("mgr", 1_000_000));
        assert!(limiter.take("other", 1_000_000));
        assert!(limiter.take("mgr", 1_060_000));
    }
}
