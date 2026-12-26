//! The tools that replace `ppm ext`, `ppm git worktree/tag/continue/abort` and `ppm design create` for an AI chat: each
//! runs the route the command ran, the gated ones only after the user's card, and odd input is refused before anything.
use super::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const CALLER: &str = "aaaaaaaa-0000-4000-8000-000000000001";

struct Fx {
    _tmp: tempfile::TempDir,
    server: Server,
    proj: PathBuf,
    _live: (tokio::sync::mpsc::Receiver<Value>, std::sync::Arc<std::sync::Mutex<Value>>),
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// A project `demo` that is a git repository with one commit, and a running chat in it (cards need a live chat).
fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    // The canonical folder: git reports worktree paths that way, and the remove route compares them as written.
    let root = tmp.path().canonicalize().unwrap();
    let proj = root.join("demo");
    std::fs::create_dir_all(&proj).unwrap();
    git(&proj, &["init", "-q", "-b", "main"]);
    std::fs::write(proj.join("a.txt"), "a\n").unwrap();
    git(&proj, &["add", "-A"]);
    git(&proj, &["commit", "-qm", "base"]);
    let server = crate::test_server(root.join("ppm-home"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    for (name, path) in [("demo", proj.clone()), ("other", root.join("other"))] {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES(?1,?2,0)", rusqlite::params![name, path.to_string_lossy()]).unwrap();
    }
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-27T00:00:00.000Z')", [CALLER]).unwrap();
    // Ask mode: a gated action asks. A new install's provider default is Bypass, which would ask nothing.
    db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES(?1,'default')", [CALLER]).unwrap();
    let live = server.chats.insert_test_handle(&server, "demo", proj.clone(), CALLER, "thinking");
    Fx { _tmp: tmp, server, proj, _live: live }
}

async fn run(f: &Fx, tool: &str, args: Value) -> Value {
    call(f.server.clone(), "demo".into(), CALLER.into(), tool, args).await.unwrap()
}

fn text(v: &Value) -> &str {
    v["content"][0]["text"].as_str().unwrap_or_default()
}

fn json_of(v: &Value) -> Value {
    assert_ne!(v["isError"], true, "{v}");
    serde_json::from_str(text(v)).unwrap()
}

async fn card(f: &Fx) -> (String, Value) {
    for _ in 0..500 {
        if let Some(id) = f.server.collab_approvals.pending_id_for(CALLER) {
            let input = f.server.collab_approvals.pending_input(&id).unwrap();
            return (id, input);
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("no card appeared");
}

/// Runs `tool` in the background, answers its card with `answer`, and gives back the card and the tool's answer.
async fn answered(f: &Fx, tool: &str, args: Value, answer: &str) -> (Value, Value) {
    let (s, tool_name) = (f.server.clone(), tool.to_owned());
    let task = tokio::spawn(async move { call(s, "demo".into(), CALLER.into(), &tool_name, args).await.unwrap() });
    let (id, input) = card(f).await;
    assert!(f.server.collab_approvals.settle_test(&id, answer));
    (input, task.await.unwrap())
}

/// The chat's own permission mode, as the chat's settings store it.
fn set_mode(f: &Fx, mode: &str) {
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    db.execute("UPDATE chat_permission_modes SET mode=?2 WHERE id=?1", [CALLER, mode]).unwrap();
}

/// The chat's running turn is one nobody started (a schedule's wake, a watch, Overnight's news).
fn unattended(f: &Fx) {
    f.server.chats.set_test_origin("demo", CALLER, Some(crate::assistant::full_mode::TurnOrigin::Unattended));
}

/// An installed extension declaring `command`. A disabled one is refused by the execute route itself, before any
/// extension host starts: a test sees the route was reached without running extension code.
fn insert_extension(f: &Fx, id: &str, command: &str, enabled: bool) {
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    let manifest = json!({"id": id, "displayName": "Hello", "version": "1.2.3", "main": "index.js",
        "contributes": {"commands": [{"command": command, "title": "Say hello"}]}});
    db.execute("INSERT INTO extension_catalog(id,folder,manifest,enabled) VALUES(?1,'/nowhere',?2,?3)", rusqlite::params![id, manifest.to_string(), enabled]).unwrap();
}

/// Listing only reads: no card in any mode, an unattended turn's included.
#[tokio::test]
async fn git_worktree_list_never_asks() {
    let f = fx();
    for mode in ["default", "plan", "acceptEdits", "bypassPermissions"] {
        set_mode(&f, mode);
        let listed = json_of(&run(&f, GIT_WORKTREE, json!({"action": "list"})).await);
        assert_eq!(listed["worktrees"].as_array().unwrap().len(), 1, "{mode}: {listed}");
    }
    set_mode(&f, "default");
    unattended(&f);
    assert_eq!(json_of(&run(&f, GIT_WORKTREE, json!({"action": "list"})).await)["action"], "list");
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none(), "listing asks nothing");
}

/// Adding makes a folder and a branch: outside Bypass it waits for the tool's own card, a no adds nothing, and a turn
/// nobody started is refused rather than left on a card nobody answers.
#[tokio::test]
async fn git_worktree_add_in_default_mode_asks() {
    let f = fx();
    let wt = f.proj.parent().unwrap().join("demo-wt");
    let add = json!({"action": "add", "path": "../demo-wt", "new_branch": "wt"});

    let (input, out) = answered(&f, GIT_WORKTREE, add.clone(), "deny").await;
    assert_eq!((input["kind"].as_str(), input["tool"].as_str()), (Some("tool_action"), Some("git_worktree")));
    assert_eq!(input["summary"]["headline"], json!(format!("Add the worktree {}", wt.to_string_lossy())));
    assert!(input["summary"]["facts"].to_string().contains("\"wt\""), "{input}");
    assert!(out["isError"] == true && text(&out).contains("said no"), "{out}");
    assert!(!wt.exists(), "a declined card adds nothing");

    let (_, out) = answered(&f, GIT_WORKTREE, add.clone(), "allow_once").await;
    assert_eq!(json_of(&out)["path"], json!(wt.to_string_lossy()));
    assert!(wt.join("a.txt").is_file(), "added once allowed");

    unattended(&f);
    let refused = run(&f, GIT_WORKTREE, json!({"action": "add", "path": "../demo-wt2", "new_branch": "wt2"})).await;
    assert_eq!(text(&refused), crate::assistant::full_mode::UNATTENDED_REFUSAL);
    assert!(!f.proj.parent().unwrap().join("demo-wt2").exists());
}

/// The command `ppm git worktree add` ran unasked in a Bypass chat's shell, and so does the tool, an unattended turn's too.
#[tokio::test]
async fn git_worktree_add_in_bypass_runs_without_a_card() {
    let f = fx();
    set_mode(&f, "bypassPermissions");
    let added = json_of(&run(&f, GIT_WORKTREE, json!({"action": "add", "path": "../demo-wt", "new_branch": "wt"})).await);
    let wt = f.proj.parent().unwrap().join("demo-wt");
    assert_eq!(added["path"], json!(wt.to_string_lossy()));
    assert!(wt.join("a.txt").is_file(), "the worktree was checked out");
    unattended(&f);
    json_of(&run(&f, GIT_WORKTREE, json!({"action": "add", "path": "../demo-wt2", "new_branch": "wt2"})).await);
    assert!(f.proj.parent().unwrap().join("demo-wt2").is_dir());
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none(), "no card in Bypass");
}

#[tokio::test]
async fn git_worktree_remove_and_tag_wait_for_the_card_and_a_no_does_nothing() {
    let f = fx();
    let (_, added) = answered(&f, GIT_WORKTREE, json!({"action": "add", "path": "../demo-wt", "new_branch": "wt"}), "allow_once").await;
    json_of(&added);
    let wt = f.proj.parent().unwrap().join("demo-wt");

    let (input, out) = answered(&f, GIT_WORKTREE, json!({"action": "remove", "path": "../demo-wt"}), "deny").await;
    assert_eq!(input["kind"], "tool_action");
    assert_eq!(input["tool"], "git_worktree");
    assert!(input["summary"]["headline"].as_str().unwrap().starts_with("Remove the worktree"), "{input}");
    assert_eq!(out["isError"], true);
    assert!(text(&out).contains("said no"), "{out}");
    assert!(wt.is_dir(), "a declined card removes nothing");

    let (_, out) = answered(&f, GIT_WORKTREE, json!({"action": "remove", "path": "../demo-wt"}), "allow_once").await;
    assert_eq!(json_of(&out)["action"], "remove");
    assert!(!wt.exists(), "removed once allowed");

    let (input, out) = answered(&f, GIT_WORKTREE, json!({"action": "tag", "name": "v1"}), "allow_once").await;
    assert_eq!(input["summary"]["headline"], "Tag the current commit as v1");
    assert_eq!(json_of(&out)["name"], "v1");
    assert_eq!(git(&f.proj, &["tag", "-l"]), "v1");
}

#[tokio::test]
async fn git_worktree_refuses_odd_input_and_another_project_before_anything() {
    let f = fx();
    for (args, says) in [
        (json!({"action": "rebase"}), "`action` must be one of"),
        (json!({}), "`action` must be one of"),
        (json!({"action": "add"}), "`path` is required"),
        (json!({"action": "remove", "path": "../x", "force": "yes"}), "`force` must be"),
        (json!({"action": "tag"}), "`name` is required"),
        (json!({"action": "tag", "name": 7}), "`name` must be text"),
        (json!({"action": "list", "project": "other"}), "own project only"),
    ] {
        let out = run(&f, GIT_WORKTREE, args.clone()).await;
        assert_eq!(out["isError"], true, "{args}");
        assert!(text(&out).contains(says), "{args}: {}", text(&out));
    }
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none());
}

#[tokio::test]
async fn ext_list_reads_the_catalog_without_the_manifest() {
    let f = fx();
    insert_extension(&f, "demo.hello", "demo.hello.say", true);
    let out = json_of(&run(&f, EXT_LIST, json!({})).await);
    let ext = out["extensions"].as_array().unwrap().iter().find(|e| e["id"] == "demo.hello").cloned().unwrap();
    assert_eq!(ext["version"], "1.2.3");
    assert_eq!(ext["commands"], json!([{"command": "demo.hello.say", "title": "Say hello"}]));
    assert!(ext.get("manifest").is_none());
}

#[tokio::test]
async fn ext_run_in_default_mode_asks() {
    let f = fx();
    insert_extension(&f, "demo.hello", "demo.hello.say", true);
    let (input, out) = answered(&f, EXT_RUN, json!({"command": "demo.hello.say", "args": ["x"]}), "deny").await;
    assert_eq!(input["tool"], "ext_run");
    let facts = input["summary"]["facts"].to_string();
    assert!(facts.contains("Hello (demo.hello)") && facts.contains("demo.hello.say"), "{facts}");
    assert_eq!(out["isError"], true);
    assert!(text(&out).contains("said no"), "{out}");
    // Odd input and an undeclared command never reach a card.
    for (args, says) in [
        (json!({}), "`command` is required"),
        (json!({"command": "demo.hello.say", "args": "x"}), "`args` must be an array"),
        (json!({"command": "demo.hello.say", "timeout_ms": 5}), "`timeout_ms` must be"),
        (json!({"command": "nobody.declares.this"}), "No installed extension declares"),
    ] {
        let out = run(&f, EXT_RUN, args.clone()).await;
        assert!(out["isError"] == true && text(&out).contains(says), "{args}: {out}");
    }
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none());
}

