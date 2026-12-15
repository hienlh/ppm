//! Where a night's call may reach at *Off* and *Manager decides* (review H3): its own worktree, the toolchains and
//! system folders it reads, and scratch space. The dangerous list judges *what* a command does; this judges *where*,
//! because a command the list lets through (`cp`, `tee`, `sed -i`, a redirect) is just as able to rewrite
//! `~/.bashrc`, the main checkout, or the repository's own config and hooks, which every later git call runs.
//!
//! Refused: `cd`/`pushd` out of the worktree; any word or redirect target that names a path elsewhere (absolute,
//! `~`, `..`, `$HOME`, `--opt=/path`, `NAME=/path`), unless it lies under [`SYSTEM_PREFIXES`] or [`HOME_PREFIXES`];
//! anything under the repository's common git dir or the main checkout, wherever they live; the worktree's own `.git`;
//! and `git config` other than reading it. Paths are resolved the way the kernel would: the longest part that exists
//! is canonicalised, so a symlink inside the worktree that points out of it is followed.
//!
//! What this cannot see (a script file that writes elsewhere, a program that picks its own paths) is listed in the
//! design (§7.4); a sandbox for night chats comes later.

use super::danger::CallContext;
use crate::smart_approval::smart_call::SmartCall;
use std::path::{Component, Path, PathBuf};

/// Read-mostly system folders and scratch space a build touches; nothing here is a user's file.
const SYSTEM_PREFIXES: &[&str] =
    &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/opt", "/etc", "/proc", "/sys", "/dev", "/tmp", "/var/tmp", "/nix"];
/// Caches under the home folder that builds read and fill. Not `~/.cargo/bin` or `~/.bun/bin`: they are on `PATH`.
const HOME_PREFIXES: &[&str] =
    &[".cargo/registry", ".cargo/git", ".rustup/toolchains", ".cache", ".bun/install/cache", ".npm/_cacache"];
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh", "fish"];
const WRAPPERS: &[&str] = &["env", "command", "builtin", "exec", "nohup", "time", "nice", "ionice", "sudo", "timeout", "stdbuf"];

/// The worktree and the places relative paths start from, canonicalised once per call.
struct Scope {
    worktree: PathBuf,
    base: PathBuf,
    home: Option<PathBuf>,
    forbidden: Vec<PathBuf>,
}

/// `Some(message)` when the call reaches outside the item's worktree.
pub(crate) fn escape(call: &SmartCall, ctx: &CallContext<'_>) -> Option<String> {
    let worktree = canon(ctx.worktree);
    let base = ctx.cwd.map(canon).filter(|c| c.starts_with(&worktree)).unwrap_or_else(|| worktree.clone());
    let scope = Scope {
        base,
        home: std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| canon(Path::new(&h))),
        forbidden: ctx.forbidden.iter().map(|f| canon(f)).collect(),
        worktree,
    };
    let why = match call {
        SmartCall::Edit { paths, .. } => paths.iter().find_map(|p| scope.edit(p)),
        SmartCall::Shell { command, .. } => scope.shell(command, 0),
        SmartCall::Tool { .. } => None,
    }?;
    Some(format!(
        "Overnight: refused. {why}, outside this item's worktree ({}). Work only inside the worktree: no cd out of it, \
         no paths elsewhere, no changes to git's config. If you need something outside it, write in NOTES.md what and why.",
        ctx.worktree.display()
    ))
}

impl Scope {
    /// A file tool's path: inside the worktree and not its `.git`, nothing else.
    fn edit(&self, path: &str) -> Option<String> {
        if path.contains('$') || path.contains('`') {
            return Some(format!("{path} names a variable"));
        }
        let p = self.expand(path).unwrap_or_else(|| self.base.join(path));
        let real = canon(&p);
        match self.inside(&real) {
            Some(true) => None,
            Some(false) => Some(format!("{path} is the worktree's .git")),
            None => Some(format!("{path} is {}", real.display())),
        }
    }

