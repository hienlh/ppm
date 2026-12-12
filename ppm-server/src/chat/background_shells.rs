//! The background commands (Bash `run_in_background`) a chat's Claude CLI runs, for the shell bar above the composer:
//! TS `services/background-shell-registry.ts` (the registry, one per chat) and the `.output` discovery half of
//! `services/bash-output-spy.ts` (how a running command's output file is found). Streaming that file as `bash_output`
//! is `bash_output.rs`.

use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shell {
    /// The SDK's task id, which is also the `.output` file's name.
    pub shell_id: String,
    pub command: String,
    /// Absolute path of the SDK's `.output` file.
    pub output_path: String,
    pub tool_use_id: String,
    /// `running`, `stopping` or `stopped`.
    pub status: &'static str,
    /// When it was registered (ms since epoch).
    pub started_at: i64,
}

/// One chat's shells in the order they were first registered (TS keeps a `Map`, which iterates in insertion order).
#[derive(Default, Debug)]
pub(crate) struct Shells(Vec<Shell>);

/// What `register` takes: TS `Omit<BackgroundShell, "status" | "startedAt">`, the rest optional.
pub(crate) struct NewShell<'a> {
    pub shell_id: &'a str,
    pub command: &'a str,
    pub output_path: &'a str,
    pub tool_use_id: &'a str,
}

impl Shells {
    /// TS `register`: adds the shell, or updates one already known, keeping whatever the new record leaves empty.
    pub(crate) fn register(&mut self, shell: NewShell<'_>, now: i64) {
        let keep = |new: &str, old: Option<&String>| if new.is_empty() { old.cloned().unwrap_or_default() } else { new.to_owned() };
        match self.0.iter_mut().find(|s| s.shell_id == shell.shell_id) {
            Some(old) => {
                old.command = keep(shell.command, Some(&old.command));
                old.output_path = keep(shell.output_path, Some(&old.output_path));
                old.tool_use_id = keep(shell.tool_use_id, Some(&old.tool_use_id));
            }
            None => self.0.push(Shell {
                shell_id: shell.shell_id.to_owned(),
                command: shell.command.to_owned(),
                output_path: shell.output_path.to_owned(),
                tool_use_id: shell.tool_use_id.to_owned(),
                status: "running",
                started_at: now,
            }),
        }
    }

    pub(crate) fn get(&self, shell_id: &str) -> Option<&Shell> {
        self.0.iter().find(|s| s.shell_id == shell_id)
    }

    /// TS `setStatus`: false for a shell it does not know.
    pub(crate) fn set_status(&mut self, shell_id: &str, status: &'static str) -> bool {
        match self.0.iter_mut().find(|s| s.shell_id == shell_id) {
            Some(s) => {
                s.status = status;
                true
            }
            None => false,
        }
    }

    /// TS `markAllStopped`, when the CLI that ran them is gone. Whether any shell changed.
    pub(crate) fn mark_all_stopped(&mut self) -> bool {
        let mut changed = false;
        for s in &mut self.0 {
            if s.status != "stopped" {
                s.status = "stopped";
                changed = true;
            }
        }
        changed
    }