#[tokio::test]
async fn ext_install_asks_first_and_odd_names_are_refused() {
    let f = fx();
    let out = run(&f, EXT_INSTALL, json!({"name": "../evil"})).await;
    assert!(out["isError"] == true && text(&out).contains("npm package name"), "{out}");
    let (input, out) = answered(&f, EXT_INSTALL, json!({"name": "ppm-ext-hello"}), "deny").await;
    assert_eq!(input["summary"]["headline"], "Install the extension package ppm-ext-hello from npm");
    assert!(input["summary"]["warning"].is_string());
    assert!(out["isError"] == true && text(&out).contains("said no"), "{out}");
    assert!(!f.server.home.join("extensions").exists(), "nothing was installed");
}

#[tokio::test]
async fn design_create_makes_a_design_in_the_chats_own_project() {
    let f = fx();
    // Bypass: made at once, as `ppm design create` was in a Bypass chat's shell. Odd input is refused before any card.
    set_mode(&f, "bypassPermissions");
    let out = json_of(&run(&f, DESIGN_CREATE, json!({"title": "Landing page"})).await);
    let slug = out["design"]["slug"].as_str().unwrap().to_owned();
    assert_eq!(out["project"], "demo");
    assert!(f.proj.join("designs").join(&slug).is_dir(), "{out}");
    for (args, says) in [
        (json!({}), "`title` is required"),
        (json!({"title": "X", "kind": "poster"}), "`kind` must be"),
        (json!({"title": "X", "project": "other"}), "own project only"),
        (json!({"title": ["X"]}), "`title` must be text"),
    ] {
        let out = run(&f, DESIGN_CREATE, args.clone()).await;
        assert!(out["isError"] == true && text(&out).contains(says), "{args}: {out}");
    }
}

