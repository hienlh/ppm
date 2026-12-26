//! Papers for what the user signs in advance beyond a limit reset, end to end through the one check every place that
//! asks runs (`gate::spend_for_call`): a merge once CI is green (pinned to the checked commit where PPM can change the
//! command), a message sent out with its exact draft, a message to a chat, and a blind check for money or rules PRs.
use super::conditions::{fake_pr, Pin};
use super::{gate, store, target, tools};
use crate::Server;
use serde_json::{json, Value};

const HOUR: i64 = 3_600_000;
const DEV: &str = "dev-chat";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn now() -> i64 {
    crate::notifications::now_ms()
}

fn server() -> (tempfile::TempDir, Server) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    (dir, s)
}

/// A paper the user signed on Telegram for `chat`, proposed by Miu's chat.
fn sign(s: &Server, tool: &str, call: Value, chat: &str, uses: i64) -> String {
    let t = target::for_paper(tool, &call).unwrap();
    let db = s._db_anchor.lock().unwrap();
    let p = store::NewPaper {
        target: &t, chat_id: chat, valid_from: now(), valid_until: now() + HOUR, uses, reason: Some("signed in advance"), proposed_by: "miu-main",
        signed_via: "telegram", request_id: None,
    };
    store::sign(&db, &p, now()).unwrap().unwrap().id
}

fn uses_left(s: &Server, id: &str) -> i64 {
    store::get(&s._db_anchor.lock().unwrap(), id).unwrap().unwrap().uses_left
}

fn last_note(s: &Server, id: &str) -> String {
    store::uses(&s._db_anchor.lock().unwrap(), id, 1).unwrap()[0]["note"].as_str().unwrap_or("").to_owned()
}

async fn present(s: &Server, chat: &str, paper: &str) {
    tools::call_session(s, chat, tools::USE, &json!({"paper": paper})).await.unwrap();
}

fn green_pr(head: &str) -> Value {
    json!({"title": "Fix tax bands", "state": "OPEN", "baseRefName": "develop", "headRefName": "fix/tax", "headRefOid": head,
        "statusCheckRollup": [{"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"}],
        "mergeStateStatus": "CLEAN", "files": [{"path": "src/payroll/tax.ts"}]})
}

fn merge_call(repo: &str, extra: &str) -> (String, Value) {
    let command = format!("gh pr merge 412 --repo {repo} --squash{extra}");
    let call = json!({"command": command, "base": "develop", "head": "fix/tax"});
    (command, call)
}

