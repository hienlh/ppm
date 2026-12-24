//! Child processes that never open a console window on Windows.
//!
//! A console program started by a process with no console of its own gets a new console window.
//! The supervisor and the edge run detached (no console), so every `netstat`, `schtasks`,
//! `powershell` or `tar` they started opened one, and on a machine whose default terminal is
//! Windows Terminal each of those became a Windows Terminal window or tab. `CREATE_NO_WINDOW`
//! gives the child a console nobody sees instead. Off Windows both constructors are plain
//! `Command::new`.
//!
//! The server needs none of this: the supervisor starts it with a hidden console, which its
//! children inherit. Code that runs inside the supervisor or the edge (every file under
//! `supervisor/`, plus [`CONSOLE_LESS_FILES`]) must build every command here; the test at the
//! bottom of this file fails on a bare `Command::new` there.

use std::ffi::OsStr;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Files outside `supervisor/` whose spawns run inside the supervisor process.
#[cfg(test)]
const CONSOLE_LESS_FILES: &[&str] = &["network/cloudflared.rs"];

/// A `std::process::Command` that opens no window on Windows.
pub(crate) fn command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Makes a command built elsewhere (a `tokio` command's `as_std_mut()`, one handed in) open no window on Windows.
pub(crate) fn hide(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// A `tokio::process::Command` that opens no window on Windows.
pub(crate) fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// The part of a source file that is not its `#[cfg(test)] mod …` block: tests may start
    /// whatever they like, the supervisor may not.
    fn non_test_part(src: &str) -> &str {
        let mut offset = 0;
        let mut lines = src.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            if line.trim() == "#[cfg(test)]"
                && lines.peek().is_some_and(|next| {
                    // `mod tests`, or one other files reach (`pub(crate) mod tests` in `process_lock.rs`).
                    let next = next.trim_start();
                    let next = next.strip_prefix("pub(crate) ").or_else(|| next.strip_prefix("pub ")).unwrap_or(next);
                    next.starts_with("mod ")
                })
            {
                return &src[..offset];
            }
            offset += line.len();
        }
        src
    }

    /// `file:line` of every bare `Command::new(` (any alias: `StdCommand::new(` too) outside tests.
    fn bare_spawns(rel: &str, src: &str) -> Vec<String> {
        non_test_part(src)
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim_start().starts_with("//") && l.contains("Command::new("))
            .map(|(i, _)| format!("{rel}:{}", i + 1))
            .collect()
    }

    fn console_less_sources() -> Vec<(String, String)> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<PathBuf> = std::fs::read_dir(src.join("supervisor"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .collect();
        files.extend(CONSOLE_LESS_FILES.iter().map(|f| src.join(f)));
        files.sort();
        files
            .into_iter()
            .map(|p| {
                let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                (rel, std::fs::read_to_string(&p).unwrap())
            })
            .collect()
    }

    #[test]
    fn console_less_code_never_spawns_a_bare_command() {
        let files = console_less_sources();
        assert!(files.iter().any(|(rel, _)| rel == "supervisor/mod.rs"), "scan found no supervisor sources");
        let offenders: Vec<String> =
            files.iter().flat_map(|(rel, src)| bare_spawns(rel, src)).collect();
        assert!(
            offenders.is_empty(),
            "these run inside the supervisor, which has no console: a bare Command::new opens a \
             console window on Windows. Use crate::hidden_spawn::command / tokio_command:\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    fn the_scan_sees_spawns_outside_tests_and_ignores_tests_and_comments() {
        let src = "fn a() {\n    let _ = std::process::Command::new(\"netstat\");\n}\n\
                   // Command::new(\"in a comment\")\n\
                   fn b() { let _ = StdCommand::new(\"x\"); }\n\
                   #[cfg(test)]\nmod tests {\n    fn t() { let _ = Command::new(\"sh\"); }\n}\n";
        assert_eq!(bare_spawns("f.rs", src), vec!["f.rs:2".to_owned(), "f.rs:5".to_owned()]);
        let inline = "fn c() {\n    #[cfg(test)]\n    if true {}\n    let _ = Command::new(\"y\");\n}\n";
        assert_eq!(bare_spawns("g.rs", inline), vec!["g.rs:4".to_owned()]);
    }

    #[tokio::test]
    async fn constructors_run_the_program() {
        #[cfg(windows)]
        let (prog, args) = ("cmd", ["/c", "echo hidden"]);
        #[cfg(not(windows))]
        let (prog, args) = ("sh", ["-c", "echo hidden"]);
        let out = command(prog).args(args).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("hidden"));
        let out = tokio_command(prog).args(args).output().await.unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("hidden"));
    }
}