/// Creating a design writes files: outside Bypass (Plan included) it waits for the tool's own card, and a no creates
/// nothing. An unattended turn outside Bypass is refused.
#[tokio::test]
async fn design_create_in_plan_mode_asks() {
    let f = fx();
    set_mode(&f, "plan");
    let designs = f.proj.join("designs");
    let (input, out) = answered(&f, DESIGN_CREATE, json!({"title": "Landing page", "kind": "slides"}), "deny").await;
    assert_eq!((input["kind"].as_str(), input["tool"].as_str()), (Some("tool_action"), Some("design_create")));
    assert_eq!(input["summary"]["headline"], "Create the design \"Landing page\"");
    assert!(input["summary"]["facts"].to_string().contains("slides"), "{input}");
    assert!(out["isError"] == true && text(&out).contains("said no"), "{out}");
    assert!(!designs.exists() || std::fs::read_dir(&designs).unwrap().next().is_none(), "a declined card creates nothing");

    let (_, out) = answered(&f, DESIGN_CREATE, json!({"title": "Landing page"}), "allow_once").await;
    let slug = json_of(&out)["design"]["slug"].as_str().unwrap().to_owned();
    assert!(designs.join(&slug).is_dir());

    unattended(&f);
    let refused = run(&f, DESIGN_CREATE, json!({"title": "Night page"})).await;
    assert_eq!(text(&refused), crate::assistant::full_mode::UNATTENDED_REFUSAL);
}