async fn spend(s: &Server, chat: &str, tool: &str, command: &str, pin: Pin) -> Option<gate::Spent> {
    gate::spend_for_call(s, chat, tool, &json!({"command": command}), pin).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_runs_once_ci_is_green_and_pinned_to_the_checked_commit() {
    let (_dir, s) = server();
    let repo = "acme/merge-green";
    let (command, call) = merge_call(repo, "");
    let id = sign(&s, "shell", call, DEV, 1);
    fake_pr(repo, 412, json!({"state": "OPEN", "baseRefName": "develop", "headRefName": "fix/tax", "headRefOid": SHA,
        "statusCheckRollup": [{"__typename": "CheckRun", "name": "test", "status": "IN_PROGRESS", "conclusion": null}], "files": []}));
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "nothing held yet");
    present(&s, DEV, &id).await;
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "CI still running");
    assert!(last_note(&s, &id).contains("has not passed"), "{}", last_note(&s, &id));
    assert_eq!(uses_left(&s, &id), 1);

    fake_pr(repo, 412, green_pr(SHA));
    let spent = spend(&s, DEV, "Bash", &command, Pin::Command).await.expect("the held paper stayed held, and CI is green now");
    assert_eq!(spent.updated_command.as_deref(), Some(format!("{command} --match-head-commit {SHA}").as_str()), "pinned to the commit PPM checked");
    assert_eq!(gate::updated_input(&json!({"command": command, "description": "merge"}), &spent), json!({"command": format!("{command} --match-head-commit {SHA}"), "description": "merge"}));
    assert_eq!(uses_left(&s, &id), 0);
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "one use, one merge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_uses_a_merge_paper_only_when_the_signed_command_pins_the_commit() {
    let (_dir, s) = server();
    let repo = "acme/merge-codex";
    fake_pr(repo, 412, green_pr(SHA));
    let (command, call) = merge_call(repo, "");
    let id = sign(&s, "shell", call, DEV, 1);
    present(&s, DEV, &id).await;
    assert!(spend(&s, DEV, "Bash", &command, Pin::None).await.is_none());
    assert!(last_note(&s, &id).contains("--match-head-commit"));

    let (pinned, call) = merge_call(repo, &format!(" --match-head-commit {SHA}"));
    let id = sign(&s, "shell", call, DEV, 1);
    present(&s, DEV, &id).await;
    let spent = spend(&s, DEV, "Bash", &pinned, Pin::None).await.expect("the signed command pins the commit");
    assert_eq!(spent.updated_command, None, "nothing to change");

    let (pinned_old, call) = merge_call(repo, " --match-head-commit fedcba9876543210fedcba9876543210fedcba98");
    let id = sign(&s, "shell", call, DEV, 1);
    present(&s, DEV, &id).await;
    assert!(spend(&s, DEV, "Bash", &pinned_old, Pin::Command).await.is_none(), "a newer commit than the one signed");
    assert!(last_note(&s, &id).contains("not the commit the user signed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merge_marked_for_money_or_rules_waits_for_another_chats_blind_check() {
    let (_dir, s) = server();
    let repo = "acme/merge-blind";
    fake_pr(repo, 412, green_pr(SHA));
    let (command, mut call) = merge_call(repo, "");
    call["blindCheck"] = json!(true);
    let id = sign(&s, "shell", call, DEV, 1);
    present(&s, DEV, &id).await;
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none());
    assert!(last_note(&s, &id).contains("no blind check"));

    let check = |verdict: &str| json!({"repo": repo, "pr": 412, "commit": SHA, "verdict": verdict, "cases": [{"in": "gross 1000"}], "sources": ["HMRC"]});
    tools::call_session(&s, DEV, super::blind::SUBMIT_TOOL, &check("match")).await.unwrap();
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "the chat holding the paper does not check itself");
    tools::call_session(&s, "miu-main", super::blind::SUBMIT_TOOL, &check("match")).await.unwrap();
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "nor does the chat that proposed it");
    assert!(tools::call_session(&s, "checker", super::blind::SUBMIT_TOOL, &json!({"repo": repo})).await.unwrap_err().contains("Nothing was recorded"));
    s._db_anchor.lock().unwrap().execute("INSERT INTO chat_spawns(child,parent) VALUES('dev-helper',?1)", [DEV]).unwrap();
    tools::call_session(&s, "dev-helper", super::blind::SUBMIT_TOOL, &check("match")).await.unwrap();
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "nor a chat the holder opened");
    tools::call_session(&s, "checker", super::blind::SUBMIT_TOOL, &check("match")).await.unwrap();
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_some(), "another chat's match at this commit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_money_paths_declared_when_signed_hold_even_if_the_project_file_goes() {
    let (_dir, s) = server();
    let repo = "acme/merge-declared";
    fake_pr(repo, 412, green_pr(SHA));
    let (command, mut call) = merge_call(repo, "");
    call["declaredPaths"] = json!(["src/payroll/**"]);
    let id = sign(&s, "shell", call, DEV, 1);
    present(&s, DEV, &id).await;
    // DEV's project declares nothing now (no project at all here): the paths locked at signing still apply.
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none());
    assert!(last_note(&s, &id).contains("no blind check"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_base_branch_on_github_declares_money_paths_the_chat_cannot_remove() {
    let (_dir, s) = server();
    let repo = "acme/merge-remote-declared";
    fake_pr(repo, 412, green_pr(SHA));
    super::conditions::fake_declared(repo, "develop", "{\"blindCheck\": [\"src/payroll/**\"]}");
    let (command, call) = merge_call(repo, "");
    let id = sign(&s, "shell", call, DEV, 1);
    present(&s, DEV, &id).await;
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none(), "develop on GitHub declares src/payroll, which the PR changes");
    assert!(last_note(&s, &id).contains("no blind check"));
    tools::call_session(&s, "checker-remote", super::blind::SUBMIT_TOOL, &json!({"repo": repo, "pr": 412, "commit": SHA, "verdict": "match", "cases": [1], "sources": ["HMRC"]})).await.unwrap();
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_some());
}

#[test]
fn a_merge_into_a_release_branch_cannot_be_signed() {
    let (_, call) = merge_call("acme/x", "");
    let mut main = call.clone();
    main["base"] = json!("main");
    assert!(target::for_paper("shell", &main).unwrap_err().contains("merge into main"));
    let mut master = call;
    master["base"] = json!("master");
    assert!(target::for_paper("shell", &master).is_err());
}

/// A paper signed while PPM still allowed its base is judged again when it is used, whatever its record says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paper_signed_for_a_release_branch_before_the_rule_is_not_honoured() {
    let (_dir, s) = server();
    let repo = "acme/merge-release-line";
    let (command, call) = merge_call(repo, "");
    let id = sign(&s, "shell", call, DEV, 1);
    {
        let db = s._db_anchor.lock().unwrap();
        let mut target = store::get(&db, &id).unwrap().unwrap().target;
        target["base"] = json!("release/1.2");
        let sha = super::store::sha256_hex(&target.to_string());
        db.execute("UPDATE approval_papers SET target_json=?1,target_sha256=?2 WHERE id=?3", rusqlite::params![target.to_string(), sha, id]).unwrap();
    }
    let mut pr = green_pr(SHA);
    pr["baseRefName"] = json!("release/1.2");
    fake_pr(repo, 412, pr);
    let presented = format!("{:?}", tools::call_session(&s, DEV, tools::USE, &json!({"paper": id})).await);
    assert!(presented.contains("names something no paper may allow"), "{presented}");
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none());
    assert_eq!(uses_left(&s, &id), 1);
}

