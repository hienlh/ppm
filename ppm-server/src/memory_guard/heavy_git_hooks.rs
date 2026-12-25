//! `git commit` (and the other commands that run commit hooks, and `git push`) is a heavy job when the repository's
//! hooks run one: a husky `pre-commit` running `npx tsc --noEmit` over ~1960 files paged the whole of HIEN-PC
//! (2/10/2026), and on 24/12/2026 a commit's type check ran beside two others while no gate counted it.
//!
//! The hooks are read where git runs them: `git rev-parse --git-path hooks` (which follows `core.hooksPath` and
//! worktrees), falling back to `.git/hooks`. A hook file is read as one of:
//! - husky (the hooks folder is `.husky/_` or `.husky`): the user's script `.husky/<hook>`, or a husky 4
//!   `package.json` `husky.hooks.<hook>`; off with `HUSKY=0` or `HUSKY_SKIP_HOOKS=1`;
//! - lefthook (the hook mentions lefthook): the `run:` commands and scripts of that hook in `lefthook.yml` and its
//!   variants; off with `LEFTHOOK=0`;
//! - the pre-commit framework (`.pre-commit-config.yaml` `entry:` commands);
//! - any other script, line by line.
//!
//! A `lint-staged` line reads the lint-staged config (`package.json`, `.lintstagedrc*`, `lint-staged.config.*`).
//! `--no-verify` (`-n` for commit) leaves out the hooks it skips.

use super::heavy_gate::{command_hit, heavier_hit, Hit, Probe};
use serde_json::Value as Json;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How much of a hook script or config file is read.
const MAX_HOOK_BYTES: usize = 64 * 1024;
/// How long `git rev-parse` may take before the plain `.git/hooks` is read instead.
const GIT_TIMEOUT: Duration = Duration::from_secs(3);

struct Hooks {
    /// Hooks `--no-verify` skips.
    verified: &'static [&'static str],
    /// Hooks that run anyway.
    always: &'static [&'static str],
}

/// The hooks a git subcommand runs.
fn hooks_of(sub: &str) -> Option<Hooks> {
    Some(match sub {
        "commit" => Hooks { verified: &["pre-commit", "commit-msg"], always: &["prepare-commit-msg", "post-commit"] },
        "merge" => Hooks { verified: &["pre-merge-commit", "commit-msg"], always: &["prepare-commit-msg", "post-merge"] },
        // A pick, revert or rebase that has to stop commits through `git commit`, hooks and all.
        "cherry-pick" | "revert" => Hooks { verified: &[], always: &["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit"] },
        "rebase" => Hooks { verified: &["pre-rebase"], always: &["pre-commit", "commit-msg", "post-commit", "post-rewrite"] },
        "am" => Hooks { verified: &["applypatch-msg", "pre-applypatch"], always: &["post-applypatch", "post-commit"] },
        "push" => Hooks { verified: &["pre-push"], always: &[] },
        _ => return None,
    })
}

/// Whether the subcommand's words skip the verified hooks.
fn skips_verify(sub: &str, args: &[String]) -> bool {
    args.iter().take_while(|a| a.as_str() != "--").any(|a| {
        a == "--no-verify"
            || (sub == "commit"
                && a.len() > 1
                && a.starts_with('-')
                && !a.starts_with("--")
                && a[1..].chars().all(|c| c.is_ascii_alphabetic())
                && a[1..].split('m').next().is_some_and(|before_m| before_m.contains('n')))
    })
}

fn truthy(v: Option<&str>) -> bool {
    v.is_some_and(|v| !matches!(v.trim_matches(['"', '\'']), "" | "0" | "false"))
}

fn off(v: Option<&str>) -> bool {
    v.is_some_and(|v| matches!(v.trim_matches(['"', '\'']), "0" | "false"))
}

