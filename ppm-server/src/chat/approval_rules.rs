//! "Allow for this chat" and "Always allow in this project" on an ordinary Claude chat's
//! approval card (`PreToolUse` hook).
//! Port of `src/services/approval-rules.ts` (pin `b22b8718`), with one deviation (ppm/88, hienlh's
//! review of PR #107): a command that "Allow & remember"'s denylist refuses (`command_refusal`) is
//! only ever ruled as that exact command, and a `bash:` prefix rule — one already saved in
//! `approval-rules.json` included — never covers it, so `rm a.txt` cannot let `rm -rf src` through.
//! The denylist also refuses a command behind a wrapper (`timeout`, `flock`, `nice`…) or a leading
//! `NAME=value`, whose real program a prefix rule cannot see.
use super::remembered_approvals::{command_refusal, command_words};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalRule {
    pub key: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalScope {
    Chat,
    Project,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ApprovalChoice {
    pub scope: Option<ApprovalScope>,
    pub message: Option<String>,
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

fn is_never_ruled(tool: &str) -> bool {
    matches!(tool, "AskUserQuestion" | "ExitPlanMode" | "EnterPlanMode")
}

fn has_shell_composition(command: &str) -> bool {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[;&|`<>\n\r]|\$\(|\$\{|\$\["#).unwrap());
    RE.is_match(command)
}

fn is_subcommand(word: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]*$").unwrap());
    RE.is_match(word)
}

fn shell_command(input: &Value) -> Option<&str> {
    input
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn command_prefix(command: &str) -> String {
    let mut parts = command.split_whitespace();
    let program = parts.next().unwrap_or("");
    if let Some(second) = parts.next() {
        if !program.contains('/') && is_subcommand(second) {
            return format!("{program} {second}");
        }
    }
    program.to_owned()
}

/// A command no prefix rule may cover: one the denylist refuses, or one it cannot read as words.
fn refused_command(command: &str) -> bool {
    command_words(Some(&Value::String(command.to_owned())))
        .is_none_or(|words| command_refusal(&words).is_some())
}

/// The rule a card offers for this call, or `None` when it offers none.
pub(crate) fn approval_rule_for(tool_name: &str, input: &Value) -> Option<ApprovalRule> {
    if is_never_ruled(tool_name) {
        return None;
    }
    if tool_name == "Bash" {
        let command = shell_command(input)?;
        if has_shell_composition(command) || refused_command(command) {
            return Some(ApprovalRule {
                key: format!("bash-exact:{command}"),
                label: "this exact command".into(),
            });
        }
        let prefix = command_prefix(command);
        return Some(ApprovalRule {
            key: format!("bash:{prefix}"),
            label: format!("`{prefix}` commands"),
        });
    }
    if is_edit_tool(tool_name) {
        return Some(ApprovalRule {
            key: "edits".into(),
            label: "file edits".into(),
        });
    }
    Some(ApprovalRule {
        key: format!("tool:{tool_name}"),
        label: tool_name.to_owned(),
    })
}

/// Whether a saved rule key covers this call.
pub(crate) fn rule_covers(key: &str, tool_name: &str, input: &Value) -> bool {
    if key == "edits" {
        return is_edit_tool(tool_name);
    }
    if let Some(tool) = key.strip_prefix("tool:") {
        return tool == tool_name;
    }
    if tool_name != "Bash" {
        return false;
    }
    let Some(command) = shell_command(input) else {
        return false;
    };
    if let Some(exact) = key.strip_prefix("bash-exact:") {
        return exact == command;
    }
    let Some(prefix) = key.strip_prefix("bash:") else {
        return false;
    };
    if has_shell_composition(command) || refused_command(command) {
        return false;
    }
    let words: Vec<&str> = command.split_whitespace().collect();
    let want: Vec<&str> = prefix.split(' ').collect();
    words.len() >= want.len() && want.iter().enumerate().all(|(i, w)| words[i] == *w)
}

/// Defensive parser for `{ scope, message }` sent alongside `approval_response`.
pub(crate) fn approval_choice_from(data: &Value) -> ApprovalChoice {
    let Some(obj) = data.as_object() else {
        return ApprovalChoice::default();
    };
    let scope = match obj.get("scope").and_then(Value::as_str) {
        Some("chat") => Some(ApprovalScope::Chat),
        Some("project") => Some(ApprovalScope::Project),
        _ => None,
    };
    let message = obj
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(4_000).collect());
    ApprovalChoice { scope, message }
}

/// Per-server store for in-memory chat approval rules + serialized disk updates for
/// `<ppm_home>/approval-rules.json`.
#[derive(Clone, Default)]
pub(crate) struct ChatRules {
    chats: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    file_lock: Arc<Mutex<()>>,
}

const MAX_RULES_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn rules_path(ppm_home: &Path) -> PathBuf {
    ppm_home.join("approval-rules.json")
}

fn invalid_rules(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

#[derive(Debug)]
enum ReadRulesOutcome {
    Missing,
    Loaded(Value),
}

fn validate_rules_file(value: &Value) -> std::io::Result<()> {
    let Some(root) = value.as_object() else {
        return Err(invalid_rules("approval-rules.json root must be a JSON object"));
    };
    if root.get("version") != Some(&json!(1)) {
        return Err(invalid_rules("unsupported approval-rules.json version"));
    }
    let Some(projects) = root.get("projects").and_then(Value::as_object) else {
        return Err(invalid_rules("approval-rules.json projects must be an object"));
    };
    for (proj, list_val) in projects {
        let Some(list) = list_val.as_array() else {
            return Err(invalid_rules(format!(
                "approval-rules.json entry for \"{proj}\" must be an array"
            )));
        };
        for item in list {
            let Some(obj) = item.as_object() else {
                return Err(invalid_rules(format!(
                    "approval-rules.json rule in \"{proj}\" must be an object"
                )));
            };
            if obj.get("key").and_then(Value::as_str).is_none_or(str::is_empty) {
                return Err(invalid_rules(format!(
                    "approval-rules.json rule in \"{proj}\" is missing a non-empty string key"
                )));
            }
        }
    }
    Ok(())
}

/// Reads and validates `<ppm_home>/approval-rules.json` using a single open file descriptor.
/// Only `ErrorKind::NotFound` returns `Ok(Missing)`; oversized files, symlinks, non-regular files,
/// invalid JSON, unsupported versions, malformed shapes, and I/O errors return `Err` so mutations
/// never overwrite existing rules on disk.
fn read_rules_file_checked(ppm_home: &Path) -> std::io::Result<ReadRulesOutcome> {
    use std::io::Read;
    let path = rules_path(ppm_home);
    let file = match crate::storage::platform_win::open_regular_nofollow(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ReadRulesOutcome::Missing),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid_rules("approval-rules.json is not a regular file"));
    }
    if meta.len() > MAX_RULES_FILE_BYTES {
        return Err(invalid_rules(format!(
            "approval-rules.json exceeds {} byte limit",
            MAX_RULES_FILE_BYTES
        )));
    }
    let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    file.take(MAX_RULES_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_RULES_FILE_BYTES {
        return Err(invalid_rules(format!(
            "approval-rules.json exceeds {} byte limit",
            MAX_RULES_FILE_BYTES
        )));
    }
    let value: Value = serde_json::from_slice(&buf)
        .map_err(|e| invalid_rules(format!("invalid approval-rules.json JSON: {e}")))?;
    validate_rules_file(&value)?;
    Ok(ReadRulesOutcome::Loaded(value))
}

fn write_rules_file(ppm_home: &Path, file: &Value) -> std::io::Result<()> {
    use std::io::Write;
    validate_rules_file(file)?;
    let body = serde_json::to_string_pretty(file)
        .map_err(|e| invalid_rules(format!("failed to serialize approval-rules.json: {e}")))?;
    if body.len() as u64 > MAX_RULES_FILE_BYTES {
        return Err(invalid_rules(format!(
            "approval-rules.json would exceed {} byte limit ({} bytes)",
            MAX_RULES_FILE_BYTES,
            body.len()
        )));
    }
    let path = rules_path(ppm_home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    let mut f = crate::storage::platform_win::open_private_create_new(&tmp)?;
    if let Err(e) = f.write_all(body.as_bytes()).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    drop(f);
    if let Err(e) = crate::storage::platform_win::set_owner_only_permissions(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

impl ChatRules {
    fn lock_files(&self) -> std::sync::MutexGuard<'_, ()> {
        self.file_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_chats(&self) -> std::sync::MutexGuard<'_, HashMap<String, HashSet<String>>> {
        self.chats.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn list_project_rules(&self, ppm_home: &Path) -> std::io::Result<Vec<Value>> {
        let _guard = self.lock_files();
        let file = match read_rules_file_checked(ppm_home)? {
            ReadRulesOutcome::Missing => return Ok(Vec::new()),
            ReadRulesOutcome::Loaded(f) => f,
        };
        let mut rows = Vec::new();
        for (path, list) in file["projects"].as_object().into_iter().flatten() {
            for rule in list.as_array().into_iter().flatten() {
                let mut row = json!({ "projectPath": path });
                for (k, v) in rule.as_object().into_iter().flatten() {
                    row[k] = v.clone();
                }
                rows.push(row);
            }
        }
        Ok(rows)
    }

    pub(crate) fn remove_project_rule(
        &self,
        ppm_home: &Path,
        project_path: &str,
        key: &str,
    ) -> std::io::Result<bool> {
        let _guard = self.lock_files();
        let mut file = match read_rules_file_checked(ppm_home)? {
            ReadRulesOutcome::Missing => return Ok(false),
            ReadRulesOutcome::Loaded(f) => f,
        };
        let Some(list) = file["projects"].get(project_path).and_then(Value::as_array).cloned() else {
            return Ok(false);
        };
        if !list.iter().any(|r| r["key"].as_str() == Some(key)) {
            return Ok(false);
        }
        let rest: Vec<Value> = list
            .into_iter()
            .filter(|r| r["key"].as_str() != Some(key))
            .collect();
        if let Some(projects) = file.get_mut("projects").and_then(Value::as_object_mut) {
            if rest.is_empty() {
                projects.remove(project_path);
            } else {
                projects.insert(project_path.to_owned(), json!(rest));
            }
        } else {
            return Err(invalid_rules("approval-rules.json projects must be an object"));
        }
        write_rules_file(ppm_home, &file)?;
        Ok(true)
    }

    pub(crate) fn allow_for_chat(&self, session_id: &str, key: &str) {
        self.lock_chats()
            .entry(session_id.to_owned())
            .or_default()
            .insert(key.to_owned());
    }

    pub(crate) fn allow_for_project(
        &self,
        ppm_home: &Path,
        project_path: &str,
        rule: &ApprovalRule,
    ) -> std::io::Result<()> {
        let _guard = self.lock_files();
        let (mut file, existed) = match read_rules_file_checked(ppm_home)? {
            ReadRulesOutcome::Missing => (json!({ "version": 1, "projects": {} }), false),
            ReadRulesOutcome::Loaded(f) => (f, true),
        };
        let Some(projects) = file.get_mut("projects").and_then(Value::as_object_mut) else {
            return Err(invalid_rules("approval-rules.json projects must be an object"));
        };
        let Some(list) = projects
            .entry(project_path.to_owned())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        else {
            return Err(invalid_rules(format!(
                "approval-rules.json entry for \"{project_path}\" must be an array"
            )));
        };
        let already = list
            .iter()
            .any(|r| r["key"].as_str() == Some(rule.key.as_str()));
        if already && existed {
            return Ok(());
        }
        if !already {
            list.push(json!({
                "key": rule.key,
                "label": rule.label,
                "savedAt": jiff::Timestamp::now().to_string(),
            }));
        }
        write_rules_file(ppm_home, &file)
    }

    /// Which saved rule, if any, lets this call run without asking: `"chat"` or `"project"`.
    pub(crate) fn saved_approval(
        &self,
        ppm_home: &Path,
        session_id: &str,
        project_path: Option<&str>,
        tool_name: &str,
        input: &Value,
    ) -> Option<&'static str> {
        {
            let map = self.lock_chats();
            if let Some(keys) = map.get(session_id) {
                if keys.iter().any(|k| rule_covers(k, tool_name, input)) {
                    return Some("chat");
                }
            }
        }
        let project_path = project_path.filter(|s| !s.is_empty())?;
        let _guard = self.lock_files();
        let Ok(ReadRulesOutcome::Loaded(file)) = read_rules_file_checked(ppm_home) else {
            return None;
        };
        let list = file["projects"].get(project_path)?.as_array()?;
        if list.iter().any(|r| {
            r["key"]
                .as_str()
                .is_some_and(|k| rule_covers(k, tool_name, input))
        }) {
            return Some("project");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash(cmd: &str) -> Value {
        json!({ "command": cmd })
    }

    #[test]
    fn approval_rule_for_matches_ts() {
        assert_eq!(
            approval_rule_for("Bash", &bash("git status --short")),
            Some(ApprovalRule {
                key: "bash:git status".into(),
                label: "`git status` commands".into(),
            })
        );
        assert_eq!(
            approval_rule_for("Bash", &bash("ls -la src")),
            Some(ApprovalRule {
                key: "bash:ls".into(),
                label: "`ls` commands".into(),
            })
        );
        assert_eq!(
            approval_rule_for("Bash", &bash("./scripts/test.sh x")),
            Some(ApprovalRule {
                key: "bash:./scripts/test.sh".into(),
                label: "`./scripts/test.sh` commands".into(),
            })
        );
        for c in [
            "git status; rm -rf x",
            "cat a | sh",
            "echo $(id)",
            "ls > out",
            "a && b",
            "echo `id`",
        ] {
            assert_eq!(
                approval_rule_for("Bash", &bash(c)),
                Some(ApprovalRule {
                    key: format!("bash-exact:{c}"),
                    label: "this exact command".into(),
                })
            );
        }
        assert_eq!(approval_rule_for("Write", &json!({"file_path": "a"})).unwrap().key, "edits");
        assert_eq!(
            approval_rule_for("mcp__github__create_issue", &json!({})).unwrap().key,
            "tool:mcp__github__create_issue"
        );
        assert_eq!(approval_rule_for("AskUserQuestion", &json!({})), None);
        assert_eq!(approval_rule_for("ExitPlanMode", &json!({})), None);
        assert_eq!(approval_rule_for("EnterPlanMode", &json!({})), None);
    }

    #[test]
    fn rule_covers_matches_ts() {
        assert!(rule_covers("bash:git status", "Bash", &bash("git status")));
        assert!(rule_covers("bash:git status", "Bash", &bash("git status --porcelain")));
        assert!(!rule_covers("bash:git status", "Bash", &bash("git push")));
        assert!(!rule_covers("bash:git status", "Bash", &bash("git status && git push")));
        assert!(!rule_covers("bash:git status", "Bash", &bash("git statusx")));
        assert!(!rule_covers("bash:ls", "Bash", &bash("ls\nrm -rf x")));
        assert!(!rule_covers("bash:ls", "Edit", &bash("ls")));

        assert!(rule_covers("bash-exact:a && b", "Bash", &bash("a && b")));
        assert!(!rule_covers("bash-exact:a && b", "Bash", &bash("a && b && c")));
        assert!(rule_covers("edits", "MultiEdit", &json!({})));
        assert!(!rule_covers("edits", "Bash", &bash("ls")));
        assert!(rule_covers("tool:WebFetch", "WebFetch", &json!({})));
        assert!(!rule_covers("tool:WebFetch", "WebSearch", &json!({})));
    }

    /// ppm/88: a denylisted command is ruled only as itself, and no prefix rule (new, in memory or
    /// already on disk) lets a denylisted command through without a card.
    #[test]
    fn denylisted_commands_are_ruled_exactly_and_never_covered_by_a_prefix() {
        for (first, old_key, second) in [
            ("rm a.txt", "bash:rm", "rm -rf src"),
            ("bash x.sh", "bash:bash", "bash -c \"rm -rf src\""),
            ("python t.py", "bash:python", "python -c \"__import__('shutil').rmtree('src')\""),
            ("git checkout main", "bash:git checkout", "git checkout -- ."),
            ("git push", "bash:git push", "git push --force"),
            ("timeout 600 cargo test", "bash:timeout", "timeout 5 rm -r src"),
            ("RUST_LOG=debug cargo test", "bash:RUST_LOG=debug", "RUST_LOG=debug rm -r src"),
            ("RUST_LOG=debug cargo test", "bash:RUST_LOG=debug", "RUST_LOG=debug git push origin x"),
            ("flock /tmp/l cargo test", "bash:flock", "flock /tmp/l rm -r src"),
            ("systemd-run --user cargo test", "bash:systemd-run", "systemd-run --user rm -r src"),
        ] {
            let rule = approval_rule_for("Bash", &bash(first)).unwrap();
            if first != "python t.py" {
                assert_eq!(rule.key, format!("bash-exact:{first}"), "{first}");
                assert_eq!(rule.label, "this exact command");
            }
            assert!(!rule_covers(&rule.key, "Bash", &bash(second)), "{first} -> {second}");
            assert!(!rule_covers(old_key, "Bash", &bash(second)), "{old_key} -> {second}");
            assert!(rule_covers(&rule.key, "Bash", &bash(first)), "{first} covers itself");
        }
        // Commands the denylist allows keep their prefix rule.
        assert!(rule_covers("bash:python", "Bash", &bash("python t.py --fast")));
        assert!(rule_covers("bash:git status", "Bash", &bash("git status --short")));

        let tmp = tempfile::tempdir().unwrap();
        let rules = ChatRules::default();
        rules.allow_for_chat("chat-a", "bash:rm");
        assert_eq!(rules.saved_approval(tmp.path(), "chat-a", None, "Bash", &bash("rm -rf src")), None);
        let old = ApprovalRule { key: "bash:rm".into(), label: "`rm` commands".into() };
        rules.allow_for_project(tmp.path(), "/p/one", &old).unwrap();
        assert_eq!(
            rules.saved_approval(tmp.path(), "any", Some("/p/one"), "Bash", &bash("rm -rf src")),
            None
        );
        assert_eq!(
            rules.saved_approval(tmp.path(), "any", Some("/p/one"), "Bash", &bash("rm a.txt")),
            None
        );
    }

    #[test]
    fn chat_and_project_rules_are_scoped_and_private() {
        let tmp = tempfile::tempdir().unwrap();
        let rules = ChatRules::default();
        rules.allow_for_chat("chat-a", "bash:bun test");
        assert_eq!(
            rules.saved_approval(tmp.path(), "chat-a", None, "Bash", &bash("bun test x")),
            Some("chat")
        );
        assert_eq!(
            rules.saved_approval(tmp.path(), "chat-b", None, "Bash", &bash("bun test x")),
            None
        );

        let web = ApprovalRule { key: "tool:WebFetch".into(), label: "WebFetch".into() };
        rules.allow_for_project(tmp.path(), "/p/one", &web).unwrap();
        rules.allow_for_project(tmp.path(), "/p/one", &web).unwrap();
        assert_eq!(
            rules.saved_approval(tmp.path(), "any", Some("/p/one"), "WebFetch", &json!({})),
            Some("project")
        );
        assert_eq!(
            rules.saved_approval(tmp.path(), "any", Some("/p/two"), "WebFetch", &json!({})),
            None
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(rules_path(tmp.path())).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn approval_choice_from_parses_defensively() {
        assert_eq!(
            approval_choice_from(&json!({"scope": "chat"})),
            ApprovalChoice { scope: Some(ApprovalScope::Chat), message: None }
        );
        assert_eq!(
            approval_choice_from(&json!({"scope": "everywhere", "message": "   "})),
            ApprovalChoice { scope: None, message: None }
        );
        assert_eq!(
            approval_choice_from(&json!({"message": " use bun "})),
            ApprovalChoice { scope: None, message: Some("use bun".into()) }
        );
        assert_eq!(approval_choice_from(&json!("yes")), ApprovalChoice::default());
    }

    #[test]
    fn corrupt_unsupported_symlink_and_malformed_shapes_preserve_bytes_without_panic() {
        let rules = ChatRules::default();
        let new_rule = ApprovalRule { key: "tool:WebFetch".into(), label: "WebFetch".into() };

        // 1. Corrupt JSON, unsupported version, malformed projects map, and malformed project entries.
        let cases: &[(&str, &str)] = &[
            ("corrupt-json", "{not valid json"),
            ("unsupported-version", r#"{"version":2,"projects":{"/p/old":[{"key":"edits","label":"file edits","savedAt":"2026-12-01T00:00:00Z"}]}}"#),
            ("projects-not-object", r#"{"version":1,"projects":["nope"]}"#),
            ("project-entry-string", r#"{"version":1,"projects":{"/p/one":"not-an-array","/p/keep":[{"key":"edits","label":"file edits","savedAt":"2026-12-01T00:00:00Z"}]}}"#),
            ("project-entry-object", r#"{"version":1,"projects":{"/p/one":{"key":"edits"}}}"#),
            ("rule-not-object", r#"{"version":1,"projects":{"/p/one":[123]}}"#),
            ("rule-missing-key", r#"{"version":1,"projects":{"/p/one":[{"label":"no key"}]}}"#),
        ];

        for (name, raw) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let path = rules_path(tmp.path());
            std::fs::write(&path, raw).unwrap();

            // Mutation must return Err without panicking and leave bytes intact.
            let err = rules
                .allow_for_project(tmp.path(), "/p/one", &new_rule)
                .expect_err(&format!("{name}: allow_for_project must refuse"));
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{name}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), *raw, "{name}: bytes must be preserved");

            // Settings GET and DELETE must propagate errors (not pretend empty / 404) without modifying bytes.
            assert_eq!(
                rules.list_project_rules(tmp.path()).expect_err(name).kind(),
                std::io::ErrorKind::InvalidData,
                "{name}: list_project_rules must propagate InvalidData"
            );
            assert_eq!(rules.saved_approval(tmp.path(), "s", Some("/p/one"), "Edit", &json!({})), None, "{name}");
            assert_eq!(
                rules.remove_project_rule(tmp.path(), "/p/one", "edits").expect_err(name).kind(),
                std::io::ErrorKind::InvalidData,
                "{name}: remove_project_rule must propagate InvalidData"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), *raw, "{name}: remove must not alter bytes");
        }

        // Genuinely missing file still yields empty list and Ok(false) (HTTP 404).
        let absent = tempfile::tempdir().unwrap();
        assert!(rules.list_project_rules(absent.path()).unwrap().is_empty());
        assert_eq!(rules.remove_project_rule(absent.path(), "/p/one", "edits").unwrap(), false);

        // 2. Symlink and directory at approval-rules.json must be refused and left untouched.
        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("outside.json");
            let original = r#"{"version":1,"projects":{"/p/keep":[{"key":"edits","label":"file edits","savedAt":"2026-12-01T00:00:00Z"}]}}"#;
            std::fs::write(&target, original).unwrap();
            std::os::unix::fs::symlink(&target, rules_path(tmp.path())).unwrap();
            assert!(rules.allow_for_project(tmp.path(), "/p/one", &new_rule).is_err());
            assert!(rules.list_project_rules(tmp.path()).is_err());
            assert!(rules.remove_project_rule(tmp.path(), "/p/keep", "edits").is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
            assert!(rules_path(tmp.path()).symlink_metadata().unwrap().file_type().is_symlink());

            let tmp_dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(rules_path(tmp_dir.path())).unwrap();
            assert!(rules.allow_for_project(tmp_dir.path(), "/p/one", &new_rule).is_err());
            assert!(rules.list_project_rules(tmp_dir.path()).is_err());
            assert!(rules.remove_project_rule(tmp_dir.path(), "/p/keep", "edits").is_err());
            assert!(rules_path(tmp_dir.path()).is_dir());

            // Permission denied (transient I/O error) when non-root must fail GET/DELETE/save
            // without replacing bytes, and succeed cleanly on retry after recovery.
            if rustix::process::getuid().as_raw() != 0 {
                use std::os::unix::fs::PermissionsExt;
                let tmp_perm = tempfile::tempdir().unwrap();
                let p = rules_path(tmp_perm.path());
                std::fs::write(&p, original).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
                assert_eq!(
                    rules.allow_for_project(tmp_perm.path(), "/p/one", &new_rule).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
                assert_eq!(
                    rules.list_project_rules(tmp_perm.path()).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
                assert_eq!(
                    rules.remove_project_rule(tmp_perm.path(), "/p/keep", "edits").unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
                // Recover readability: original bytes are intact, GET lists the rule, DELETE revokes it.
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
                assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
                let listed = rules.list_project_rules(tmp_perm.path()).unwrap();
                assert_eq!(listed.len(), 1);
                assert_eq!(listed[0]["key"], "edits");
                assert_eq!(rules.remove_project_rule(tmp_perm.path(), "/p/keep", "edits").unwrap(), true);
                assert!(rules.list_project_rules(tmp_perm.path()).unwrap().is_empty());
                assert_eq!(rules.remove_project_rule(tmp_perm.path(), "/p/keep", "edits").unwrap(), false);
            }
        }

        // 3. Same ChatRules instance remains completely healthy (no poisoned file_lock) after all failures.
        let healthy = tempfile::tempdir().unwrap();
        rules.allow_for_project(healthy.path(), "/p/ok", &new_rule).unwrap();
        assert_eq!(
            rules.saved_approval(healthy.path(), "s", Some("/p/ok"), "WebFetch", &json!({})),
            Some("project")
        );
    }

    #[test]
    fn four_mib_read_write_boundary_preserves_existing_and_allows_retry() {
        let rules = ChatRules::default();
        let limit = MAX_RULES_FILE_BYTES as usize;

        // Helper: craft a valid pretty-printed rules JSON of exact target byte length.
        let make_exact_file = |target_bytes: usize| -> String {
            let base = json!({
                "version": 1,
                "projects": {
                    "/p/keep": [{
                        "key": "tool:KeepMe",
                        "label": "",
                        "savedAt": "2026-12-01T00:00:00Z"
                    }]
                }
            });
            let empty_len = serde_json::to_string_pretty(&base).unwrap().len();
            assert!(target_bytes >= empty_len);
            let pad = "a".repeat(target_bytes - empty_len);
            let filled = json!({
                "version": 1,
                "projects": {
                    "/p/keep": [{
                        "key": "tool:KeepMe",
                        "label": pad,
                        "savedAt": "2026-12-01T00:00:00Z"
                    }]
                }
            });
            let out = serde_json::to_string_pretty(&filled).unwrap();
            assert_eq!(out.len(), target_bytes);
            out
        };

        // 1. Read boundary: exact 4 MiB succeeds; 4 MiB + 1 is refused and preserved untouched.
        let tmp_read = tempfile::tempdir().unwrap();
        let exact_4m = make_exact_file(limit);
        std::fs::write(rules_path(tmp_read.path()), &exact_4m).unwrap();
        assert_eq!(
            rules.saved_approval(tmp_read.path(), "s", Some("/p/keep"), "KeepMe", &json!({})),
            Some("project"),
            "exact 4 MiB file must load"
        );
        assert_eq!(rules.list_project_rules(tmp_read.path()).unwrap().len(), 1);

        let over_4m = make_exact_file(limit + 1);
        std::fs::write(rules_path(tmp_read.path()), &over_4m).unwrap();
        assert_eq!(
            rules.saved_approval(tmp_read.path(), "s", Some("/p/keep"), "KeepMe", &json!({})),
            None,
            "4 MiB + 1 file must be refused on read"
        );
        assert_eq!(
            rules.list_project_rules(tmp_read.path()).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData,
            "4 MiB + 1 file must fail settings GET"
        );
        assert_eq!(
            rules.remove_project_rule(tmp_read.path(), "/p/keep", "tool:KeepMe").unwrap_err().kind(),
            std::io::ErrorKind::InvalidData,
            "4 MiB + 1 file must fail settings DELETE"
        );
        let probe = ApprovalRule { key: "tool:Small".into(), label: "Small".into() };
        let err = rules
            .allow_for_project(tmp_read.path(), "/p/new", &probe)
            .expect_err("allow_for_project must refuse existing > 4 MiB file");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(
            std::fs::read(rules_path(tmp_read.path())).unwrap().len(),
            limit + 1,
            "oversized file bytes must remain untouched"
        );

        // 2. Write boundary + retry: seed a valid file 300 bytes under 4 MiB.
        let tmp_write = tempfile::tempdir().unwrap();
        let near_limit = make_exact_file(limit - 300);
        std::fs::write(rules_path(tmp_write.path()), &near_limit).unwrap();

        // Adding a rule whose serialized size pushes past 4 MiB must fail BEFORE publishing,
        // leaving existing bytes intact and zero temp files behind.
        let too_big = ApprovalRule {
            key: "tool:Big".into(),
            label: "b".repeat(400),
        };
        let w_err = rules
            .allow_for_project(tmp_write.path(), "/p/keep", &too_big)
            .expect_err("write exceeding 4 MiB must be refused");
        assert_eq!(w_err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(
            std::fs::read_to_string(rules_path(tmp_write.path())).unwrap(),
            near_limit,
            "failed oversized write must keep prior file byte-for-byte"
        );
        let leftover_tmps: Vec<_> = std::fs::read_dir(tmp_write.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty(), "no temp file may remain after rejected write");

        // Retry with a smaller rule that fits within 4 MiB succeeds and preserves `/p/keep`!
        let small = ApprovalRule {
            key: "tool:Fit".into(),
            label: "Fit".into(),
        };
        rules.allow_for_project(tmp_write.path(), "/p/keep", &small).unwrap();
        let after = std::fs::read(rules_path(tmp_write.path())).unwrap();
        assert!(after.len() <= limit, "published file must stay <= 4 MiB");
        assert_eq!(
            rules.saved_approval(tmp_write.path(), "s", Some("/p/keep"), "KeepMe", &json!({})),
            Some("project")
        );
        assert_eq!(
            rules.saved_approval(tmp_write.path(), "s", Some("/p/keep"), "Fit", &json!({})),
            Some("project")
        );
        assert_eq!(rules.list_project_rules(tmp_write.path()).unwrap().len(), 2);
    }
}