#[test]
fn the_assistant_names_a_project_and_is_not_offered_stop_or_delete() {
    for tool in TOOLS {
        assert!(tool_on(tool, false), "{tool} is on for a project chat");
    }
    assert!(!tool_on(SESSION_STOP, true) && !tool_on(SESSION_DELETE, true));
    assert!(tool_on(GIT_WORKTREE, true) && tool_on(EXT_RUN, true) && tool_on(DESIGN_CREATE, true));
    assert!(!tool_on("create_session", false), "only this family");

    let f = fx();
    let db = crate::storage::open_known(&f.server.home, Some(f.server.db_id)).unwrap();
    let assistant = crate::assistant::sessions::PROJECT;
    assert!(target_project(&db, assistant, None).unwrap_err().1.contains("`project` is required"));
    assert!(target_project(&db, assistant, Some(&json!(assistant))).is_err());
    assert!(target_project(&db, assistant, Some(&json!("nope"))).unwrap_err().1.contains("No registered project"));
    assert_eq!(target_project(&db, assistant, Some(&json!("other"))).unwrap().0, "other");
    assert_eq!(target_project(&db, "demo", None).unwrap().0, "demo");
}

/// Every tool here is defined on the session tools server, so a chat really is offered it.
#[test]
fn every_tool_is_served_by_the_session_tools_server() {
    let served = crate::specs::mcp::session_tool_names();
    for tool in TOOLS {
        assert!(served.iter().any(|t| t == tool), "{tool} is missing from collab/tools.json");
    }
}

/// The command `ext_run` replaces ran unasked in a Bypass chat's shell: the tool does too, straight to the route.
#[tokio::test]
async fn ext_run_in_bypass_runs_without_a_card() {
    let f = fx();
    insert_extension(&f, "demo.hello", "demo.hello.say", false);
    set_mode(&f, "bypassPermissions");
    let out = run(&f, EXT_RUN, json!({"command": "demo.hello.say"})).await;
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none(), "no card in Bypass");
    // Past the gate: the execute route itself answered (the extension is disabled, so no host starts).
    assert!(text(&out).starts_with("demo.hello.say did not run to the end") && text(&out).contains("is disabled"), "{out}");
}

/// A turn nobody started: in Bypass the command ran as it always did; in any other mode nobody can answer a card.
#[tokio::test]
async fn scheduled_bypass_turn_runs_ext_run_as_before() {
    let f = fx();
    insert_extension(&f, "demo.hello", "demo.hello.say", false);
    unattended(&f);
    let refused = run(&f, EXT_RUN, json!({"command": "demo.hello.say"})).await;
    assert_eq!(refused["isError"], true);
    assert_eq!(text(&refused), crate::assistant::full_mode::UNATTENDED_REFUSAL);
    set_mode(&f, "bypassPermissions");
    let out = run(&f, EXT_RUN, json!({"command": "demo.hello.say"})).await;
    assert!(text(&out).contains("is disabled"), "the execute route answered, as the shell command reached it: {out}");
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none());
}

#[tokio::test]
async fn git_worktree_prune_in_bypass_runs_without_a_card() {
    let f = fx();
    set_mode(&f, "bypassPermissions");
    let out = json_of(&run(&f, GIT_WORKTREE, json!({"action": "prune"})).await);
    assert_eq!(out["action"], "prune");
    assert!(f.server.collab_approvals.pending_id_for(CALLER).is_none(), "no card in Bypass");
}

#[tokio::test]
async fn git_worktree_prune_in_default_mode_asks() {
    let f = fx();
    let (input, out) = answered(&f, GIT_WORKTREE, json!({"action": "prune"}), "allow_once").await;
    assert_eq!(input["summary"]["headline"], "Forget the worktrees whose folders are gone");
    assert_eq!(json_of(&out)["action"], "prune");
}

#[tokio::test]
async fn scheduled_bypass_turn_runs_git_worktree_prune_as_before() {
    let f = fx();
    unattended(&f);
    let refused = run(&f, GIT_WORKTREE, json!({"action": "prune"})).await;
    assert_eq!(text(&refused), crate::assistant::full_mode::UNATTENDED_REFUSAL);
    set_mode(&f, "bypassPermissions");
    assert_eq!(json_of(&run(&f, GIT_WORKTREE, json!({"action": "prune"})).await)["action"], "prune");
}