/// The heavy job a `git …` command's hooks start, if the folder it runs in is known.
pub(crate) fn git_hook_hit(rest: &[String], probe: &Probe) -> Option<Hit> {
    if probe.depth > 0 {
        return None;
    }
    let mut dir = probe.cwd.clone()?;
    let mut hooks_override: Option<String> = None;
    let mut i = 0;
    while let Some(a) = rest.get(i) {
        match a.as_str() {
            "-C" => {
                dir = dir.join(rest.get(i + 1)?);
                i += 2;
            }
            "-c" => {
                if let Some((k, v)) = rest.get(i + 1).and_then(|kv| kv.split_once('=')) {
                    if k.eq_ignore_ascii_case("core.hooksPath") {
                        hooks_override = Some(v.to_owned());
                    }
                }
                i += 2;
            }
            "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" => i += 2,
            _ if a.starts_with('-') => i += 1,
            _ => break,
        }
    }
    let sub = rest.get(i)?.as_str();
    let hooks = hooks_of(sub)?;
    let args = &rest[i + 1..];
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return None;
    }
    let mut names: Vec<&str> = hooks.always.to_vec();
    if !skips_verify(sub, args) {
        names.extend_from_slice(hooks.verified);
    }
    let (top, hooks_dir) = locate(&dir, hooks_override.as_deref())?;
    let mut found = None;
    for name in names {
        if let Some(h) = hook_hit(&top, &hooks_dir, name, probe) {
            let label = format!("git {sub} → {name} hook ({})", h.label);
            found = heavier_hit(found, Some(Hit { kind: h.kind, label }));
        }
    }
    found
}

/// The repository's top folder and its hooks folder, as git sees them from `dir`.
fn locate(dir: &Path, hooks_override: Option<&str>) -> Option<(PathBuf, PathBuf)> {
    if !dir.is_dir() {
        return None;
    }
    let (top, hooks) = match rev_parse(dir) {
        Some(found) => found,
        None => {
            // No git to ask: the nearest plain `.git` folder.
            let top = dir.ancestors().find(|d| d.join(".git").is_dir())?.to_path_buf();
            let hooks = top.join(".git").join("hooks");
            (top, hooks)
        }
    };
    let hooks = match hooks_override {
        Some(p) if p.is_empty() || p == "/dev/null" || p.eq_ignore_ascii_case("nul") => return None,
        Some(p) => top.join(p),
        None => hooks,
    };
    Some((top, hooks))
}

/// `git rev-parse --show-toplevel --git-path hooks` in `dir`, with a timeout and no window.
fn rev_parse(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "--show-toplevel", "--git-path", "hooks"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if started.elapsed() > GIT_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    let top = PathBuf::from(lines.next()?);
    let hooks = PathBuf::from(lines.next()?);
    // A relative path is the cwd's, except a relative `core.hooksPath`, which git takes from the top folder.
    let hooks = if hooks.is_absolute() {
        hooks
    } else if dir.join(&hooks).is_dir() {
        dir.join(hooks)
    } else {
        top.join(hooks)
    };
    Some((top, hooks))
}

/// The first `MAX_HOOK_BYTES` of a regular file (a FIFO or device named like a hook is never opened for reading).
fn read_capped(path: &Path) -> Option<String> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(std::fs::File::open(path).ok()?, MAX_HOOK_BYTES as u64), &mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn is_husky_dir(hooks_dir: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
    match name(hooks_dir).as_deref() {
        Some(".husky") => true,
        Some("_") => hooks_dir.parent().and_then(name).as_deref() == Some(".husky"),
        _ => false,
    }
}

/// The heavy job one hook starts.
fn hook_hit(top: &Path, hooks_dir: &Path, name: &str, probe: &Probe) -> Option<Hit> {
    let script = read_capped(&hooks_dir.join(name))?;
    if is_husky_dir(hooks_dir) {
        if off(probe.var("HUSKY")) || truthy(probe.var("HUSKY_SKIP_HOOKS")) {
            return None;
        }
        // husky 9 keeps stubs in `.husky/_`; the user's hook is `.husky/<hook>`.
        let user = if hooks_dir.file_name().is_some_and(|n| n == "_") {
            read_capped(&hooks_dir.parent()?.join(name))?
        } else {
            script
        };
        return lines_hit(&user, top, probe);
    }
    let lower = script.to_ascii_lowercase();
    if lower.contains("lefthook") {
        if off(probe.var("LEFTHOOK")) {
            return None;
        }
        return lefthook_hit(top, name, probe);
    }
    if lower.contains("husky") {
        // husky 4: `package.json` → `husky.hooks.<hook>`.
        if off(probe.var("HUSKY")) || truthy(probe.var("HUSKY_SKIP_HOOKS")) {
            return None;
        }
        let pkg: Json = serde_json::from_str(&read_capped(&top.join("package.json"))?).ok()?;
        return lines_hit(pkg["husky"]["hooks"][name].as_str()?, top, probe);
    }
    if lower.contains("pre-commit-config") || lower.contains("pre_commit") {
        return pre_commit_framework_hit(top, probe);
    }
    lines_hit(&script, top, probe)
}

