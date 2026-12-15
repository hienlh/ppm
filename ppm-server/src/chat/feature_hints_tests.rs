use super::*;
use crate::chat::shared_context::{self, TurnInput};
use crate::tasks::child_alerts::target_tests::{rig, MANAGER};
use std::path::Path;

/// Every tool name any source defines.
fn every_tool() -> Vec<String> {
    SOURCES.iter().flat_map(|s| (s.tools)()).collect()
}

fn all_on(question: Option<&'static str>) -> Available {
    Available { tools: every_tool().into_iter().filter(|t| t != QUESTION).collect(), question }
}

/// `name` appears in `text` as a whole word.
fn names(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(i, _)| {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let before = text[..i].chars().next_back().is_none_or(|c| !word(c));
        let after = text[i + name.len()..].chars().next().is_none_or(|c| !word(c));
        before && after
    })
}

#[test]
fn every_tool_has_a_line_or_a_reason() {
    for (source, file) in SOURCES.iter().zip(files()) {
        let tools: HashSet<String> = (source.tools)().into_iter().collect();
        let named: HashSet<&str> = file.hints.iter().flat_map(|h| h.requires.iter().map(String::as_str)).collect();
        for tool in &tools {
            assert!(
                named.contains(tool.as_str()) || file.unhinted.contains_key(tool),
                "{}: `{tool}` has no line in its feature-hints.json and no reason in `unhinted`; add one beside its definition",
                source.server
            );
        }
        for name in named.iter().copied().chain(file.unhinted.keys().map(String::as_str)) {
            assert!(tools.contains(name), "{}: feature-hints.json names `{name}`, which the server does not define", source.server);
        }
        for reason in file.unhinted.values() {
            assert!(!reason.trim().is_empty(), "{}: an unhinted tool needs a reason", source.server);
        }
    }
}

#[test]
fn a_line_names_only_tools_the_chat_has() {
    let full = all_on(Some("AskUserQuestion"));
    // Take each tool away in turn: the entry must stop naming it.
    for tool in every_tool().into_iter().filter(|t| t != QUESTION) {
        let mut less = all_on(Some("AskUserQuestion"));
        less.tools.remove(&tool);
        let text = render(&less).unwrap_or_default();
        assert!(!names(&text, &tool), "`{tool}` was taken away but is still named:\n{text}");
    }
    // Every line it shows needs only what the chat has.
    let text = render(&full).expect("a chat with every tool gets the entry");
    assert!(text.starts_with(HEADING), "{text}");
}

#[test]
fn a_chat_with_no_ppm_tools_gets_no_entry() {
    assert_eq!(render(&Available::default()), None);
}

#[test]
fn a_tool_registered_later_shows_up_with_no_list_to_edit() {
    let files: Vec<HintFile> = vec![serde_json::from_str(
        r#"{"hints":[{"id":"new","requires":["brand_new_tool"],"text":"Something new → brand_new_tool."}],"unhinted":{}}"#,
    )
    .unwrap()];
    let mut available = Available::default();
    assert_eq!(render_from(&files, &available), None);
    available.tools.insert("brand_new_tool".into());
    let text = render_from(&files, &available).unwrap();
    assert!(text.contains("- Something new → brand_new_tool."), "{text}");
}

#[test]
fn the_question_line_follows_the_provider() {
    let mut codex = all_on(question_tool("codex"));
    codex.tools.remove("report_to_assistant");
    let codex = render(&codex).unwrap();
    assert!(names(&codex, "request_user_input") && !names(&codex, "AskUserQuestion"), "{codex}");
    // Antigravity has no question tool: no such line, and no `{question}` left behind.
    let mut agy = Available { question: question_tool("antigravity"), ..Default::default() };
    agy.tools.insert("ppm_task_create".into());
    let text = render(&agy).unwrap();
    assert!(!text.contains("{question}") && !text.contains("A question or choice"), "{text}");
    // A manager is pointed at its report card, once, before the provider's own question tool.
    let manager = render(&all_on(Some("AskUserQuestion"))).unwrap();
    assert!(names(&manager, "report_to_assistant") && !names(&manager, "AskUserQuestion"), "{manager}");
    let mut plain = all_on(Some("AskUserQuestion"));
    plain.tools.remove("report_to_assistant");
    let text = render(&plain).unwrap();
    assert!(names(&text, "AskUserQuestion") && !names(&text, "report_to_assistant"), "{text}");
}

