//! ppm/142 (c): a vault value an Antigravity chat reads through `vault_read` leaves nothing in agy's store once the
//! turn is over. The CLI is a fake ACP agent (`tests/e2e/fixtures/vault-fake-agy.py`) that is handed the chat's
//! `ppm-sessions` MCP server, writes what it was told into a store under a temporary PPM home (transcripts,
//! `conversations/<id>.db`, `conversation_summaries.db` with its FTS5 index, both `*_summaries_proto.pb`), and holds the
//! turn open until released. A real agy is not run: it needs a signed-in account and the network, and nothing here may
//! touch `~/.gemini`.

use super::*;
use axum::{
    body::{to_bytes, Body},
    routing::post,
    Router,
};
use std::time::Duration;
use tower::ServiceExt;

const FAKE_AGY: &str = include_str!("../../../tests/e2e/fixtures/vault-fake-agy.py");
const CANARY: &str = "AGY-E2E-CANARY-5b8d2f17";

fn all_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            all_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// Every file under `root` (databases, their WAL and SHM included) holding the canary, any case.
fn files_holding_canary(root: &std::path::Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    all_files(root, &mut files);
    let needle = CANARY.to_ascii_lowercase().into_bytes();
    files
        .into_iter()
        .filter(|f| std::fs::read(f).is_ok_and(|b| b.to_ascii_lowercase().windows(needle.len()).any(|w| w == needle.as_slice())))
        .collect()
}

async fn until_file(path: &std::path::Path) -> String {
    for _ in 0..600 {
        if let Ok(s) = std::fs::read_to_string(path) {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{} never appeared", path.display());
}

#[tokio::test]
async fn a_vault_value_read_in_an_antigravity_turn_is_gone_from_the_whole_agy_store_afterwards() {
    use crate::vault::{
        crypto::{KdfParams, LockedTier},
        service::{add_item, enable_tier_sync, unlock_sync, UnlockResult},
    };
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    let home = tmp.path().join("ppm-home");
    let server = crate::test_server(&home);

    // The agy store: an account home the server already searches (`<ppm home>/antigravity-accounts/*/.gemini/antigravity`).
    let root = home.join("antigravity-accounts").join("acct1").join(".gemini").join("antigravity");
    std::fs::create_dir_all(root.join("brain")).unwrap();

    let (sid, item_id, dek) = {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
        let sid = crate::chat::sessions::insert_session(&db, "demo", "t", false).unwrap().0;
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,'antigravity')", [&sid]).unwrap();
        db.execute(
            "INSERT INTO settings(key,value) VALUES('ai',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [r#"{"ppm_tools":{"vault_list":true,"vault_read":true,"vault_propose":true}}"#],
        )
        .unwrap();
        let pw = "synthetic-e2e-secure-pw-01";
        enable_tier_sync(&db, LockedTier::Secure, Some(&json!(pw)), "test-token", KdfParams { n: 1024, r: 8, p: 1 }).unwrap();
        let dek = match unlock_sync(&db, LockedTier::Secure, Some(&json!(pw))).unwrap() {
            UnlockResult::Ok(d) => d,
            _ => panic!("unlock secure failed"),
        };
        let item = add_item(&db, "secure", Some(&json!("E2E Key")), Some(&json!("other")), Some(&json!(CANARY)), None, Some(&dek)).unwrap();
        (sid, item["id"].as_str().unwrap().to_owned(), dek)
    };

    let cli_dir = tmp.path().join("cli");
    std::fs::create_dir_all(&cli_dir).unwrap();
    let cli = cli_dir.join("fake-cli.py");
    crate::test_fake_script::write_fake_script(&cli, FAKE_AGY);
    std::fs::write(cli_dir.join("root.txt"), root.to_string_lossy().as_bytes()).unwrap();
    set_test_cli(&proj, cli.as_os_str());

    let chat = open_for_delivery_provider(server.clone(), "demo".into(), sid, "antigravity").await.unwrap();
    chat.submit(json!({"type":"message","content":"READ","permissionMode":"bypassPermissions","clientMessageId":"c-1","_fromUserSocket":true})).unwrap();

    // agy is handed the chat's `ppm-sessions` server, vault tools included, and its token.
    let new: Value = serde_json::from_str(&until_file(&cli_dir.join("new.json")).await).unwrap();
    let acp_sid = until_file(&cli_dir.join("sid.txt")).await;
    let sessions = new["mcpServers"].as_array().unwrap().iter().find(|m| m["name"] == "ppm-sessions").expect("ppm-sessions handed to agy");
    let token = sessions["headers"][0]["value"].as_str().unwrap().trim_start_matches("Bearer ").to_owned();

    let app = Router::new().route("/api/sessions-mcp", post(crate::specs::mcp::sessions)).with_state(server.clone());
    let post_mcp = |body: Value| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let req = axum::http::Request::builder()
                .method("POST")
                .uri("/api/sessions-mcp")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            serde_json::from_slice::<Value>(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap()
        }
    };
    let listed = post_mcp(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})).await;
    let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"vault_read"), "agy was not offered vault_read: {names:?}");

    // The user has opened the secure tier for this chat (the card is covered elsewhere); agy reads the value.
    server.vault.grants.open_window(LockedTier::Secure, &acp_sid, &[item_id.clone()], 5, dek).unwrap();
    let read = post_mcp(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"vault_read","arguments":{"items":[item_id],"purpose":"e2e canary"}}})).await;
    assert_ne!(read["result"]["isError"], json!(true), "{read}");
    let text = read["result"]["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(text.contains(CANARY), "the read did not return the value: {read}");

    // agy writes what it saw into its store, and the turn is still open: the value is there to be found.
    std::fs::write(cli_dir.join("persist.txt"), &text).unwrap();
    until_file(&cli_dir.join("persisted")).await;
    let before = files_holding_canary(&root);
    assert!(before.len() >= 5, "the fake store should hold the canary in several files first: {before:?}");
    let proto_len = |n: &str| std::fs::metadata(root.join(n)).unwrap().len();
    let (jetbox, agyhub) = (proto_len("jetbox_summaries_proto.pb"), proto_len("agyhub_summaries_proto.pb"));

    // The turn ends; the scrub runs after the settle delay and the stability check.
    std::fs::write(cli_dir.join("release"), "1").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let left = files_holding_canary(&root);
        if left.is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "still holding the canary a minute after the turn: {left:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    let brain = root.join("brain").join(&acp_sid).join(".system_generated").join("logs");
    assert!(std::fs::read_to_string(brain.join("transcript.jsonl")).unwrap().contains("[vault:E2E Key]"));
    assert_eq!((proto_len("jetbox_summaries_proto.pb"), proto_len("agyhub_summaries_proto.pb")), (jetbox, agyhub), "a masked protobuf keeps its length");
    assert!(root.join("implicit").join(format!("{acp_sid}.pb")).exists(), "files the scrub has no business with are left alone");
}