/// Shell words that open a line of control flow, left off so the command after them is read.
fn strip_keywords(line: &str) -> &str {
    let mut line = line.trim();
    loop {
        let next = ["if ", "then ", "else ", "elif ", "do ", "while ", "until ", "! ", "{ ", "time "]
            .iter()
            .find_map(|k| line.strip_prefix(k));
        match next {
            Some(rest) => line = rest.trim_start(),
            None => return line,
        }
    }
}

/// The heaviest job the lines of a hook script start, read as commands run in the repository's top folder.
fn lines_hit(script: &str, top: &Path, probe: &Probe) -> Option<Hit> {
    let mut found = None;
    for raw in script.lines() {
        let line = strip_keywords(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let one = if line.contains("lint-staged") {
            lint_staged_hit(top, probe)
        } else {
            command_hit(line, &mut hook_probe(top, probe))
        };
        found = heavier_hit(found, one);
    }
    found
}

fn hook_probe(top: &Path, probe: &Probe) -> Probe {
    Probe { cwd: Some(top.to_path_buf()), env: probe.env.clone(), depth: probe.depth + 1 }
}

fn yaml_file(path: &Path) -> Option<serde_yaml_ng::Value> {
    serde_yaml_ng::from_str(&read_capped(path)?).ok()
}

/// Every string under `key` anywhere below `v`.
fn collect_key(v: &serde_yaml_ng::Value, key: &str, out: &mut Vec<String>) {
    match v {
        serde_yaml_ng::Value::Mapping(m) => {
            for (k, val) in m {
                if k.as_str() == Some(key) {
                    if let Some(s) = val.as_str() {
                        out.push(s.to_owned());
                    }
                }
                collect_key(val, key, out);
            }
        }
        serde_yaml_ng::Value::Sequence(items) => items.iter().for_each(|i| collect_key(i, key, out)),
        _ => {}
    }
}

const LEFTHOOK_FILES: &[&str] = &[
    "lefthook.yml", "lefthook.yaml", ".lefthook.yml", ".lefthook.yaml", "lefthook-local.yml", "lefthook-local.yaml",
    ".lefthook-local.yml", ".lefthook-local.yaml", ".config/lefthook.yml", ".config/lefthook.yaml",
];

/// The `run:` commands and the scripts of one lefthook hook.
fn lefthook_hit(top: &Path, name: &str, probe: &Probe) -> Option<Hit> {
    let mut found = None;
    for file in LEFTHOOK_FILES {
        let Some(config) = yaml_file(&top.join(file)) else {
            continue;
        };
        let Some(hook) = config.get(name) else {
            continue;
        };
        let mut runs = Vec::new();
        collect_key(hook, "run", &mut runs);
        for run in runs {
            found = heavier_hit(found, lines_hit(&run, top, probe));
        }
        if let Some(scripts) = hook.get("scripts").and_then(|s| s.as_mapping()) {
            for script in scripts.keys().filter_map(|k| k.as_str()) {
                if let Some(text) = read_capped(&top.join(".lefthook").join(name).join(script)) {
                    found = heavier_hit(found, lines_hit(&text, top, probe));
                }
            }
        }
    }
    found
}

/// The pre-commit framework's local `entry:` commands.
fn pre_commit_framework_hit(top: &Path, probe: &Probe) -> Option<Hit> {
    let config = yaml_file(&top.join(".pre-commit-config.yaml"))?;
    let mut entries = Vec::new();
    collect_key(&config, "entry", &mut entries);
    entries.iter().fold(None, |found, e| heavier_hit(found, command_hit(e, &mut hook_probe(top, probe))))
}

fn lint_staged_commands_of(v: &Json, out: &mut Vec<String>) {
    match v {
        Json::String(s) => out.push(s.clone()),
        Json::Array(items) => items.iter().for_each(|i| lint_staged_commands_of(i, out)),
        Json::Object(m) => m.values().for_each(|i| lint_staged_commands_of(i, out)),
        _ => {}
    }
}

fn js_string_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r#"["'`]([^"'`\n]{2,300})["'`]"#).expect("js_string_re"))
}