    /// A shell not yet stopped: background work a suggestion must not talk over (TS `hasBackgroundWork`).
    pub(crate) fn any_live(&self) -> bool {
        self.0.iter().any(|s| s.status != "stopped")
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// TS `list`, as the browser reads it (`BackgroundShell`).
    pub(crate) fn list(&self) -> Vec<Value> {
        self.0
            .iter()
            .map(|s| {
                json!({"status": s.status, "startedAt": s.started_at, "shellId": s.shell_id, "command": s.command,
                       "outputPath": s.output_path, "toolUseId": s.tool_use_id})
            })
            .collect()
    }
}

/// The frame TS's `broadcastBackgroundRegistry` sends a chat's sockets, and its `ready` / `resync` replays.
pub(crate) fn frame(session_id: &str, shells: &Shells) -> Value {
    json!({"type": "background_registry", "sessionId": session_id, "shells": shells.list()})
}

/// The shell a `KillShell` call names (TS: `task_id ?? shell_id ?? shellId`, as a string).
pub(crate) fn killed_shell_id(input: &Value) -> String {
    let named = ["task_id", "shell_id", "shellId"].iter().map(|k| &input[*k]).find(|v| !v.is_null());
    match named {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

/// The id a resolved `.output` path registers its shell under: its file name without `.output`.
pub(crate) fn shell_id_of(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".output").unwrap_or(name).to_owned()
}

/// TS `escapeForPgrep` over the first 80 UTF-16 units of the command (`commandSubstring.slice(0, 80)`).
fn pgrep_pattern(command: &str) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in command.chars() {
        units += c.len_utf16();
        if units > 80 {
            break;
        }
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A path the SDK's per-tool output file can have (TS: `/tasks/` in it and `.output` at its end).
fn is_task_output(path: &str) -> bool {
    path.contains("/tasks/") && path.ends_with(".output")
}

/// macOS: the `.output` file in an `lsof -p` listing (TS: `\s(\/\S+\/tasks\/\S+\.output)\s*$` on each line).
fn lsof_output_file(text: &str) -> Option<String> {
    text.split('\n').find_map(|line| {
        // The last field, after whitespace, with no whitespace in it.
        let (_, path) = line.trim_end().rsplit_once(char::is_whitespace)?;
        let body = path.strip_prefix('/')?.strip_suffix(".output")?;
        // `\S+\/tasks\/\S+` inside: some `/tasks/` with at least one character on each side.
        body.match_indices("/tasks/")
            .any(|(at, sep)| at > 0 && at + sep.len() < body.len())
            .then(|| path.to_owned())
    })
}

/// TS `cwdToClaudeSlug`: the CLI's temp folder name for a project (`C:\Users\PC\ppm` → `C--Users-PC-ppm`).
#[cfg_attr(not(windows), allow(dead_code))]
fn claude_slug(cwd: &str) -> String {
    cwd.chars().map(|c| if matches!(c, ':' | '\\' | '/') { '-' } else { c }).collect()
}

/// Windows (TS `findWindowsOutputFile`): the newest `<base>/Temp/claude/<slug>/*/tasks/*.output` born after `since_ms`,
/// with a second of grace.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_output_file(local_app_data: &std::path::Path, project: &str, since_ms: i64) -> Option<String> {
    let base = local_app_data.join("Temp").join("claude").join(claude_slug(project));
    let mut best: Option<(String, i64)> = None;
    for session_dir in std::fs::read_dir(&base).ok()?.flatten() {
        let Ok(files) = std::fs::read_dir(session_dir.path().join("tasks")) else { continue };
        for f in files.flatten() {
            let p = f.path();
            if !p.to_string_lossy().ends_with(".output") {
                continue;
            }
            let Some(born) = f.metadata().ok().and_then(|m| m.created().ok()) else { continue };
            let Ok(born) = born.duration_since(std::time::UNIX_EPOCH) else { continue };
            let born = born.as_millis() as i64;
            if born < since_ms - 1000 {
                continue;
            }
            if best.as_ref().is_none_or(|(_, b)| born > *b) {
                best = Some((p.to_string_lossy().into_owned(), born));
            }
        }
    }
    best.map(|(p, _)| p)
}

/// The newest process of this user whose command line matches the command (TS `findBashPid`: `pgrep -fn -u <uid>`).
#[cfg(unix)]
async fn find_bash_pid(command: &str) -> Option<u32> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let out = tokio::process::Command::new("pgrep")
        .args(["-fn", "-u", &uid, &pgrep_pattern(command)])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// The output file a process writes its stdout to (TS `resolveOutputFile`).
#[cfg(unix)]
async fn output_file_of(pid: u32) -> Option<String> {
    if cfg!(target_os = "linux") {
        let target = std::fs::read_link(format!("/proc/{pid}/fd/1")).ok()?;
        let target = target.to_string_lossy().into_owned();
        return is_task_output(&target).then_some(target);
    }
    if cfg!(target_os = "macos") {
        let out = tokio::process::Command::new("lsof")
            .args(["-p", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .await
            .ok()?;
        return lsof_output_file(&String::from_utf8_lossy(&out.stdout));
    }
    None
}

/// Finds the `.output` file of a command the CLI just started (TS `startSpy`): on Linux and macOS the newest matching
/// process's stdout (three tries 100 ms apart for the process), on Windows the project's task folders (five tries, thirty
/// for a background command, which can create its file late). `None` when it cannot be found.
pub(crate) async fn find_output_file(command: &str, project: &str, background: bool) -> Option<String> {
    #[cfg(windows)]
    {
        let since = jiff::Timestamp::now().as_millisecond();
        let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
        if project.is_empty() {
            return None;
        }
        let attempts = if background { 30 } else { 5 };
        for attempt in 0..attempts {
            if let Some(p) = windows_output_file(std::path::Path::new(&base), project, since) {
                return Some(p);
            }
            if attempt + 1 < attempts {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        None
    }
    #[cfg(unix)]
    {
        let _ = (project, background);
        let mut pid = None;
        for _ in 0..3 {
            pid = find_bash_pid(command).await;
            if pid.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        output_file_of(pid?).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new<'a>(id: &'a str, command: &'a str, path: &'a str, tool: &'a str) -> NewShell<'a> {
        NewShell { shell_id: id, command, output_path: path, tool_use_id: tool }
    }

    #[test]
    fn registering_again_keeps_what_the_new_record_leaves_empty_and_the_first_place() {
        let mut shells = Shells::default();
        shells.register(new("a", "sleep 1", "/t/tasks/a.output", "tu1"), 10);
        shells.register(new("b", "", "/t/tasks/b.output", ""), 20);
        shells.register(new("a", "", "/t/tasks/a2.output", ""), 30);
        assert!(shells.set_status("a", "stopping"));
        assert!(!shells.set_status("zz", "stopped"));
        assert_eq!(
            shells.list(),
            vec![
                json!({"status": "stopping", "startedAt": 10, "shellId": "a", "command": "sleep 1", "outputPath": "/t/tasks/a2.output", "toolUseId": "tu1"}),
                json!({"status": "running", "startedAt": 20, "shellId": "b", "command": "", "outputPath": "/t/tasks/b.output", "toolUseId": ""}),
            ]
        );
        assert!(shells.mark_all_stopped());
        assert!(!shells.mark_all_stopped(), "nothing left to stop");
        assert!(shells.list().iter().all(|s| s["status"] == "stopped"));
        assert_eq!(frame("s1", &Shells::default()), json!({"type": "background_registry", "sessionId": "s1", "shells": []}));
    }

    #[test]
    fn kill_shell_names_its_shell_like_ts() {
        assert_eq!(killed_shell_id(&json!({"task_id": "t1", "shell_id": "s1"})), "t1");
        assert_eq!(killed_shell_id(&json!({"shell_id": "s1", "shellId": "x"})), "s1");
        assert_eq!(killed_shell_id(&json!({"shellId": "x"})), "x");
        assert_eq!(killed_shell_id(&json!({"task_id": 7})), "7");
        assert_eq!(killed_shell_id(&json!({})), "");
        assert_eq!(killed_shell_id(&json!(null)), "");
    }

    #[test]
    fn a_resolved_path_names_its_shell() {
        assert_eq!(shell_id_of("/tmp/claude-1000/p/s/tasks/bx1.output"), "bx1");
        assert_eq!(shell_id_of(r"C:\Users\PC\AppData\Local\Temp\claude\C--x\s\tasks\bx2.output"), "bx2");
    }

    #[test]
    fn the_pgrep_pattern_escapes_regex_and_keeps_80_utf16_units() {
        assert_eq!(pgrep_pattern("a.b*c+d?e^f$g{h}i(j)k|l[m]n\\o"), r"a\.b\*c\+d\?e\^f\$g\{h\}i\(j\)k\|l\[m\]n\\o");
        assert_eq!(pgrep_pattern(&"x".repeat(100)), "x".repeat(80));
        // A pair of surrogates counts two units, as JavaScript slices.
        assert_eq!(pgrep_pattern(&format!("{}😀", "x".repeat(79))), "x".repeat(79));
        assert_eq!(pgrep_pattern(&format!("{}😀y", "x".repeat(78))), format!("{}😀", "x".repeat(78)));
    }

    #[test]
    fn only_a_task_output_file_is_taken() {
        assert!(is_task_output("/tmp/claude-1000/-p/s/tasks/b1.output"));
        assert!(!is_task_output("/dev/pts/3"));
        assert!(!is_task_output("/tmp/tasks/b1.log"));
        let lsof = "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\n\
                    bash 42 me cwd DIR 1,4 640 2 /Users/me/p\n\
                    bash 42 me 1w REG 1,4 0 9 /private/tmp/claude-501/-Users-me-p/s/tasks/b7.output  \n";
        assert_eq!(lsof_output_file(lsof).as_deref(), Some("/private/tmp/claude-501/-Users-me-p/s/tasks/b7.output"));
        assert_eq!(lsof_output_file("bash 1 me 1w REG /tasks/.output\nx /a/tasks/b.log\n"), None);
        assert_eq!(lsof_output_file("/a/tasks/b.output"), None, "a path with nothing before it is no lsof line");
    }

    #[test]
    fn windows_takes_the_newest_output_born_since_the_call() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(claude_slug(r"C:\Users\PC\ppm"), "C--Users-PC-ppm");
        let project = r"C:\Users\PC\ppm";
        let tasks = dir.path().join("Temp").join("claude").join("C--Users-PC-ppm").join("sess").join("tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        std::fs::write(tasks.join("old.output"), "").unwrap();
        std::fs::write(tasks.join("note.txt"), "").unwrap();
        let since = jiff::Timestamp::now().as_millisecond();
        assert_eq!(windows_output_file(dir.path(), project, since + 5_000), None, "nothing born after the call");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(tasks.join("new.output"), "").unwrap();
        let found = windows_output_file(dir.path(), project, since).unwrap();
        assert!(found.ends_with("new.output"), "{found}");
        assert_eq!(windows_output_file(dir.path(), r"D:\other", since), None);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_finds_a_running_commands_output_through_its_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = dir.path().join("tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        let out = tasks.join("bspy1.output");
        let marker = format!("bg-shells-test-{}", uuid::Uuid::new_v4());
        let command = format!("echo {marker}; sleep 30; echo end");
        let mut child = std::process::Command::new("bash")
            .args(["-c", &command])
            .stdout(std::fs::File::create(&out).unwrap())
            .spawn()
            .unwrap();
        let found = find_output_file(&command, "", false).await;
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(found.as_deref(), Some(out.to_string_lossy().as_ref()));
        assert_eq!(find_output_file(&format!("no such command {marker}"), "", true).await, None);
    }
}