#[test]
fn the_entry_stays_small_with_every_feature_on() {
    for question in [Some("AskUserQuestion"), Some("request_user_input"), None] {
        let mut on = all_on(question);
        for manager in [true, false] {
            if !manager {
                on.tools.remove("report_to_assistant");
            }
            let text = render(&on).unwrap();
            let chars = text.chars().count();
            // Logged so the report can quote the size; `--nocapture` shows it.
            eprintln!("feature hints, question={question:?} manager={manager}: {chars} chars, {} bytes, ~{} tokens\n{text}", text.len(), chars.div_ceil(4));
            assert!(chars <= MAX_CHARS, "{chars} chars is over the {MAX_CHARS} budget:\n{text}");
        }
    }
}

fn set_ai(r: &crate::tasks::child_alerts::target_tests::Rig, ai: Value) {
    let db = crate::tasks::store::open_db(&r.server).unwrap();
    db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
}

fn turn<'a>(path: &'a Path, provider: &'a str, session: &'a str, message: &'a str) -> TurnInput<'a> {
    TurnInput {
        provider_id: provider,
        session_id: session,
        project: "demo",
        project_path: path,
        message,
        message_id: None,
        origin: Some("ws"),
        is_design: false,
        is_extension_bound: false,
        from_telegram: false,
        telegram_recent: None,
        wake_context: None,
        ui_summary: None,
        attached: None,
    }
}

/// The entry an ordinary chat gets is built from what its servers really list: a Design request reaches a chat
/// with the Design line, a tool switched off leaves it, and the entry is sent again only when it changes.
#[tokio::test]
async fn an_ordinary_chat_is_told_its_features_and_told_again_only_when_they_change() {
    let r = rig();
    let path = Path::new(&r.path);
    set_ai(&r, serde_json::json!({"share_provider_context": false, "ppm_tools": {"create_session": true, "design_screenshot": true}}));
    let prepared = shared_context::prepare_for_turn(&r.server, turn(path, "claude", "user-chat-1", "làm vài mẫu giao diện cho trang X")).await;
    let ctx = prepared.shared_context.clone().unwrap_or_default();
    assert!(ctx.contains(HEADING), "{ctx}");
    assert!(ctx.contains("ppm design create") && names(&ctx, "create_session") && names(&ctx, "design_screenshot"), "{ctx}");
    assert!(names(&ctx, "AskUserQuestion") && !names(&ctx, "report_to_assistant"), "an ordinary chat is no manager: {ctx}");
    shared_context::commit_turn(&r.server, &prepared).await;

    // Nothing changed: not sent again.
    let again = shared_context::prepare_for_turn(&r.server, turn(path, "claude", "user-chat-1", "and the next page")).await;
    assert!(!again.shared_context.unwrap_or_default().contains(HEADING));

    // The user turns Design's tool off: the entry changes, so it is sent again, without the Design line.
    set_ai(&r, serde_json::json!({"share_provider_context": false, "ppm_tools": {"create_session": false, "design_screenshot": false, "send_to_session": true}}));
    let changed = shared_context::prepare_for_turn(&r.server, turn(path, "claude", "user-chat-1", "one more")).await;
    let ctx = changed.shared_context.unwrap_or_default();
    assert!(ctx.contains(HEADING) && !names(&ctx, "create_session") && !ctx.contains("ppm design create"), "{ctx}");
}

#[tokio::test]
async fn a_manager_is_pointed_at_its_report_card_and_the_switch_turns_the_entry_off() {
    let r = rig();
    let path = Path::new(&r.path);
    set_ai(&r, serde_json::json!({"share_provider_context": false}));
    let ctx = shared_context::prepare_for_turn(&r.server, turn(path, "claude", MANAGER, "hỏi anh xem chọn cái nào"))
        .await
        .shared_context
        .unwrap_or_default();
    assert!(names(&ctx, "report_to_assistant") && !names(&ctx, "AskUserQuestion"), "{ctx}");

    set_ai(&r, serde_json::json!({"share_provider_context": false, "feature_hints": false}));
    let off = shared_context::prepare_for_turn(&r.server, turn(path, "claude", "user-chat-1", "hello")).await;
    assert!(!off.shared_context.unwrap_or_default().contains(HEADING));
}