/// The commands lint-staged runs, from whichever config it would read.
fn lint_staged_hit(top: &Path, probe: &Probe) -> Option<Hit> {
    let mut commands = Vec::new();
    if let Some(pkg) = read_capped(&top.join("package.json")).and_then(|t| serde_json::from_str::<Json>(&t).ok()) {
        lint_staged_commands_of(&pkg["lint-staged"], &mut commands);
    }
    for file in [".lintstagedrc", ".lintstagedrc.json", ".lintstagedrc.yaml", ".lintstagedrc.yml"] {
        if let Some(v) = yaml_file(&top.join(file)).and_then(|y| serde_json::to_value(y).ok()) {
            lint_staged_commands_of(&v, &mut commands);
        }
    }
    for file in [
        ".lintstagedrc.js", ".lintstagedrc.cjs", ".lintstagedrc.mjs", "lint-staged.config.js", "lint-staged.config.cjs",
        "lint-staged.config.mjs",
    ] {
        // A JS config: its string literals are read as commands (globs among them are not heavy).
        if let Some(text) = read_capped(&top.join(file)) {
            commands.extend(js_string_re().captures_iter(&text).map(|c| c[1].to_owned()));
        }
    }
    commands
        .iter()
        .fold(None, |found, c| heavier_hit(found, command_hit(c, &mut hook_probe(top, probe))))
        .map(|h| Hit { kind: h.kind, label: format!("lint-staged: {}", h.label) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_guard::heavy_gate::{heavy_job_for, is_heavy_command};
    use crate::memory_guard::heavy_kind::HeavyKind;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").args(args).current_dir(dir).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(ok.success(), "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        dir
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn kind(cmd: &str, dir: &Path) -> Option<HeavyKind> {
        heavy_job_for(cmd, Some(dir)).map(|j| j.kind)
    }

    #[test]
    fn a_commit_in_a_repo_without_heavy_hooks_stays_light() {
        let dir = repo();
        assert_eq!(kind(r#"git commit -m "node --max-old-space-size=4096 node_modules/typescript/bin/tsc""#, dir.path()), None);
        write(dir.path().join(".git/hooks/pre-commit"), "#!/bin/sh\necho checking\ngit diff --cached --check\n");
        assert_eq!(kind("git commit -m x", dir.path()), None);
        assert_eq!(kind("git status", dir.path()), None);
    }

    #[test]
    fn a_plain_hook_that_runs_tests_makes_commit_and_push_heavy() {
        let dir = repo();
        write(dir.path().join(".git/hooks/pre-commit"), "#!/bin/sh\nset -e\nif npm run typecheck; then\n  echo ok\nfi\n");
        write(dir.path().join(".git/hooks/pre-push"), "#!/bin/sh\nbun test tests/unit\n");
        let job = heavy_job_for("git commit -am 'fix'", Some(dir.path())).expect("heavy");
        assert_eq!(job.kind, HeavyKind::ScriptGoal);
        assert_eq!(job.label, "git commit → pre-commit hook (package script)");
        assert_eq!(kind("git push origin HEAD", dir.path()), Some(HeavyKind::BunTest));
        assert_eq!(kind("git cherry-pick --continue", dir.path()), Some(HeavyKind::ScriptGoal));
        assert_eq!(kind("git commit --no-verify -m x", dir.path()), None, "--no-verify skips pre-commit");
        assert_eq!(kind("git commit -nm x", dir.path()), None, "-n is --no-verify for commit");
        assert_eq!(kind("git push --no-verify", dir.path()), None);
        assert!(!is_heavy_command("git commit -m x"), "the words alone never read the disk");
    }

    #[test]
    fn husky_hooks_are_read_from_the_users_script_and_husky_0_switches_them_off() {
        let dir = repo();
        git(dir.path(), &["config", "core.hooksPath", ".husky/_"]);
        write(dir.path().join(".husky/_/pre-commit"), "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"\n");
        write(dir.path().join(".husky/_/h"), "#!/usr/bin/env sh\n# husky runner\n");
        write(dir.path().join(".husky/pre-commit"), "npx tsc --noEmit\n");
        let job = heavy_job_for("git commit -m wip", Some(dir.path())).expect("heavy");
        assert_eq!(job.kind, HeavyKind::TypeCheck);
        assert_eq!(job.estimate_gb, 3.0);
        assert_eq!(kind("HUSKY=0 git commit -m wip", dir.path()), None);
        assert_eq!(kind("$env:HUSKY='0'; git commit -m wip", dir.path()), None, "set earlier on the line");
        assert_eq!(kind("$env:HUSKY = 0; git commit -m wip", dir.path()), None);
        // From a sub-folder, through `cd`, and with `git -C`.
        std::fs::create_dir_all(dir.path().join("src/app")).unwrap();
        assert_eq!(kind("git commit -m x", &dir.path().join("src/app")), Some(HeavyKind::TypeCheck));
        assert_eq!(kind("cd src && git commit -m x", dir.path()), Some(HeavyKind::TypeCheck));
        let outside = tempfile::tempdir().unwrap();
        let line = format!("git -C {} commit -m x", dir.path().display());
        assert_eq!(kind(&line, outside.path()), Some(HeavyKind::TypeCheck));
        assert_eq!(kind("git -c core.hooksPath=/dev/null commit -m x", dir.path()), None);
    }

    #[test]
    fn lint_staged_in_a_hook_reads_its_config() {
        let dir = repo();
        write(dir.path().join(".git/hooks/pre-commit"), "#!/bin/sh\nnpx lint-staged\n");
        write(dir.path().join("package.json"), r#"{"lint-staged":{"*.ts":["eslint --fix","prettier --write"]}}"#);
        assert_eq!(kind("git commit -m x", dir.path()), None, "eslint and prettier are not heavy");
        write(dir.path().join("package.json"), r#"{"lint-staged":{"*.ts":["eslint --fix","vitest related --run"]}}"#);
        let job = heavy_job_for("git commit -m x", Some(dir.path())).expect("heavy");
        assert_eq!(job.kind, HeavyKind::TestRunner);
        assert_eq!(job.label, "git commit → pre-commit hook (lint-staged: test runner)");
        write(dir.path().join("package.json"), "{}");
        write(dir.path().join("lint-staged.config.js"), "module.exports = { '*.ts': () => 'tsc --noEmit -p .' };\n");
        assert_eq!(kind("git commit -m x", dir.path()), Some(HeavyKind::TypeCheck));
    }

    #[test]
    fn lefthook_runs_and_scripts_are_read_and_lefthook_0_switches_them_off() {
        let dir = repo();
        write(dir.path().join(".git/hooks/pre-commit"), "#!/bin/sh\n# lefthook generated\ncall_lefthook run \"pre-commit\" \"$@\"\n");
        write(
            dir.path().join("lefthook.yml"),
            "pre-commit:\n  parallel: true\n  commands:\n    lint:\n      run: npx eslint {staged_files}\n    types:\n      run: pnpm exec tsc --noEmit\n",
        );
        assert_eq!(kind("git commit -m x", dir.path()), Some(HeavyKind::TypeCheck));
        assert_eq!(kind("LEFTHOOK=0 git commit -m x", dir.path()), None);
        write(dir.path().join("lefthook.yml"), "pre-commit:\n  scripts:\n    \"check.sh\":\n      runner: bash\n");
        write(dir.path().join(".lefthook/pre-commit/check.sh"), "#!/bin/bash\nnpx jest --ci\n");
        assert_eq!(kind("git commit -m x", dir.path()), Some(HeavyKind::TestRunner));
    }

    #[test]
    fn the_pre_commit_framework_reads_local_entries() {
        let dir = repo();
        write(dir.path().join(".git/hooks/pre-commit"), "#!/usr/bin/env bash\n# File generated by pre-commit\nINSTALL_PYTHON=/usr/bin/python3\nexec \"$INSTALL_PYTHON\" -mpre_commit hook-impl\n");
        write(
            dir.path().join(".pre-commit-config.yaml"),
            "repos:\n  - repo: local\n    hooks:\n      - id: tests\n        name: tests\n        entry: python -m pytest -q\n        language: system\n",
        );
        assert_eq!(kind("git commit -m x", dir.path()), Some(HeavyKind::Pytest));
    }

    #[test]
    fn outside_a_repository_and_for_other_subcommands_git_is_light() {
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(kind("git commit -m x", plain.path()), None);
        let dir = repo();
        write(dir.path().join(".git/hooks/pre-commit"), "npx tsc\n");
        for c in ["git status", "git log --oneline", "git add -A", "git diff", "git commit --help"] {
            assert_eq!(kind(c, dir.path()), None, "{c}");
        }
    }
}
