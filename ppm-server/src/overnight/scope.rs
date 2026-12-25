//! Where a night's call may reach at *Off* and *Manager decides* (review H3): its own worktree, the toolchains and
//! system folders it reads, and scratch space. The dangerous list judges *what* a command does; this judges *where*,
//! because a command the list lets through (`cp`, `tee`, `sed -i`, a redirect) is just as able to rewrite
//! `~/.bashrc`, the main checkout, or the repository's own config and hooks, which every later git call runs.
//!
//! Refused: `cd`/`pushd` out of the worktree; any word or redirect target that names a path elsewhere (absolute,
//! `~`, `..`, `$HOME`, `--opt=/path`, `NAME=/path`, a glob under `/`), unless it lies under [`SYSTEM_PREFIXES`] or
//! [`HOME_PREFIXES`]; anything under the repository's common git dir or the main checkout, wherever they live; the
//! worktree's own `.git`; `git config` other than reading it; a symlink whose target is outside the worktree; and
//! `/dev/tcp`, `/dev/udp`. Paths are resolved the way the kernel would: the longest part that exists is
//! canonicalised, so a symlink inside the worktree that points out of it is followed. A relative path is judged from
//! every folder the command may be in by then (each literal `cd` adds one).
//!
//! Review H3 round 2: whatever the night cannot read off the command itself is refused, not guessed. That is every
//! expansion the shell would make (`$(…)`, backticks, `$VAR`, `${…}`, `$1`, `$@`) other than a leading `$HOME`/`$PWD`,
//! in a word or in an unquoted here-doc's body; a shell reading its commands from stdin; and `xargs`/`parallel`
//! running anything but a reader. The one form of `$(…)` let through is `$(cat <<'EOF' … EOF)`, a quoted here-doc
//! that expands nothing (how agents write commit messages).
//!
//! Review M1: a night's chat runs with [`super::hook::NIGHT_ENV`] (no SSH agent, no tokens, no credential helper). A
//! command that sets one of those names again, or any `GIT_CONFIG*` / `GH_*` name, is refused; so is `git -c` with a
//! key that is not on [`GIT_C_KEYS`] (an alias, `core.sshCommand`, `credential.*`, `url.*`… each run a command or
//! reach a remote), and `--config-env`.
//!
//! Review round 3: clearing those names (`unset`, `env -u`, `env -i`, `exec -c`) is refused too; where bash could read
//! a command differently from this lexer (`$'…'`, brace expansion, control characters, a literal here-doc anywhere
//! but a git message) the command is refused rather than parsed; here-docs end exactly where bash ends them. No tool
//! reads PPM's folder or a credential store ([`SECRET_HOME`]), nor `/proc` beyond a few machine-wide files.
//!
//! What this cannot see (a script file that writes elsewhere, a program that picks its own paths, an interpreter's
//! `-c` code) is listed in the design (§5.5), with what a sandbox for night chats would take.

use super::danger::CallContext;
use crate::smart_approval::smart_call::SmartCall;
use std::path::{Component, Path, PathBuf};