    fn shell(&self, command: &str, depth: usize) -> Option<String> {
        for cmd in commands(command) {
            for target in &cmd.redirects {
                if target.chars().all(|c| c.is_ascii_digit()) || target == "-" {
                    continue; // `>&2`, `2>&1`, `>&-`
                }
                if let Some(why) = self.word(target, true) {
                    return Some(format!("the redirect to {target} {why}"));
                }
            }
            for w in &cmd.words {
                if let Some(why) = self.word(w, false) {
                    return Some(format!("{w} {why}"));
                }
            }
            let words = program(&cmd.words);
            let prog = words.first().map(|w| w.rsplit('/').next().unwrap_or(w)).unwrap_or("");
            let args = words.get(1..).unwrap_or(&[]);
            match prog {
                "cd" | "pushd" => {
                    let target = args.iter().find(|a| !matches!(a.as_str(), "-L" | "-P" | "-e" | "-@" | "--"));
                    let inside = target.filter(|t| *t != "-").and_then(|t| self.expand(t).or_else(|| Some(self.base.join(t))));
                    if !inside.is_some_and(|p| self.inside(&canon(&p)) == Some(true)) {
                        return Some(format!("{prog} {} leaves the worktree", target.map_or("", String::as_str)));
                    }
                }
                "git" => {
                    if let Some(why) = git_config_write(args) {
                        return Some(why);
                    }
                }
                p if (SHELLS.contains(&p) || p == "eval") && depth < 3 => {
                    let inner = match args.iter().position(|a| matches!(a.as_str(), "-c" | "-lc" | "-ic")) {
                        Some(i) => args.get(i + 1).cloned(),
                        None if p == "eval" => Some(args.join(" ")),
                        None => None,
                    };
                    if let Some(why) = inner.and_then(|c| self.shell(&c, depth + 1)) {
                        return Some(why);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Why one shell word names a path the night may not reach. `redirect`: the word is where output goes, so a
    /// path that does not exist yet still counts.
    fn word(&self, word: &str, redirect: bool) -> Option<String> {
        // `--out=/x`, `GIT_DIR=/x`: the value is the path.
        let value = match word.split_once('=') {
            Some((k, v)) if k.starts_with('-') || is_name(k) => v,
            _ => word,
        };
        if value.is_empty() {
            return None;
        }
        let path = if let Some(p) = self.expand(value) {
            p
        } else if value.contains("$(") || value.contains('`') {
            return (value.contains('/') || value.contains('~')).then(|| "builds a path from a command".to_owned());
        } else if value.starts_with('$') {
            return value.contains('/').then(|| "names a path through a variable".to_owned());
        } else if value.starts_with('~') {
            return Some("names another user's home".to_owned());
        } else if let Some(rest) = value.strip_prefix('/') {
            // `/re/` in awk or a commit message is not a path: count it only when its first folder exists.
            let first = rest.split('/').next().unwrap_or("");
            if !redirect && (first.is_empty() || !Path::new("/").join(first).exists()) {
                return None;
            }
            PathBuf::from(value)
        } else {
            self.base.join(value)
        };
        let real = canon(&path);
        match self.inside(&real) {
            Some(true) => return None,
            Some(false) => return Some("is the worktree's .git".to_owned()),
            None => {}
        }
        if self.forbidden.iter().any(|f| real.starts_with(f)) {
            return Some("is in the project's repository".to_owned());
        }
        let allowed = SYSTEM_PREFIXES.iter().any(|p| real.starts_with(p))
            || self.home.as_ref().is_some_and(|h| HOME_PREFIXES.iter().any(|p| real.starts_with(h.join(p))));
        (!allowed).then(|| format!("is {}", real.display()))
    }

    /// `~`, `~/x`, `$HOME/x`, `$PWD/x` spelled out; `None` for anything else.
    fn expand(&self, value: &str) -> Option<PathBuf> {
        for (var, root) in [("HOME", self.home.as_ref()), ("PWD", Some(&self.base))] {
            for spelled in [format!("${var}"), format!("${{{var}}}")] {
                if let Some(rest) = value.strip_prefix(spelled.as_str()) {
                    if rest.is_empty() || rest.starts_with('/') {
                        let root = root?;
                        return Some(root.join(rest.trim_start_matches('/')));
                    }
                }
            }
        }
        match value {
            "~" => self.home.clone(),
            v => v.strip_prefix("~/").and_then(|rest| self.home.as_ref().map(|h| h.join(rest))),
        }
    }

    /// `Some(true)` inside the worktree, `Some(false)` inside its `.git`, `None` outside it.
    fn inside(&self, real: &Path) -> Option<bool> {
        let rel = real.strip_prefix(&self.worktree).ok()?;
        Some(rel.components().next().is_none_or(|c| c.as_os_str() != ".git"))
    }
}

/// `git config` that writes. Reading (`--get*`, `--list`, `get`, `list`) is fine.
fn git_config_write(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let takes = matches!(args[i].as_str(), "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path");
        i += if takes { 2 } else { 1 };
    }
    if args.get(i).map(String::as_str) != Some("config") {
        return None;
    }
    let rest = args.get(i + 1..).unwrap_or(&[]);
    let reads = rest.iter().any(|a| {
        matches!(a.as_str(), "--list" | "-l" | "get" | "list" | "--get-color" | "--get-colorbool")
            || a.starts_with("--get")
    });
    (!reads).then(|| "git config changes the repository's settings, which the main checkout shares".to_owned())
}

/// The words from the program on: assignments and wrappers (`env X=1`, `timeout 10`, `nice -n 5`) skipped.
fn program(words: &[String]) -> &[String] {
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        let name = w.rsplit('/').next().unwrap_or(w);
        if is_assignment(w) || WRAPPERS.contains(&name) {
            i += 1;
            while i < words.len() && (words[i].starts_with('-') || words[i].chars().all(|c| c.is_ascii_digit() || c == '.')) {
                i += 1;
            }
            continue;
        }
        break;
    }
    &words[i..]
}

fn is_name(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.starts_with(|c: char| c.is_ascii_digit())
}

fn is_assignment(w: &str) -> bool {
    w.split_once('=').is_some_and(|(k, _)| is_name(k))
}

/// `path` with the longest part that exists canonicalised (symlinks followed, `..` applied the way the kernel does)
/// and the rest folded onto it.
fn canon(path: &Path) -> PathBuf {
    let comps: Vec<Component> = path.components().collect();
    for n in (1..=comps.len()).rev() {
        let prefix: PathBuf = comps[..n].iter().collect();
        if let Ok(real) = std::fs::canonicalize(&prefix) {
            return fold(real, &comps[n..]);
        }
    }
    fold(PathBuf::new(), &comps)
}

fn fold(mut out: PathBuf, rest: &[Component]) -> PathBuf {
    for c in rest {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// One simple command: its words, and where its redirects send or read data.
#[derive(Debug, Default, PartialEq)]
struct Cmd {
    words: Vec<String>,
    redirects: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Next {
    Word,
    Redirect,
    Heredoc,
}

#[derive(Default)]
struct Lexer {
    out: Vec<Cmd>,
    cmd: Cmd,
    word: String,
    in_word: bool,
    next: Option<Next>,
    heredocs: Vec<String>,
}

impl Lexer {
    fn end_word(&mut self) {
        if self.in_word {
            let w = std::mem::take(&mut self.word);
            match self.next.take().unwrap_or(Next::Word) {
                Next::Word => self.cmd.words.push(w),
                Next::Redirect => self.cmd.redirects.push(w),
                Next::Heredoc => self.heredocs.push(w.trim_start_matches('-').to_owned()),
            }
        }
        self.in_word = false;
    }
    fn end_cmd(&mut self) {
        self.end_word();
        self.next = None;
        let c = std::mem::take(&mut self.cmd);
        if !c.words.is_empty() || !c.redirects.is_empty() {
            self.out.push(c);
        }
    }
}

/// Splits a bash command into simple commands, keeping redirect targets apart from words and skipping here-doc
/// bodies (they are data, written wherever the redirect says).
fn commands(command: &str) -> Vec<Cmd> {
    let chars: Vec<char> = command.chars().collect();
    let n = chars.len();
    let mut lx = Lexer::default();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < n {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' && q == '"' && i + 1 < n {
                i += 1;
                lx.word.push(chars[i]);
            } else {
                lx.word.push(ch);
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                lx.in_word = true;
            }
            '\\' if i + 1 < n => {
                i += 1;
                lx.word.push(chars[i]);
                lx.in_word = true;
            }
            '>' | '<' => {
                // Digits right before are the descriptor (`2>`), not a word.
                if lx.in_word && lx.word.chars().all(|c| c.is_ascii_digit()) {
                    lx.word.clear();
                    lx.in_word = false;
                } else {
                    lx.end_word();
                }
                if chars.get(i + 1) == Some(&'(') {
                    // `<(cmd)` / `>(cmd)`: a command of its own.
                    lx.end_cmd();
                    i += 2;
                    continue;
                }
                let heredoc = ch == '<' && chars.get(i + 1) == Some(&'<');
                let mut j = i + 1;
                while j < n && matches!(chars[j], '>' | '<' | '|' | '&') {
                    j += 1;
                }
                lx.next = Some(if heredoc { Next::Heredoc } else { Next::Redirect });
                i = j;
                continue;
            }
            // `$(…)` and backticks stay one word, so a path built inside one is seen as one.
            '$' if chars.get(i + 1) == Some(&'(') => {
                let mut depth = 0;
                while i < n {
                    lx.word.push(chars[i]);
                    match chars[i] {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                lx.in_word = true;
            }
            '`' => {
                lx.word.push('`');
                i += 1;
                while i < n && chars[i] != '`' {
                    lx.word.push(chars[i]);
                    i += 1;
                }
                lx.word.push('`');
                lx.in_word = true;
            }
            '&' if chars.get(i + 1) == Some(&'>') => lx.end_word(),
            '\n' | '\r' => {
                lx.end_cmd();
                // A here-doc's body runs to the line that is its delimiter.
                for delim in std::mem::take(&mut lx.heredocs) {
                    loop {
                        let start = i + 1;
                        let end = (start..n).find(|&k| chars[k] == '\n').unwrap_or(n);
                        let line: String = chars[start.min(n)..end].iter().collect();
                        i = end;
                        if line.trim() == delim || end >= n {
                            break;
                        }
                    }
                }
            }
            ';' | '|' | '&' | '(' | ')' => lx.end_cmd(),
            c if c.is_whitespace() => lx.end_word(),
            c => {
                lx.word.push(c);
                lx.in_word = true;
            }
        }
        i += 1;
    }
    lx.end_cmd();
    lx.out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fx {
        _tmp: tempfile::TempDir,
        wt: PathBuf,
        repo: PathBuf,
        outside: PathBuf,
    }

    /// A worktree, the repository it belongs to, and a folder of the user's, each a real directory (the scope follows
    /// symlinks, so the tests need a disk).
    fn fx() -> Fx {
        let tmp = tempfile::Builder::new().prefix("p162-scope").tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (wt, repo, outside) = (root.join("night/fix"), root.join("repo"), root.join("user"));
        for d in [&wt.join("src"), &repo.join(".git/hooks"), &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(wt.join(".git"), "gitdir: ../../repo/.git/worktrees/fix\n").unwrap();
        Fx { _tmp: tmp, wt, repo, outside }
    }

    fn check(f: &Fx, call: SmartCall) -> Option<String> {
        let forbidden = [f.repo.join(".git"), f.repo.clone()];
        let ctx = CallContext {
            worktree: &f.wt,
            night_branches: &[],
            extra_commands: &[],
            extra_paths: &[],
            cwd: Some(&f.wt),
            forbidden: &forbidden,
        };
        escape(&call, &ctx)
    }

    fn sh(f: &Fx, c: &str) -> Option<String> {
        check(f, SmartCall::Shell { tool: "Bash".into(), command: c.into(), cwd: None })
    }

    fn edit(f: &Fx, p: &str) -> Option<String> {
        check(f, SmartCall::Edit { tool: "Write".into(), paths: vec![p.into()] })
    }

    #[test]
    fn work_inside_the_worktree_passes() {
        let f = fx();
        for c in [
            "cargo test -p app",
            "cd src && ls",
            "pushd src",
            "ls -la /usr/lib > /dev/null 2>&1",
            "cargo build 2>&1 | tee /tmp/build.log",
            "echo hi > out.txt",
            "git status && git config --get user.name && git config --list",
            "git commit -m 'fix /etc parsing and ../ paths'",
            "awk '/re/ {print}' src/a.rs",
            "sed -i 's/$/;/' src/a.rs",
            "cat <<'EOF' > NOTES.md\nsee /home/u/.ssh and ../../x\nEOF\ncargo test",
            "ls $PWD/src",
        ] {
            assert_eq!(sh(&f, c), None, "{c}");
        }
        assert_eq!(edit(&f, "src/new.rs"), None);
        assert_eq!(edit(&f, &f.wt.join("NOTES.md").to_string_lossy()), None);
    }

    #[test]
    fn leaving_the_worktree_is_refused() {
        let f = fx();
        let out = f.outside.to_string_lossy().into_owned();
        let repo = f.repo.to_string_lossy().into_owned();
        for c in [
            "cd ..".to_owned(),
            "cd".to_owned(),
            "cd -".to_owned(),
            "cd ~".to_owned(),
            format!("cd {out} && rm -rf *"),
            format!("pushd {out}"),
            "builtin cd ../..".to_owned(),
            format!("cp src/a.rs {out}/a.rs"),
            format!("echo x > {out}/bashrc"),
            format!("echo x >>{out}/bashrc"),
            format!("make 2>{out}/log"),
            format!("cargo test &>{out}/log"),
            format!("tee {out}/x < src/a.rs"),
            "cat ../../user/secret".to_owned(),
            format!("cargo build --target-dir={out}/t"),
            format!("GIT_DIR={repo}/.git git commit -m x"),
            format!("git -C {repo} commit -am x"),
            format!("echo '#!/bin/sh' > {repo}/.git/hooks/pre-commit"),
            format!("sh -c 'cp a {out}/b'"),
            "echo x > ~/.bashrc".to_owned(),
            "echo x > $HOME/.bashrc".to_owned(),
            "cp a ${HOME}/.profile".to_owned(),
            "echo x > $XDG_CONFIG_HOME/git/config".to_owned(),
            "cp a ~root/x".to_owned(),
            "echo x > .git".to_owned(),
            "echo x > $(printf ~)/.bashrc".to_owned(),
            "cp a `echo /home`/x".to_owned(),
            "git config core.hooksPath /tmp/h".to_owned(),
            "git config --global alias.st '!sh evil'".to_owned(),
            "git -C . config user.email x@y".to_owned(),
            "env A=1 git config --unset user.name".to_owned(),
        ] {
            assert!(sh(&f, &c).is_some(), "{c}");
        }
        let msg = sh(&f, &format!("cp a {out}/b")).unwrap();
        assert!(msg.starts_with("Overnight: refused.") && msg.contains("worktree"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_worktree_is_followed() {
        let f = fx();
        std::os::unix::fs::symlink(&f.outside, f.wt.join("link")).unwrap();
        assert!(edit(&f, "link/bashrc").is_some(), "a new file through the link");
        assert!(edit(&f, &f.wt.join("link/x").to_string_lossy()).is_some());
        assert!(sh(&f, "echo x > link/bashrc").is_some());
        assert!(sh(&f, "cd link").is_some());
        // `link/..` is the link target's parent to the kernel, not the worktree.
        assert!(sh(&f, "cat link/../repo/.git/config").is_some());
        assert!(edit(&f, ".git").is_some());
        assert!(edit(&f, "../../user/x").is_some());
        assert!(edit(&f, "$HOME/x").is_some());
    }

    #[test]
    fn redirects_and_here_docs_are_split_from_words() {
        let c = commands("a 2>&1 >out <in | b &>log; cat <<-EOF >f\n/x\n\tEOF\nc >(d) <<< /y");
        assert_eq!(c[0], Cmd { words: vec!["a".into()], redirects: vec!["1".into(), "out".into(), "in".into()] });
        assert_eq!(c[1], Cmd { words: vec!["b".into()], redirects: vec!["log".into()] });
        assert_eq!(c[2], Cmd { words: vec!["cat".into()], redirects: vec!["f".into()] });
        assert_eq!(c[3].words, vec!["c".to_owned()]);
        assert_eq!(c[4].words, vec!["d".to_owned()]);
    }
}