#[tokio::test]
async fn codex_and_antigravity_chats_get_the_entry_with_their_own_question_tool() {
    let r = rig();
    let path = Path::new(&r.path);
    set_ai(&r, serde_json::json!({"share_provider_context": false}));
    let codex = shared_context::prepare_for_turn(&r.server, turn(path, "codex", "user-chat-1", "hello")).await.shared_context.unwrap_or_default();
    assert!(codex.contains(HEADING) && names(&codex, "request_user_input"), "{codex}");
    let agy = shared_context::prepare_for_turn(&r.server, turn(path, "antigravity", "user-chat-1", "hello")).await.shared_context.unwrap_or_default();
    assert!(agy.contains(HEADING) && !agy.contains("A question or choice"), "{agy}");
    // Antigravity is never given the vault.
    assert!(!names(&agy, "vault_read"), "{agy}");
}

/// A message into a running process names only the servers that process was started with, on every provider, and of
/// those only the tools the settings still list.
#[tokio::test]
async fn a_message_into_a_running_process_names_only_the_servers_it_has() {
    let r = rig();
    let path = Path::new(&r.path);
    set_ai(&r, serde_json::json!({"share_provider_context": false, "ppm_tools": {"create_session": true}}));
    for provider in ["claude", "codex", "antigravity"] {
        // Started with no tab server: the tab tools, on in the settings now, are not named.
        let mut input = turn(path, provider, "user-chat-1", "hello");
        input.attached = Some(Attached { tabs: false, sessions: true, db: false });
        let ctx = shared_context::prepare_for_turn(&r.server, input).await.shared_context.unwrap_or_default();
        assert!(names(&ctx, "create_session") && !names(&ctx, "open_url") && !names(&ctx, "run_in_terminal"), "{provider}: {ctx}");
        // Started with every server, but a tool switched off since is not named either.
        let mut input = turn(path, provider, "user-chat-1", "hello");
        input.attached = Some(Attached { tabs: true, sessions: false, db: false });
        let ctx = shared_context::prepare_for_turn(&r.server, input).await.shared_context.unwrap_or_default();
        assert!(names(&ctx, "open_url") && !names(&ctx, "create_session"), "{provider}: {ctx}");
    }
    set_ai(&r, serde_json::json!({"share_provider_context": false, "ppm_tools": {"open_url": false}}));
    let mut input = turn(path, "claude", "user-chat-1", "hello");
    input.attached = Some(Attached { tabs: true, sessions: true, db: true });
    let ctx = shared_context::prepare_for_turn(&r.server, input).await.shared_context.unwrap_or_default();
    assert!(!names(&ctx, "open_url") && names(&ctx, "run_in_terminal"), "{ctx}");
}

#[tokio::test]
async fn the_assistant_design_and_extension_chats_get_no_entry() {
    let r = rig();
    let path = Path::new(&r.path);
    set_ai(&r, serde_json::json!({"share_provider_context": false}));
    let mut design = turn(path, "claude", "user-chat-1", "hello");
    design.is_design = true;
    assert!(!shared_context::prepare_for_turn(&r.server, design).await.shared_context.unwrap_or_default().contains(HEADING));
    let mut bound = turn(path, "claude", "user-chat-1", "hello");
    bound.is_extension_bound = true;
    assert!(!shared_context::prepare_for_turn(&r.server, bound).await.shared_context.unwrap_or_default().contains(HEADING));
    let mut assistant = turn(path, "claude", "assistant-feature-hints-1", "hello");
    assistant.project = crate::assistant::sessions::PROJECT;
    assert!(!shared_context::prepare_for_turn(&r.server, assistant).await.shared_context.unwrap_or_default().contains(HEADING));
}