/// Read-mostly system folders and scratch space a build touches; nothing here is a user's file.
/// Not `/proc` as a whole: another process's `environ` and `cmdline` hold its secrets (review H1 round 3).
const SYSTEM_PREFIXES: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/opt", "/etc", "/sys", "/dev", "/tmp", "/var/tmp", "/nix",
    "/proc/cpuinfo", "/proc/meminfo", "/proc/loadavg", "/proc/version", "/proc/stat", "/proc/uptime",
];
/// Credential stores under the home folder: never read or reached below *No limits*, by any tool (review H1 round 3).
/// PPM's own folder comes from the hook (`CallContext::secrets`); the folders here are the ones every PPM keeps too.
const SECRET_HOME: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".netrc", ".git-credentials", ".config/gh",
    ".config/git/credentials", ".config/gcloud", ".local/share/keyrings", ".password-store", ".cloudflared",
    ".ppm", ".ppm-rs", ".ppm-backups", ".claude/.credentials.json", ".codex/auth.json", ".config/ppm-rs",
    ".local/state/ppm-rs", ".local/share/ppm-rs", ".claude.json", ".claude/settings.json", ".npmrc", ".pypirc",
    ".cargo/credentials", ".cargo/credentials.toml", ".gradle/gradle.properties", ".m2/settings.xml", ".gem/credentials",
    ".vault-token", ".terraform.d", ".config/hub", ".config/glab-cli", ".config/op",
    // Browser profiles: PPM's web app keeps its token in localStorage, which a browser writes to disk as text.
    ".config/google-chrome", ".config/chromium", ".config/BraveSoftware", ".config/microsoft-edge", ".config/vivaldi",
    ".mozilla", ".var/app", "snap", ".cache/ms-playwright",
];
/// Folder names that hold a browser's stored pages and logins wherever they are, and file names that only a browser
/// profile has (a Playwright profile in `/tmp/playwright_*`, a Chrome's `Login Data`, a Firefox's `key4.db`).
const BROWSER_STORE_NAMES: &[&str] = &[
    "Local Storage", "Session Storage", "IndexedDB", "Cookies", "cookies.sqlite", "webappsstore.sqlite", "Login Data",
    "Login Data For Account", "Web Data", "Local State", "key3.db", "key4.db", "logins.json",
];
/// Names a browser profile's own folder is given by the tools that make one in a scratch place (lower case): Playwright,
/// Puppeteer, Selenium, and the folders Chrome and Firefox make themselves. Review round 5: a profile whose name has no
/// `playwright_` in it (`/tmp/chrome-x`, `/tmp/puppeteer_dev_chrome_profile-x`, a Firefox `storage/default/http+++…`) is as
/// readable as any other file in `/tmp`, so its folder is known by this too.
const BROWSER_PROFILE_PREFIXES: &[&str] = &[
    "playwright_", "playwright-", "ms-playwright", "puppeteer", "selenium", "scoped_dir", ".org.chromium.", ".com.google.chrome",
    ".com.microsoft.edge", "rust_mozprofile", "mozprofile", "chrome-profile", "chrome_profile", "chromium-profile", "chromium_profile",
    "firefox-profile", "firefox_profile", "http+++", "https+++",
];
/// Files a browser's user-data folder holds at its top, or in its `Default` profile: any folder with one of them is a profile
/// whatever it is called.
const BROWSER_PROFILE_MARKERS: &[&str] = &[
    "Local State", "Default/Local Storage", "Default/Cookies", "Default/Network/Cookies", "Default/Login Data", "Default/Preferences",
    "Local Storage", "prefs.js", "cookies.sqlite", "times.json", "compatibility.ini",
];
fn browser_store(real: &Path) -> bool {
    real.components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        let lower = c.to_lowercase();
        BROWSER_STORE_NAMES.contains(&c.as_ref()) || BROWSER_PROFILE_PREFIXES.iter().any(|p| lower.starts_with(p))
    }) || holds_browser_profile(real)
}
/// `real` is, or is inside, a folder that holds a browser profile (looked for on disk at each folder above it, but never at
/// `/` or the shared root itself: a path of two parts or fewer).
fn holds_browser_profile(real: &Path) -> bool {
    real.ancestors().take_while(|d| d.components().count() > 2).any(|d| BROWSER_PROFILE_MARKERS.iter().any(|m| d.join(m).exists()))
}
/// The file tools that read: their paths go through [`Scope::read`].
const READ_TOOLS: &[&str] = &["Read", "Grep", "Glob", "LS", "NotebookRead"];
/// Caches under the home folder that builds read and fill. Not `~/.cargo/bin` or `~/.bun/bin`: they are on `PATH`.
/// Not `~/.cache` as a whole: browsers and test runners keep profiles there (review M1 round 4).
const HOME_PREFIXES: &[&str] = &[
    ".cargo/registry", ".cargo/git", ".rustup/toolchains", ".bun/install/cache", ".npm/_cacache", ".cache/sccache",
    ".cache/pip", ".cache/uv", ".cache/go-build", ".cache/yarn", ".cache/pnpm", ".cache/bun", ".cache/node-gyp",
    ".cache/typescript", ".cache/deno", ".cache/ccache", ".cache/zig", ".cache/pre-commit",
];
/// Places a build may use but whose whole contents are other programs' (a browser profile in `/tmp`): a path may go
/// below them, never name them whole (`grep -r token /tmp`).
const SHARED_ROOTS: &[&str] = &["/tmp", "/var/tmp"];
/// A list of places as written and, where the system resolves one elsewhere (macOS links `/tmp`, `/var` and `/etc` into
/// `/private`), as resolved: the paths they are compared with are canonical.
fn written_and_resolved(places: &[&str]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in places {
        for path in [PathBuf::from(p), canon(Path::new(p))] {
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}
static SYSTEM_PREFIXES_REAL: std::sync::LazyLock<Vec<PathBuf>> = std::sync::LazyLock::new(|| written_and_resolved(SYSTEM_PREFIXES));
static SHARED_ROOTS_REAL: std::sync::LazyLock<Vec<PathBuf>> = std::sync::LazyLock::new(|| written_and_resolved(SHARED_ROOTS));
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh", "fish"];
const WRAPPERS: &[&str] = &["env", "command", "builtin", "exec", "nohup", "time", "nice", "ionice", "sudo", "timeout", "stdbuf"];
/// Variables a night's chat runs with set by PPM ([`super::hook::NIGHT_ENV`]) or that hand git or `gh` a way out.
const PROTECTED_ENV: &[&str] = &[
    "SSH_AUTH_SOCK",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_TERMINAL_PROMPT",
    "GIT_PROXY_COMMAND",
    "GIT_EXEC_PATH",
];
const PROTECTED_ENV_PREFIXES: &[&str] = &["GIT_CONFIG", "GH_"];
/// `git -c` keys that change nothing but how git reads or names things. Every other key may run a command
/// (`alias.*`, `core.sshCommand`, `core.fsmonitor`, `diff.external`, `filter.*`…) or reach a remote (`url.*`,
/// `remote.*`, `credential.*`).
const GIT_C_KEYS: &[&str] = &[
    "user.name",
    "user.email",
    "core.quotepath",
    "init.defaultbranch",
    "commit.gpgsign",
    "tag.gpgsign",
    "merge.conflictstyle",
    "rebase.autosquash",
    "rebase.autostash",
    "diff.noprefix",
    "log.showsignature",
];
const GIT_C_PREFIXES: &[&str] = &["color.", "advice."];
/// What `xargs`/`parallel` may run: programs that only read the paths they are handed.
const READERS: &[&str] = &["grep", "rg", "cat", "head", "tail", "wc", "ls", "stat", "file", "echo", "printf"];

/// The worktree and the places relative paths start from, canonicalised once per call.
struct Scope {
    worktree: PathBuf,
    base: PathBuf,
    home: Option<PathBuf>,
    forbidden: Vec<PathBuf>,
    /// PPM's folder and the credential stores (`SECRET_HOME`).
    secrets: Vec<PathBuf>,
}

/// `Some(message)` when the call reaches outside the item's worktree.
pub(crate) fn escape(call: &SmartCall, ctx: &CallContext<'_>) -> Option<String> {
    let worktree = canon(ctx.worktree);
    let base = ctx.cwd.map(canon).filter(|c| c.starts_with(&worktree)).unwrap_or_else(|| worktree.clone());
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| canon(Path::new(&h)));
    let secrets = ctx.secrets.iter().map(|s| canon(s)).chain(home.iter().flat_map(|h| SECRET_HOME.iter().map(|s| canon(&h.join(s))))).collect();
    let scope = Scope { base, home, forbidden: ctx.forbidden.iter().map(|f| canon(f)).collect(), secrets, worktree };
    let why = match call {
        SmartCall::Edit { paths, .. } => paths.iter().find_map(|p| scope.edit(p)),
        SmartCall::Shell { command, .. } => scope.shell(command, 0),
        SmartCall::Tool { tool, input } if READ_TOOLS.contains(&tool.as_str()) => {
            // Glob's `pattern` is a path; Grep's is a regex and is left alone.
            let keys: &[&str] = if tool == "Glob" { &["path", "pattern"] } else { &["file_path", "path", "notebook_path"] };
            keys.iter().filter_map(|k| input.get(*k).and_then(|v| v.as_str())).find_map(|p| scope.read(p))
        }
        SmartCall::Tool { .. } => None,
    }?;
    Some(format!(
        "Overnight: refused. {why}, outside this item's worktree ({}). Work only inside the worktree: no cd out of it, \
         no paths elsewhere, no changes to git's config. If you need something outside it, write in NOTES.md what and why.",
        ctx.worktree.display()
    ))
}

impl Scope {
    /// A reading tool's path (`pattern` too, for Glob, but not Grep's regex): anything but PPM's folder and the
    /// credential stores. Reading the rest of the machine is how an agent learns its toolchain; reading a token is how
    /// it presses its own card.
    fn read(&self, path: &str) -> Option<String> {
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        if path.contains('$') || path.contains('`') {
            return Some(format!("{path} names a variable"));
        }
        // A glob is judged by the folders before its first wildcard.
        let cut = path.find(['*', '?', '[', '{']).unwrap_or(path.len());
        let literal = if cut == path.len() {
            path
        } else {
            match path[..cut].rfind('/') {
                Some(0) => "/",
                Some(k) => &path[..k],
                None => ".",
            }
        };
        let p = self.expand(literal).unwrap_or_else(|| self.base.join(literal));
        let real = canon(&p);
        if self.secret(&real) {
            return Some(format!("{path} is PPM's own folder, a credential store or a browser profile"));
        }
        // The same places a command may name (review M1 round 4): the worktree, system folders and build caches.
        if self.inside(&real).is_some() || self.allowed(&real) {
            return None;
        }
        Some(format!("{path} is {}, which a night does not read", real.display()))
    }

    /// System folders and build caches, below a shared root rather than the root itself. `real` is canonical, so each
    /// place is matched as written and as the system resolves it (macOS: `/tmp` is `/private/tmp`, `/etc` `/private/etc`).
    fn allowed(&self, real: &Path) -> bool {
        !SHARED_ROOTS_REAL.iter().any(|r| real == r.as_path())
            && (SYSTEM_PREFIXES_REAL.iter().any(|p| real.starts_with(p))
                || self.home.as_ref().is_some_and(|h| HOME_PREFIXES.iter().any(|p| real.starts_with(h.join(p)))))
    }

    /// Under PPM's folder or a credential store, and not this item's worktree (which lives in PPM's folder).
    fn secret(&self, real: &Path) -> bool {
        self.inside(real).is_none()
            && (self.secrets.iter().any(|s| real.starts_with(s) || s.starts_with(real))
                || browser_store(real)
                || (real.starts_with("/proc") && !SYSTEM_PREFIXES.iter().any(|p| real.starts_with(p))))
    }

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
        if command.chars().any(|c| (c.is_control() && c != '\n' && c != '\t') || (c.is_whitespace() && !matches!(c, ' ' | '\t' | '\n'))) {
            return Some("the command holds a control character or an unusual space, which bash reads differently".into());
        }
        // Every folder the command may be in when a word is used: where it started, and each literal `cd` since.
        let mut bases = vec![self.base.clone()];
        for cmd in commands(command) {
            if cmd.dynamic_heredoc {
                return Some("an unquoted here-doc expands $… or a command's output, which the night cannot check".into());
            }
            let words = program(&cmd.words);
            let prog = words.first().map(|w| w.rsplit('/').next().unwrap_or(w)).unwrap_or("");
            let args = words.get(1..).unwrap_or(&[]);
            // `export NAME`, `read NAME`: a bare name is set too.
            let declares = matches!(prog, "export" | "declare" | "typeset" | "readonly" | "local" | "read" | "printf" | "unset");
            if let Some(why) = env_clearing(&cmd.words) {
                return Some(why);
            }
            for (w, m) in cmd.redirects.iter().zip(&cmd.redirect_meta).chain(cmd.words.iter().zip(&cmd.word_meta)) {
                if let Some(why) = dynamic(w, m) {
                    return Some(format!("{w} {why}"));
                }
                if let Some(why) = protected_env(w, declares) {
                    return Some(why);
                }
            }
            for (target, m) in cmd.redirects.iter().zip(&cmd.redirect_meta) {
                if target.chars().all(|c| c.is_ascii_digit()) || target == "-" {
                    continue; // `>&2`, `2>&1`, `>&-`
                }
                if let Some(why) = self.word_from(&bases, target, true, m) {
                    return Some(format!("the redirect to {target} {why}"));
                }
            }
            for (w, m) in cmd.words.iter().zip(&cmd.word_meta) {
                if let Some(why) = self.word_from(&bases, w, false, m) {
                    return Some(format!("{w} {why}"));
                }
            }
            match prog {
                "cd" | "pushd" => {
                    let target = args.iter().find(|a| !matches!(a.as_str(), "-L" | "-P" | "-e" | "-@" | "--"));
                    let mut landed = Vec::new();
                    for base in &bases {
                        let to = target.filter(|t| *t != "-").map(|t| self.expand_at(t, base).unwrap_or_else(|| base.join(t)));
                        match to.map(|p| canon(&p)).filter(|p| self.inside(p) == Some(true)) {
                            Some(p) => landed.push(p),
                            None => return Some(format!("{prog} {} leaves the worktree", target.map_or("", String::as_str))),
                        }
                    }
                    bases.extend(landed);
                }
                "git" => {
                    if let Some(why) = git_globals(args).or_else(|| git_config_write(args)) {
                        return Some(why);
                    }
                }
                "ln" => {
                    if let Some(why) = self.symlink(args, &bases) {
                        return Some(why);
                    }
                }
                "xargs" | "parallel" => {
                    let run = args.iter().find(|a| !a.starts_with('-') && !a.contains('{')).map(|a| a.rsplit('/').next().unwrap_or(a));
                    if !run.is_some_and(|r| READERS.contains(&r)) {
                        return Some(format!(
                            "{prog} runs a command on paths read from its input, which the night cannot check (only grep, cat, ls and other readers)"
                        ));
                    }
                }
                p if (SHELLS.contains(&p) || p == "eval") && depth < 3 => {
                    let inner = match args.iter().position(|a| matches!(a.as_str(), "-c" | "-lc" | "-ic")) {
                        Some(i) => args.get(i + 1).cloned(),
                        None if p == "eval" => Some(args.join(" ")),
                        None => {
                            // `sh` with no script runs whatever reaches its stdin; `sh -s` says so.
                            if args.iter().all(|a| a.starts_with('-')) {
                                return Some(format!("{p} reading commands from its input runs what the night cannot check"));
                            }
                            None
                        }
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

    /// `ln -s`: each target is where the link will point, read from the link's own folder.
    fn symlink(&self, args: &[String], bases: &[PathBuf]) -> Option<String> {
        let symbolic = args.iter().any(|a| a == "--symbolic" || (a.starts_with('-') && !a.starts_with("--") && a.contains('s')));
        if !symbolic {
            return None;
        }
        let mut dir_opt: Option<&String> = None;
        let mut positional = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if a == "-t" || a == "--target-directory" {
                dir_opt = args.get(i + 1);
                i += 2;
                continue;
            }
            if let Some(d) = a.strip_prefix("--target-directory=") {
                dir_opt = Some(args.iter().find(|x| x.ends_with(d)).unwrap_or(a));
            } else if !a.starts_with('-') || a == "-" {
                positional.push(a);
            }
            i += 1;
        }
        for base in bases {
            let (targets, link_dir): (&[&String], PathBuf) = match dir_opt {
                Some(d) => (&positional[..], base.join(d.trim_start_matches("--target-directory="))),
                None if positional.len() >= 2 => {
                    let link = base.join(positional[positional.len() - 1]);
                    let dir = if canon(&link).is_dir() { link } else { link.parent().map(Path::to_path_buf).unwrap_or_else(|| base.clone()) };
                    (&positional[..positional.len() - 1], dir)
                }
                None => (&positional[..], base.clone()),
            };
            for t in targets {
                let to = self.expand_at(t, base).unwrap_or_else(|| link_dir.join(t.as_str()));
                if self.inside(&canon(&to)) != Some(true) {
                    return Some(format!("ln -s {t} makes a link that points outside the worktree"));
                }
            }
        }
        None
    }

    /// Why one shell word names a path the night may not reach. `redirect`: the word is where output goes, so a
    /// path that does not exist yet still counts.
    fn word_from(&self, bases: &[PathBuf], word: &str, redirect: bool, m: &WordMeta) -> Option<String> {
        bases.iter().find_map(|b| self.word_at(word, redirect, m, b))
    }

    fn word_at(&self, word: &str, redirect: bool, m: &WordMeta, base: &Path) -> Option<String> {
        let glob = m.glob;
        // `--out=/x`, `GIT_DIR=/x`: the value is the path.
        let value = match word.split_once('=') {
            Some((k, v)) if k.starts_with('-') || is_name(k) => v,
            _ => word,
        };
        if value.is_empty() {
            return None;
        }
        // A glob is judged by the folders before its first wildcard: `/ho*/u/x` reaches anything under `/`.
        let literal = if glob {
            let cut = value.find(['*', '?', '[']).unwrap_or(value.len());
            match value[..cut].rfind('/') {
                Some(0) => "/",
                Some(k) => &value[..k],
                None => ".",
            }
        } else {
            value
        };
        let path = if let Some(p) = self.expand_at(literal, base) {
            p
        } else if literal.starts_with('$') && !m.expansions.is_empty() {
            // Only a leading `$HOME`/`$PWD` gets here (`dynamic` refused the rest), and only when it is unset.
            return Some("names a path through a variable".to_owned());
        } else if literal.starts_with('~') {
            return Some("names another user's home".to_owned());
        } else if let Some(rest) = literal.strip_prefix('/') {
            // `/re/` in awk or a commit message is not a path: count it only when its first folder exists (or it is
            // `/` itself, or a glob, or where output goes). `/proc` is always a path: the rule that keeps a night out of
            // other processes' `environ` holds on every system, also where there is no `/proc` (macOS) to read.
            let first = rest.split('/').next().unwrap_or("");
            if !redirect && !glob && !rest.is_empty() && first != "proc" && !Path::new("/").join(first).exists() {
                return None;
            }
            PathBuf::from(literal)
        } else {
            base.join(literal)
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
        if real.starts_with("/dev/tcp") || real.starts_with("/dev/udp") {
            return Some("opens a network connection".to_owned());
        }
        if !self.allowed(&real) {
            return Some(format!("is {}", real.display()));
        }
        // PPM's folder under an allowed place (a scratch home in `/tmp`).
        self.secret(&real).then(|| "is PPM's own folder or a credential store".to_owned())
    }

    /// `~`, `~/x`, `$HOME/x`, `$PWD/x` spelled out; `None` for anything else.
    fn expand(&self, value: &str) -> Option<PathBuf> {
        self.expand_at(value, &self.base)
    }

    fn expand_at(&self, value: &str, base: &Path) -> Option<PathBuf> {
        let base = base.to_path_buf();
        for (var, root) in [("HOME", self.home.as_ref()), ("PWD", Some(&base))] {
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

/// Why a word the shell would expand cannot be judged; `None` when it expands nothing, or only a leading `$HOME` or
/// `$PWD` (which `expand` spells out).
fn dynamic(word: &str, m: &WordMeta) -> Option<String> {
    if m.expansions.is_empty() {
        return None;
    }
    let value = match word.split_once('=') {
        Some((k, v)) if k.starts_with('-') || is_name(k) => v,
        _ => word,
    };
    let leading = ["$HOME", "${HOME}", "$PWD", "${PWD}"].iter().any(|v| {
        value.strip_prefix(v).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    if m.expansions.len() == 1 && matches!(m.expansions[0].as_str(), "HOME" | "PWD") && leading {
        return None;
    }
    let what = if m.expansions.iter().any(|e| e == "$(") {
        "uses a command's output"
    } else if m.expansions.iter().any(|e| e == "{") {
        "uses brace expansion"
    } else {
        "uses a shell variable or quoting"
    };
    Some(format!("{what}, which the night cannot check: spell the path out"))
}

/// A word that sets (or names, as `export`/`read` would) a variable a night's chat must keep as PPM set it.
fn protected_env(word: &str, bare: bool) -> Option<String> {
    let name = match word.split_once('=') {
        Some((k, _)) => k,
        None if bare => word,
        None => return None,
    };
    let hit = is_name(name)
        && (PROTECTED_ENV.contains(&name) || PROTECTED_ENV_PREFIXES.iter().any(|p| name.starts_with(p)));
    hit.then(|| format!("{name} is set by PPM for a night's chat and may not be changed"))
}

/// `env -i`, `env -u NAME`, `env -S …` and `exec -c` among a command's wrappers: each takes away what PPM set for the
/// night (`env -i` all of it), or hides the command from this check (`-S` splits a string into one). Review M1 round 3.
fn env_clearing(words: &[String]) -> Option<String> {
    let mut i = 0;
    while i < words.len() {
        let name = words[i].rsplit('/').next().unwrap_or(&words[i]);
        if is_assignment(&words[i]) {
            i += 1;
            continue;
        }
        if !WRAPPERS.contains(&name) {
            return None;
        }
        let wrapper = name;
        i += 1;
        while i < words.len() && (words[i].starts_with('-') || is_assignment(&words[i])) {
            let a = words[i].as_str();
            if wrapper == "env" {
                if matches!(a, "-" | "-i" | "--ignore-environment") || (a.starts_with('-') && !a.starts_with("--") && a.contains('i')) {
                    return Some("env -i clears what PPM set for the night".into());
                }
                if a == "-S" || a.starts_with("--split-string") || (a.starts_with('-') && !a.starts_with("--") && a.contains('S')) {
                    return Some("env -S runs a command this check cannot read".into());
                }
                let unset = if a == "-u" || a == "--unset" {
                    i += 1;
                    words.get(i).map(String::as_str)
                } else {
                    a.strip_prefix("--unset=").or_else(|| a.strip_prefix("-u").filter(|r| !r.is_empty()))
                };
                if let Some(why) = unset.and_then(|n| protected_env(n, true)) {
                    return Some(why);
                }
            }
            if wrapper == "exec" && a.starts_with('-') && a.contains('c') {
                return Some("exec -c clears what PPM set for the night".into());
            }
            i += 1;
        }
    }
    None
}

/// git's own options before the subcommand: `-c key=value` only for [`GIT_C_KEYS`], never `--config-env`.
fn git_globals(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let a = args[i].as_str();
        if a == "--config-env" || a.starts_with("--config-env=") {
            return Some("git --config-env sets git's config from a variable".into());
        }
        let pair = if a == "-c" {
            i += 1;
            args.get(i).map(String::as_str)
        } else {
            a.strip_prefix("-c").filter(|r| !r.is_empty())
        };
        if let Some(pair) = pair {
            let key = pair.split_once('=').map_or(pair, |(k, _)| k).to_ascii_lowercase();
            if !GIT_C_KEYS.contains(&key.as_str()) && !GIT_C_PREFIXES.iter().any(|p| key.starts_with(p)) {
                return Some(format!("git -c {key} can run a command or reach a remote"));
            }
        } else if matches!(a, "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path") {
            i += 1;
        }
        i += 1;
    }
    None
}

/// The words from the program on: assignments and wrappers (`env X=1`, `timeout 10`, `nice -n 5`) skipped.
fn program(words: &[String]) -> &[String] {
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        let name = w.rsplit('/').next().unwrap_or(w);
        if is_assignment(w) {
            i += 1;
            continue;
        }
        if WRAPPERS.contains(&name) {
            i += 1;
            while i < words.len() && (words[i].starts_with('-') || words[i].chars().all(|c| c.is_ascii_digit() || c == '.') || is_assignment(&words[i])) {
                // `env -u NAME`, `timeout -s KILL`, `nice -n 5`, `sudo -u x`: the flag's value is not the program.
                let takes = matches!(
                    (name, words[i].as_str()),
                    ("env", "-u" | "--unset" | "-C" | "--chdir" | "-S")
                        | ("timeout", "-s" | "--signal" | "-k" | "--kill-after")
                        | ("nice", "-n" | "--adjustment")
                        | ("ionice", "-c" | "-n" | "-p")
                        | ("sudo", "-u" | "-g" | "-C" | "-D" | "-h" | "-p" | "-r" | "-t" | "-U")
                        | ("exec", "-a")
                );
                i += if takes { 2 } else { 1 };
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

/// What the shell would do to a word beyond removing its quotes.
#[derive(Clone, Debug, Default, PartialEq)]
struct WordMeta {
    /// Each expansion in it: a variable's name, `$(` for a command's output (backticks too), `?` for anything else
    /// (`$1`, `$@`, `${x:-y}`).
    expansions: Vec<String>,
    /// An unquoted `*`, `?` or `[`.
    glob: bool,
}

/// One simple command: its words, and where its redirects send or read data.
#[derive(Debug, Default, PartialEq)]
struct Cmd {
    words: Vec<String>,
    word_meta: Vec<WordMeta>,
    redirects: Vec<String>,
    redirect_meta: Vec<WordMeta>,
    /// An unquoted here-doc of this command (or a here-string) expands something.
    dynamic_heredoc: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Next {
    Word,
    Redirect,
    Heredoc,
    HereString,
}

#[derive(Default)]
struct Lexer {
    out: Vec<Cmd>,
    cmd: Cmd,
    word: String,
    meta: WordMeta,
    in_word: bool,
    quoted: bool,
    next: Option<Next>,
    /// Here-docs waiting for the next line: their delimiter, whether it was quoted (then the body is literal), and
    /// whether it was `<<-` (then leading tabs are stripped before comparing).
    heredocs: Vec<(String, bool, bool)>,
    heredoc_dash: bool,
    dynamic_heredoc: bool,
    /// Where the current word's first unquoted `{` is, in its lexed text.
    brace_at: Option<usize>,
}

impl Lexer {
    fn end_word(&mut self) {
        let brace_at = self.brace_at.take();
        if self.in_word {
            let w = std::mem::take(&mut self.word);
            let mut m = std::mem::take(&mut self.meta);
            // Brace expansion, judged on the whole lexed word (review H1 round 4): an unquoted `{` with a `}` after it
            // and anything between, escaped or quoted parts included (`{/x,a\ b}`), is refused; `{}` alone is
            // `find`'s and `xargs`'s placeholder.
            if let Some(p) = brace_at {
                if w[p..].rfind('}').is_some_and(|close| close > 1) {
                    m.expansions.push("{".into());
                }
            }
            match self.next.take().unwrap_or(Next::Word) {
                Next::Word => {
                    self.cmd.words.push(w);
                    self.cmd.word_meta.push(m);
                }
                Next::Redirect => {
                    self.cmd.redirects.push(w);
                    self.cmd.redirect_meta.push(m);
                }
                Next::Heredoc => self.heredocs.push((w, self.quoted, std::mem::take(&mut self.heredoc_dash))),
                Next::HereString => self.dynamic_heredoc |= !m.expansions.is_empty(),
            }
        }
        self.in_word = false;
        self.quoted = false;
    }
    fn end_cmd(&mut self) {
        self.end_word();
        self.next = None;
        let mut c = std::mem::take(&mut self.cmd);
        c.dynamic_heredoc = std::mem::take(&mut self.dynamic_heredoc);
        if !c.words.is_empty() || !c.redirects.is_empty() || c.dynamic_heredoc {
            self.out.push(c);
        }
    }
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// Whether a here-doc body line expands anything: `$(`, a backtick, `$NAME`, a brace expansion or a positional.
fn line_expands(line: &str) -> bool {
    let b: Vec<char> = line.chars().collect();
    b.iter().enumerate().any(|(k, &c)| {
        let escaped = k > 0 && b[k - 1] == '\\';
        !escaped
            && (c == '`'
                || (c == '$' && b.get(k + 1).is_some_and(|&n| n == '(' || n == '{' || n == '@' || n == '*' || n.is_ascii_digit() || is_name_start(n))))
    })
}

/// Whether a here-doc body line ends the body, exactly as bash decides: the line is the delimiter, character for
/// character, after `<<-` has stripped its leading tabs (review H3 round 3: a trimmed compare ended the body early).
fn ends_heredoc(line: &str, delim: &str, dash: bool) -> bool {
    line == delim || (dash && line.trim_start_matches('\t') == delim)
}

/// `$(cat <<'EOF'` … `EOF` `)` starting at `i` (the `$`): a quoted here-doc expands nothing, so this is literal text.
/// Answers the index of the closing `)`.
fn literal_cat_heredoc(chars: &[char], i: usize) -> Option<usize> {
    let rest: String = chars[i..].iter().collect();
    let after = rest.strip_prefix("$(")?.trim_start_matches([' ', '\t']);
    let after = after.strip_prefix("cat")?;
    let after = after.trim_start_matches([' ', '\t']).strip_prefix("<<")?;
    let dash = after.starts_with('-');
    let after = after.strip_prefix('-').unwrap_or(after).trim_start_matches([' ', '\t']);
    let q = after.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let after = &after[1..];
    let end = after.find(q)?;
    let delim = &after[..end];
    if delim.is_empty() || !delim.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let after = &after[end + 1..];
    let nl = after.find('\n')?;
    if !after[..nl].trim().is_empty() {
        return None;
    }
    let mut body = &after[nl + 1..];
    loop {
        let line_end = body.find('\n')?;
        let line = &body[..line_end];
        body = &body[line_end + 1..];
        if ends_heredoc(line, delim, dash) {
            break;
        }
    }
    let close = body.trim_start_matches([' ', '\t', '\n']);
    if !close.starts_with(')') {
        return None;
    }
    let consumed = rest.len() - close.len();
    // Byte offset in `rest` back to a char index in `chars`.
    Some(i + rest[..consumed].chars().count())
}

/// Reads a `$…` at `i` into the word and records what it expands; answers the index of its last character.
fn dollar(chars: &[char], i: usize, lx: &mut Lexer) -> usize {
    let n = chars.len();
    match chars.get(i + 1) {
        Some('(') => {
            // Only as a whole commit message (`-m "$(cat <<'EOF' … )"`): anywhere else its text would be judged as a
            // path or a program name it is not (review H3 round 3).
            let message = lx.word.is_empty()
                && lx.cmd.words.first().is_some_and(|w| w == "git")
                && lx.cmd.words.last().is_some_and(|w| w == "--message" || (w.starts_with('-') && !w.starts_with("--") && w.ends_with('m')));
            if let Some(end) = literal_cat_heredoc(chars, i).filter(|_| message) {
                lx.word.extend(&chars[i..=end]);
                return end;
            }
            let mut depth = 0;
            let mut k = i;
            while k < n {
                lx.word.push(chars[k]);
                match chars[k] {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
            lx.meta.expansions.push("$(".into());
            k.min(n - 1)
        }
        Some('{') => {
            let close = (i + 2..n).find(|&k| chars[k] == '}').unwrap_or(n - 1);
            let inner: String = chars[i + 2..close.max(i + 2)].iter().collect();
            lx.word.extend(&chars[i..=close]);
            let simple = inner.starts_with(is_name_start) && inner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            lx.meta.expansions.push(if simple { inner } else { "?".into() });
            close
        }
        Some(&c) if is_name_start(c) => {
            let mut k = i + 1;
            while k < n && (chars[k].is_ascii_alphanumeric() || chars[k] == '_') {
                k += 1;
            }
            lx.word.extend(&chars[i..k]);
            lx.meta.expansions.push(chars[i + 1..k].iter().collect());
            k - 1
        }
        Some(&c) if c.is_ascii_digit() || c == '@' || c == '*' => {
            lx.word.extend(&chars[i..=i + 1]);
            lx.meta.expansions.push("?".into());
            i + 1
        }
        // `$?`, `$#`, `$$`, `$!`, `$-` are numbers and flags; a lone `$` is itself.
        _ => {
            lx.word.push('$');
            i
        }
    }
}

/// A backtick command at `i`, kept as one word; answers the index of the closing backtick.
fn backtick(chars: &[char], i: usize, lx: &mut Lexer) -> usize {
    let close = (i + 1..chars.len()).find(|&k| chars[k] == '`').unwrap_or(chars.len() - 1);
    lx.word.extend(&chars[i..=close]);
    lx.meta.expansions.push("$(".into());
    close
}

/// Splits a bash command into simple commands, keeping redirect targets apart from words, recording what each word
/// expands, and skipping here-doc bodies (data, written wherever the redirect says) after noting whether an unquoted
/// one expands anything.
fn commands(command: &str) -> Vec<Cmd> {
    let chars: Vec<char> = command.chars().collect();
    // A word boundary bash does not make (`\r`, a form feed, a no-break space) would put this lexer out of step with
    // bash; such a command is refused before it is read (`Scope::shell`).
    let n = chars.len();
    let mut lx = Lexer::default();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < n {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if q == '"' && ch == '\\' && i + 1 < n {
                i += 1;
                lx.word.push(chars[i]);
            } else if q == '"' && ch == '$' {
                i = dollar(&chars, i, &mut lx);
            } else if q == '"' && ch == '`' {
                i = backtick(&chars, i, &mut lx);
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
                lx.quoted = true;
            }
            '\\' if i + 1 < n => {
                i += 1;
                if chars[i] != '\n' {
                    lx.word.push(chars[i]);
                    lx.in_word = true;
                    lx.quoted = true;
                }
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
                let here_string = ch == '<' && chars.get(i + 1) == Some(&'<') && chars.get(i + 2) == Some(&'<');
                let heredoc = !here_string && ch == '<' && chars.get(i + 1) == Some(&'<');
                let mut j = i + 1;
                while j < n && matches!(chars[j], '>' | '<' | '|' | '&') {
                    j += 1;
                }
                if heredoc && chars.get(j) == Some(&'-') {
                    lx.heredoc_dash = true;
                    j += 1;
                }
                lx.next = Some(if here_string {
                    Next::HereString
                } else if heredoc {
                    Next::Heredoc
                } else {
                    Next::Redirect
                });
                i = j;
                continue;
            }
            // `$'…'` (ANSI-C: `$'\x2f'` is `/`) and `$"…"`: what they spell is not read here, so they are refused.
            '$' if matches!(chars.get(i + 1), Some('\'' | '"')) => {
                lx.meta.expansions.push("?".into());
                lx.word.push('$');
                lx.in_word = true;
            }
            '$' => {
                i = dollar(&chars, i, &mut lx);
                lx.in_word = true;
            }
            // A comment runs to the end of the line; a quote inside it opens nothing.
            '#' if !lx.in_word => {
                while i + 1 < n && chars[i + 1] != '\n' {
                    i += 1;
                }
            }
            // Brace expansion (`{/,}`, `{a..z}`): refused rather than expanded here (`Lexer::end_word`).
            '{' => {
                lx.brace_at.get_or_insert(lx.word.len());
                lx.word.push('{');
                lx.in_word = true;
            }
            '`' => {
                i = backtick(&chars, i, &mut lx);
                lx.in_word = true;
            }
            '*' | '?' | '[' => {
                lx.word.push(ch);
                lx.meta.glob = true;
                lx.in_word = true;
            }
            '&' if chars.get(i + 1) == Some(&'>') => lx.end_word(),
            '\n' => {
                lx.end_cmd();
                // A here-doc's body runs to the line that is its delimiter.
                for (delim, quoted, dash) in std::mem::take(&mut lx.heredocs) {
                    loop {
                        let start = i + 1;
                        let end = (start..n).find(|&k| chars[k] == '\n').unwrap_or(n);
                        let line: String = chars[start.min(n)..end].iter().collect();
                        i = end;
                        if ends_heredoc(&line, &delim, dash) {
                            break;
                        }
                        if !quoted && line_expands(&line) {
                            lx.dynamic_heredoc = true;
                        }
                        if end >= n {
                            break;
                        }
                    }
                }
                if lx.dynamic_heredoc {
                    lx.end_cmd();
                }
            }
            ';' | '|' | '&' | '(' | ')' => lx.end_cmd(),
            ' ' | '\t' => lx.end_word(),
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
        // PPM's folder: the worktree lives inside it, as night worktrees do.
        let secrets = [f.wt.parent().unwrap().to_path_buf()];
        let ctx = CallContext {
            worktree: &f.wt,
            night_branches: &[],
            extra_commands: &[],
            extra_paths: &[],
            cwd: Some(&f.wt),
            forbidden: &forbidden,
            secrets: &secrets,
        };
        escape(&call, &ctx)
    }

    fn sh(f: &Fx, c: &str) -> Option<String> {
        check(f, SmartCall::Shell { tool: "Bash".into(), command: c.into(), cwd: None })
    }

    fn tool(f: &Fx, tool: &str, input: serde_json::Value) -> Option<String> {
        check(f, SmartCall::Tool { tool: tool.into(), input: input.as_object().unwrap().clone() })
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
            "echo \"$PWD/src\" && ls $HOME/.cache/pip",
            "cargo build --target-dir /tmp/p162-target && cat /tmp/p162-target/log",
            "cargo test; echo $? $#",
            "git commit -m \"$(cat <<'EOF'\nFix (H3): paths like /home/u and ../x, $(not run)\n\nEOF\n)\"",
            "cat <<'EOF' > NOTES.md\n$(not run) `nor this` $HOME\nEOF",
            "git -c user.name=t -c color.ui=never -c core.quotepath=off log",
            "find . -name '*.rs' | xargs grep -n fn",
            "ls src/*.rs && cat src/[ab].rs",
            "cd src && cat a.rs > out.txt",
            "grep -rn GITHUB_TOKEN src",
            "ln -s src/a.rs b.rs",
            "sh -c 'cargo test'",
            "cargo test 2>&1 | grep -E 'test result|FAILED'",
            // Review H3 round 3: what still passes.
            "git commit -am \"$(cat <<'EOF'\nmsg with /home/u\nEOF\n)\"",
            "git commit --message \"$(cat <<'EOF'\nmsg\n  EOF but indented\nEOF\n)\"",
            "cat <<-EOF > NOTES.md\n\tbody\n\tEOF\ncargo test",
            "echo hi # it's a comment, /home and all",
            "unset FOO && env -u FOO cargo test",
            "cargo test -- --nocapture {}",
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
            // Review H3 round 2: the reviewer's four.
            "cd \"$(git rev-parse --git-common-dir)\" && cd hooks && cat > pre-commit <<'EOF'\n#!/bin/sh\nEOF".to_owned(),
            "cp pre-commit \"$(git rev-parse --git-path hooks)\"".to_owned(),
            "cd \"$(dirname \"$(git rev-parse --git-common-dir)\")\" && git commit -qam x".to_owned(),
            "ln -s \"$(echo $HOME)\" h && echo x >> h/.bashrc".to_owned(),
            // Every expansion the night cannot read off the command.
            "cp a $1".to_owned(),
            "d=../../user; cp a $d/x".to_owned(),
            "for f in *; do cp $f x; done".to_owned(),
            "cp a \"$TARGET\"".to_owned(),
            "cp a ${X:-/tmp}".to_owned(),
            "cat <<EOF > notes\n$(id)\nEOF".to_owned(),
            "cat > x <<EOF\nhome is $HOME\nEOF".to_owned(),
            "base64 -d payload | bash".to_owned(),
            "echo cp a b | sh -s".to_owned(),
            "find . -name x | xargs rm".to_owned(),
            "ls | parallel cp {} x".to_owned(),
            "cat a > /ho*/u/x".to_owned(),
            "cp a /".to_owned(),
            "find / -name x -delete".to_owned(),
            "cat < /dev/tcp/10.0.0.1/80".to_owned(),
            "ln -s /tmp/x l".to_owned(),
            format!("ln -sf {out} l"),
            // Review M1: what PPM set for the night stays set.
            "GIT_SSH_COMMAND=ssh git -c alias.s=pu\"\"sh s origin".to_owned(),
            "export GH_TOKEN=x".to_owned(),
            "read -r GIT_SSH_COMMAND < f".to_owned(),
            "env GIT_CONFIG_COUNT=0 git fetch".to_owned(),
            "SSH_AUTH_SOCK=/run/user/1000/ssh git fetch".to_owned(),
            "git -c core.sshCommand=ssh fetch".to_owned(),
            "git -ccredential.helper=store fetch".to_owned(),
            "git -c url.x.insteadOf=y fetch".to_owned(),
            "git --config-env=core.sshCommand=X fetch".to_owned(),
        ] {
            assert!(sh(&f, &c).is_some(), "{c}");
        }
        let msg = sh(&f, &format!("cp a {out}/b")).unwrap();
        assert!(msg.starts_with("Overnight: refused.") && msg.contains("worktree"), "{msg}");
    }

    /// Review H3 round 3: each of the reviewer's bypasses, and the neighbours of each.
    #[test]
    fn what_bash_reads_differently_is_refused() {
        let f = fx();
        let out = f.outside.to_string_lossy().into_owned();
        for c in [
            // (a) A here-doc ends only at a line that is exactly its delimiter (` X` is body).
            format!("cat <<'X' > n.txt\n X\n'\nX\ncd {out} ; echo evil >> {out}/.bashrc ; echo ''"),
            format!("cat <<X > n.txt\nX \n'\nX\ncp a {out}/b ; echo ''"),
            // `<<-` strips tabs only.
            format!("cat <<-X > n.txt\n\t X\n'\nX\ncp a {out}/b ; echo ''"),
            format!("git commit -m \"$(cat <<'EOF'\n EOF\n)\" '\nEOF\n)\" ; cp a {out}/b ; echo ''"),
            // (b) ANSI-C and locale quoting.
            "cd $'/'".to_owned(),
            "cd $'\\x2f'".to_owned(),
            "cd $\"/\"".to_owned(),
            "git $'pu\\x73h' origin HEAD:refs/heads/x".to_owned(),
            // (c) Brace expansion.
            "cd {/,}".to_owned(),
            format!("cp x {{{out}/.bashrc,}}"),
            "cp a {..,.}/x".to_owned(),
            "echo x > {a..c}".to_owned(),
            // (d) A literal here-doc anywhere but a git message.
            "cp evil \"$(cat <<'EOF'\n/home/u/.bashrc\nEOF\n)\"".to_owned(),
            "\"$(cat <<'EOF'\nrm\nEOF\n)\" -rf x".to_owned(),
            "git commit -F \"$(cat <<'EOF'\n/etc/passwd\nEOF\n)\"".to_owned(),
            "install -m \"$(cat <<'EOF'\n755\nEOF\n)\" a b".to_owned(),
            // A comment's quote opens nothing, and bash's line ends are bash's.
            "# it's\ncd /".to_owned(),
            "cd src\rcd /".to_owned(),
            "cd\u{a0}/".to_owned(),
            "cd\u{b}/".to_owned(),
            // Review M1 round 3: clearing what PPM set for the night.
            "unset GIT_SSH_COMMAND GIT_CONFIG_COUNT".to_owned(),
            "unset -v SSH_AUTH_SOCK".to_owned(),
            "env -u GIT_CONFIG_COUNT git fetch".to_owned(),
            "env --unset=GIT_SSH_COMMAND git fetch".to_owned(),
            "env -uGIT_ASKPASS git fetch".to_owned(),
            "env -i git push".to_owned(),
            "env - git push".to_owned(),
            "env --ignore-environment git push".to_owned(),
            "env -S 'git push' x".to_owned(),
            "exec -c git push".to_owned(),
            // Review H1 round 4: a brace expansion whose word holds an escaped or quoted part.
            "tee {/home/u/.bashrc,a\\ b} < evil".to_owned(),
            "tee {/home/u/.bashrc,'a b'} < evil".to_owned(),
            "cp x {/home/u/.bashrc,a\\>b}".to_owned(),
            "cp x {/home/u/.bashrc,\"a;b\"}".to_owned(),
            "cp x {/home/u/.bashrc}".to_owned(),
        ] {
            assert!(sh(&f, &c).is_some(), "{c:?}");
        }
    }

    /// Review H1 round 3: no tool reads PPM's folder (its token) or a credential store; the rest of the machine stays
    /// readable.
    #[test]
    fn reads_stay_out_of_ppm_and_credential_stores() {
        let f = fx();
        let ppm = f.wt.parent().unwrap();
        std::fs::write(ppm.join("token"), "t").unwrap();
        let token = ppm.join("token").to_string_lossy().into_owned();
        let home = std::env::var("HOME").unwrap();
        use serde_json::json;
        for (t, input) in [
            ("Read", json!({"file_path": token})),
            ("Read", json!({"file_path": "../token"})),
            ("Read", json!({"file_path": "~/.ppm-rs/ppm-rs.db"})),
            ("Read", json!({"file_path": format!("{home}/.ssh/id_ed25519")})),
            ("Grep", json!({"pattern": "x", "path": "~/.ssh"})),
            ("Glob", json!({"pattern": "~/.config/gh/*"})),
            ("Glob", json!({"pattern": "*", "path": ppm.to_string_lossy()})),
            ("LS", json!({"path": "~"})),
            ("Read", json!({"file_path": "/proc/1/environ"})),
            ("Read", json!({"file_path": "/proc/self/cmdline"})),
            ("Read", json!({"file_path": "$HOME/.netrc"})),
            // Review M1 round 4: copies of the token outside PPM's folder, and everything not on the read list.
            ("Read", json!({"file_path": format!("{home}/.config/google-chrome/Default/Local Storage/leveldb/000003.log")})),
            ("Grep", json!({"pattern": "ppm-auth-token", "path": format!("{home}/.cache/ms-playwright")})),
            ("Read", json!({"file_path": "/tmp/playwright_chromiumdev_profile-x/Default/Local Storage/leveldb/1.log"})),
            ("Grep", json!({"pattern": "ppm-auth-token", "path": "/tmp"})),
            ("Glob", json!({"pattern": "/tmp/**/*.log"})),
            ("Read", json!({"file_path": format!("{home}/.mozilla/firefox/x.default/webappsstore.sqlite")})),
            ("Read", json!({"file_path": format!("{home}/.config/chromium/Default/Cookies")})),
            ("Read", json!({"file_path": "/tmp/scratch-profile/Default/Cookies"})),
            // Round 5: profiles in /tmp whose names have no `playwright_` in them.
            ("Read", json!({"file_path": "/tmp/puppeteer_dev_chrome_profile-x/Default/Preferences"})),
            ("Read", json!({"file_path": "/tmp/chrome-profile-x/Default/Login Data"})),
            ("Read", json!({"file_path": "/tmp/.org.chromium.Chromium.abc123/Default/History"})),
            ("Read", json!({"file_path": "/tmp/p/storage/default/http+++localhost+3210/ls/data.sqlite"})),
            ("Grep", json!({"pattern": "ppm-auth-token", "path": "/tmp/selenium-x"})),
            ("Read", json!({"file_path": format!("{home}/.npmrc")})),
            ("Read", json!({"file_path": format!("{home}/.claude.json")})),
            ("Read", json!({"file_path": format!("{home}/.cache/p162/test.log")})),
            ("Read", json!({"file_path": f.repo.join("src/a.rs").to_string_lossy()})),
            ("LS", json!({"path": f.outside.to_string_lossy()})),
            ("Read", json!({"file_path": "/home"})),
        ] {
            assert!(tool(&f, t, input.clone()).is_some(), "{t} {input}");
        }
        for (t, input) in [
            ("Read", json!({"file_path": "src/a.rs"})),
            ("Read", json!({"file_path": f.wt.join("NOTES.md").to_string_lossy()})),
            ("Read", json!({"file_path": "/usr/include/stdio.h"})),
            ("Read", json!({"file_path": "/proc/cpuinfo"})),
            ("Grep", json!({"pattern": "/home/.ssh", "path": "src"})),
            ("Glob", json!({"pattern": "src/**/*.rs"})),
            ("Read", json!({"file_path": format!("{home}/.cargo/registry/x")})),
            ("Read", json!({"file_path": "/tmp/p162-target/build.log"})),
            ("WebSearch", json!({"query": "~/.ssh"})),
        ] {
            assert_eq!(tool(&f, t, input.clone()), None, "{t} {input}");
        }
        for c in [
            "grep -ra ppm-auth-token /tmp".to_owned(),
            "strings /tmp/playwright_chromiumdev_profile-x/Default/Local\\ Storage/leveldb/1.log".to_owned(),
            format!("grep -a token {home}/.cache/ms-playwright/mcp-chrome/Default/x"),
            format!("cat {home}/.cache/p162/test.log"),
        ] {
            assert!(sh(&f, &c).is_some(), "{c}");
        }
        for c in [format!("cat {token}"), "cat /proc/1/environ".into(), "tr '\\0' ' ' < /proc/self/environ".into(), format!("ls {home}/.ssh")] {
            assert!(sh(&f, &c).is_some(), "{c}");
        }
    }

    #[test]
    fn a_folder_that_holds_a_browser_profile_is_fenced_whatever_it_is_called() {
        use serde_json::json;
        let f = fx();
        let dir = tempfile::Builder::new().prefix("zz-notes").tempdir_in("/tmp").unwrap();
        let file = dir.path().join("a/b.txt");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x").unwrap();
        let path = file.to_string_lossy().into_owned();
        assert_eq!(tool(&f, "Read", json!({"file_path": path})), None, "a plain scratch folder is readable");
        assert_eq!(sh(&f, &format!("cat {path}")), None);
        // Chrome's user-data folder has a `Local State` at its top; a Firefox profile a `prefs.js`.
        for marker in ["Local State", "prefs.js"] {
            std::fs::write(dir.path().join(marker), "{}").unwrap();
            assert!(tool(&f, "Read", json!({"file_path": path})).is_some(), "{marker}");
            assert!(tool(&f, "Grep", json!({"pattern": "x", "path": dir.path().to_string_lossy()})).is_some(), "{marker}");
            assert!(sh(&f, &format!("cat {path}")).is_some(), "{marker}");
            std::fs::remove_file(dir.path().join(marker)).unwrap();
        }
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
        assert_eq!((&c[0].words[..], &c[0].redirects[..]), (&["a".to_owned()][..], &["1".to_owned(), "out".into(), "in".into()][..]));
        assert_eq!((&c[1].words[..], &c[1].redirects[..]), (&["b".to_owned()][..], &["log".to_owned()][..]));
        assert_eq!((&c[2].words[..], &c[2].redirects[..]), (&["cat".to_owned()][..], &["f".to_owned()][..]));
        assert_eq!(c[3].words, vec!["c".to_owned()]);
        assert_eq!(c[4].words, vec!["d".to_owned()]);
        assert_eq!(c.len(), 5, "the here-string is data, not a command: {c:?}");
    }

    #[test]
    fn expansions_are_recorded_where_the_shell_makes_them() {
        let c = commands("echo '$HOME' \"$HOME/x\" \\$y $(id) `id` ${A} $1 $? *.rs '*.rs'");
        let ex: Vec<Vec<String>> = c[0].word_meta.iter().map(|m| m.expansions.clone()).collect();
        assert_eq!(ex[1], Vec::<String>::new(), "single quotes expand nothing");
        assert_eq!(ex[2], vec!["HOME".to_owned()]);
        assert_eq!(ex[3], Vec::<String>::new(), "an escaped dollar is literal");
        assert_eq!(ex[4], vec!["$(".to_owned()]);
        assert_eq!(ex[5], vec!["$(".to_owned()]);
        assert_eq!(ex[6], vec!["A".to_owned()]);
        assert_eq!(ex[7], vec!["?".to_owned()]);
        assert_eq!(ex[8], Vec::<String>::new(), "$? is a number");
        assert!(c[0].word_meta[9].glob && !c[0].word_meta[10].glob);
        assert!(commands("cat <<EOF\n$(id)\nEOF").iter().any(|c| c.dynamic_heredoc));
        assert!(!commands("cat <<'EOF'\n$(id)\nEOF").iter().any(|c| c.dynamic_heredoc));
        assert!(commands("cat <<< \"$(id)\"").iter().any(|c| c.dynamic_heredoc));
    }
}