/// A PR moved to a release branch after its paper was signed is not merged by that paper.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pr_moved_to_a_release_branch_after_signing_is_not_merged() {
    let (_dir, s) = server();
    let repo = "acme/merge-moved";
    let (command, call) = merge_call(repo, "");
    let id = sign(&s, "shell", call, DEV, 1);
    let mut pr = green_pr(SHA);
    pr["baseRefName"] = json!("release/1.2");
    fake_pr(repo, 412, pr);
    present(&s, DEV, &id).await;
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none());
    assert!(last_note(&s, &id).contains("branches"), "{}", last_note(&s, &id));
    assert_eq!(uses_left(&s, &id), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_goes_only_with_the_exact_draft_the_user_read() {
    let (dir, s) = server();
    let draft = dir.path().join("note.md");
    std::fs::write(&draft, "NX-6910 ships at 09:00.").unwrap();
    let path = draft.to_string_lossy().into_owned();
    let command = format!("gh pr comment 412 --repo nxsys/nxsys-backend --body-file {path}");
    let call = json!({"command": command, "draft": {"path": path, "sha256": store::sha256_hex("NX-6910 ships at 09:00.")}});
    let id = sign(&s, "shell", call, DEV, 2);
    present(&s, DEV, &id).await;
    std::fs::write(&draft, "NX-6910 ships at 09:00. Also deleting the old tables.").unwrap();
    assert!(spend(&s, DEV, "Bash", &command, Pin::Command).await.is_none());
    assert!(last_note(&s, &id).contains("draft file changed"));
    std::fs::write(&draft, "NX-6910 ships at 09:00.").unwrap();
    assert!(spend(&s, DEV, "Bash", &format!("{command} --edit-last"), Pin::Command).await.is_none(), "nearly the same command");
    let spent = spend(&s, DEV, "Bash", &command, Pin::Command).await.expect("the signed text, the signed command");
    assert_eq!(spent.uses_left, 1);
    // Claude: the command now sends PPM's own copy of the text it checked, not the file a chat could still change.
    let sent = spent.updated_command.expect("pointed at PPM's copy");
    let copy = super::target_shell::message_draft(&sent, false).unwrap();
    assert!(copy.contains("paper-drafts") && copy != path, "{sent}");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "NX-6910 ships at 09:00.");
    assert!(sent.starts_with("gh pr comment 412 --repo nxsys/nxsys-backend --body-file "), "{sent}");
    // Codex cannot change the command: the file itself is sent, checked just before.
    present(&s, DEV, &id).await;
    let codex = spend(&s, DEV, "Bash", &command, Pin::None).await.expect("the second use");
    assert_eq!(codex.updated_command, None);
    assert!(spend(&s, "other-chat", "Bash", &command, Pin::Command).await.is_none(), "another chat");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_to_a_chat_goes_with_its_exact_text_only() {
    let (_dir, s) = server();
    let id = sign(&s, "send_to_session", json!({"sessionId": "ql-nxsys", "message": "Release NX-6910 at 09:00"}), DEV, 1);
    present(&s, DEV, &id).await;
    let card = |text: &str, kind: &str| json!({"kind": kind, "targetSessionId": "ql-nxsys", "targetTitle": "QL Nxsys", "message": text});
    assert!(gate::spend_for(&s, DEV, "ppm:session_collab", &card("Release NX-6910 at 10:00", "escalation")).await.is_none(), "other text");
    assert!(gate::spend_for(&s, DEV, "ppm:session_collab", &json!({"kind": "pair_limit", "targetSessionId": "ql-nxsys"})).await.is_none(), "not a message card");
    let mut elsewhere = card("Release NX-6910 at 09:00", "escalation");
    elsewhere["targetSessionId"] = json!("ql-ppm");
    assert!(gate::spend_for(&s, DEV, "ppm:session_collab", &elsewhere).await.is_none(), "another chat");
    assert!(gate::spend_for(&s, DEV, "ppm:session_collab", &card("Release NX-6910 at 09:00", "escalation")).await.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_the_spot_work_never_passes_whatever_is_held() {
    let (dir, s) = server();
    let draft = dir.path().join("note.md");
    std::fs::write(&draft, "hello").unwrap();
    let path = draft.to_string_lossy().into_owned();
    let id = sign(&s, "shell", json!({"command": format!("gh pr comment 1 --repo a/b --body-file {path}"), "draft": {"path": path, "sha256": store::sha256_hex("hello")}}), DEV, 5);
    present(&s, DEV, &id).await;
    for command in ["git push origin main", "npm publish", "gh release create v1.0.0", "rm -rf /srv/data", "vercel --prod", "psql -c \"DELETE FROM payroll\"", "ak secrets get KEY"] {
        assert!(spend(&s, DEV, "Bash", command, Pin::Command).await.is_none(), "{command}");
    }
    assert_eq!(uses_left(&s, &id), 5);
    for (tool, kind) in [("db_execute", "write"), ("vault_read", "vault"), ("rules_change", "rules"), ("session_set_mode", "mode")] {
        assert!(target::on_the_spot(tool, &json!({})).is_some(), "{kind}");
        assert!(target::for_paper(tool, &json!({})).is_err(), "{kind}");
    }
}
