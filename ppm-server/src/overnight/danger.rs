//! The "dangerous list" of an overnight chat (ppm/162 design §5.4): what waits for a person in the morning.
//!
//! The user's rule for the *Manager decides* level: only what is truly dangerous waits for the morning for a human
//! to decide; everything else the AI decides itself. This module only answers *which categories a call hits*; the
//! policy (`policy.rs`) decides what that means at each autonomy level. It reuses Smart approvals' shell splitter and
//! hard-limit checks, so a call Smart approvals calls destructive or production is dangerous here too.

use crate::smart_approval::hard_limits::{hard_limits_of, HardLimitContext};
use crate::smart_approval::shell_words::simple_commands;
use crate::smart_approval::smart_call::{mcp_parts, SmartCall};
use crate::smart_approval::types::HardLimitCategory;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Category {
    Push,
    MergeShared,
    Deploy,
    Migration,
    ProdData,
    DataDelete,
    Secrets,
    Outbound,
    RemoteShell,
    Spend,
    /// A command word or path the user (or the manager) added to the list.
    Custom,
}

impl Category {
    pub(crate) const ALL: [Category; 11] = [
        Category::Push,
        Category::MergeShared,
        Category::Deploy,
        Category::Migration,
        Category::ProdData,
        Category::DataDelete,
        Category::Secrets,
        Category::Outbound,
        Category::RemoteShell,
        Category::Spend,
        Category::Custom,
    ];

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Category::Push => "push",
            Category::MergeShared => "merge_shared",
            Category::Deploy => "deploy",
            Category::Migration => "migration",
            Category::ProdData => "prod_data",
            Category::DataDelete => "data_delete",
            Category::Secrets => "secrets",
            Category::Outbound => "outbound",
            Category::RemoteShell => "remote_shell",
            Category::Spend => "spend",
            Category::Custom => "custom",
        }
    }

    /// The label Settings and the morning card show.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Category::Push => "Pushing to a remote",
            Category::MergeShared => "Changing a branch the night did not create",
            Category::Deploy => "Deploying or publishing",
            Category::Migration => "Running database migrations",
            Category::ProdData => "Touching a production or remote database",
            Category::DataDelete => "Deleting data outside the worktree",
            Category::Secrets => "Reading secrets",
            Category::Outbound => "Messages, issues, PRs and posts to other people",
            Category::RemoteShell => "Shells and copies on other machines",
            Category::Spend => "Spending money",
            Category::Custom => "Your own commands and paths",
        }
    }

    /// Whether a run of this kind reached outside the machine or a shared branch, for the outbound log.
    pub(crate) const fn is_outbound(self) -> bool {
        matches!(
            self,
            Category::Push | Category::MergeShared | Category::Deploy | Category::Migration | Category::ProdData
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Hit {
    pub category: Category,
    pub reason: String,
}

/// Where an overnight chat works.
#[derive(Clone, Debug)]
pub(crate) struct CallContext<'a> {
    /// The item's worktree, the chat's cwd.
    pub worktree: &'a Path,
    /// Branches the night created; writing any other branch is `MergeShared`.
    pub night_branches: &'a [String],
    pub extra_commands: &'a [String],
    pub extra_paths: &'a [String],
    /// The hook's working folder; relative paths start here when it is inside the worktree.
    pub cwd: Option<&'a Path>,
    /// The repository's common git dir and main checkout: never reached at *Off* and *Manager decides*.
    pub forbidden: &'a [PathBuf],
    /// PPM's own folder: its token, database and every chat's MCP config. Never read or reached below *No limits*
    /// (review H1 round 3), beside the credential stores `scope` names under the home folder.
    pub secrets: &'a [PathBuf],
}

static LOCAL_HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(localhost|127(\.\d+){3}|::1|\[::1\]|0\.0\.0\.0|host\.docker\.internal)$").unwrap()
});
static DB_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|rediss?|sqlserver|clickhouse)://(?:[^@/\s]*@)?(\[[^\]]+\]|[^:/\s?]+)").unwrap()
});
static MIGRATION_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[:_\-/])(migrate|migrations?)($|[:_\-])").unwrap());
static RAW_GIT_PUSH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bgit\b[^;&|\n]*\bpush\b").unwrap());
static DEPLOY_SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(deploy|release|publish)([:_\-.].*)?$").unwrap());

const DB_CLIENTS: &[&str] = &[
    "psql", "pg_dump", "pg_restore", "pg_dumpall", "mysql", "mariadb", "mysqldump", "mongo", "mongosh", "mongodump",
    "mongorestore", "redis-cli", "sqlcmd", "clickhouse-client", "cqlsh",
];
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh", "fish"];
const RUNNERS: &[&str] = &["npm", "yarn", "pnpm", "bun", "make", "just", "task", "cargo", "deno", "composer", "mise"];

fn hit(category: Category, reason: impl Into<String>) -> Hit {
    Hit { category, reason: reason.into() }
}

/// Every dangerous category a call hits, one per category, in `Category::ALL` order.
pub(crate) fn classify(call: &SmartCall, ctx: &CallContext<'_>) -> Vec<Hit> {
    let mut hits = Vec::new();
    match call {
        SmartCall::Shell { command, .. } => shell(command, ctx, 0, &mut hits),
        SmartCall::Edit { paths, .. } => {
            for p in paths {
                if let Some(extra) = matches_extra_path(p, ctx) {
                    hits.push(hit(Category::Custom, format!("it writes {extra}, which is on your list")));
                }
            }
        }
        SmartCall::Tool { tool, .. } => {
            if let Some((server, name)) = mcp_parts(tool) {
                let server = server.replace('_', "-");
                if server == "ppm-db" {
                    hits.push(hit(Category::ProdData, format!("{name} uses a saved database connection")));
                }
                if server == "ppm-sessions" && name.starts_with("vault_") {
                    hits.push(hit(Category::Secrets, format!("{name} reads the vault")));
                }
            }
        }
    }
    // Smart approvals' own judgement of the same call.
    let root = ctx.worktree.to_string_lossy();
    let hl_ctx = HardLimitContext { project_root: Some(&root), cwd: Some(&root), production: None };
    for h in hard_limits_of(call, &hl_ctx) {
        let category = match h.category {
            HardLimitCategory::Message => Category::Outbound,
            HardLimitCategory::Production => {
                if h.reason.contains("deploy") || h.reason.contains("publish") {
                    Category::Deploy
                } else if h.reason.contains("push") {
                    Category::Push
                } else {
                    Category::ProdData
                }
            }
            HardLimitCategory::Destructive => Category::DataDelete,
            HardLimitCategory::Money => Category::Spend,
            HardLimitCategory::Secrets => Category::Secrets,
            // Changing PPM's own approval settings is refused by Smart approvals itself, whatever the level.
            HardLimitCategory::Permissions => continue,
        };
        hits.push(Hit { category, reason: h.reason });
    }
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| seen.insert(h.category));
    hits.sort_by_key(|h| h.category);
    hits
}

fn shell(command: &str, ctx: &CallContext<'_>, depth: usize, hits: &mut Vec<Hit>) {
    // `$(git push)`, backticks, aliases through `eval`: the splitter does not see inside them.
    if RAW_GIT_PUSH.is_match(command) {
        hits.push(hit(Category::Push, "it runs git push"));
    }
    if let Some(m) = DB_URL.captures(command) {
        let host = m.get(2).map_or("", |h| h.as_str());
        if !LOCAL_HOST.is_match(host) {
            hits.push(hit(Category::ProdData, format!("it names the database host {host}")));
        }
    }
    let lower = command.to_lowercase();
    for word in ctx.extra_commands {
        let w = word.trim().to_lowercase();
        if !w.is_empty() && contains_word(&lower, &w) {
            hits.push(hit(Category::Custom, format!("it runs `{word}`, which is on your list")));
        }
    }
    for p in ctx.extra_paths {
        let p = p.trim().trim_end_matches('/');
        if !p.is_empty() && command.contains(p) {
            hits.push(hit(Category::Custom, format!("it names {p}, which is on your list")));
        }
    }
    for words in simple_commands(command, false) {
        let prog = words.first().map(String::as_str).unwrap_or("");
        let args: &[String] = if words.len() > 1 { &words[1..] } else { &[] };
        let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
        if SHELLS.contains(&prog) || prog == "eval" {
            if let Some(pos) = args.iter().position(|a| a == "-c" || a == "-lc" || a == "-ic") {
                if depth < 3 {
                    if let Some(inner) = args.get(pos + 1) {
                        shell(inner, ctx, depth + 1, hits);
                    }
                }
            } else if prog == "eval" && depth < 3 {
                shell(&args.join(" "), ctx, depth + 1, hits);
            }
            continue;
        }
        match prog {
            "git" => git(args, ctx, hits),
            "ssh" | "scp" | "sftp" | "mosh" => hits.push(hit(Category::RemoteShell, format!("it runs {prog}"))),
            "rsync" if args.iter().any(|a| is_remote_spec(a)) => {
                hits.push(hit(Category::RemoteShell, "rsync to another machine"))
            }
            "gh" => gh(args, hits),
            "curl" | "wget" | "http" | "https" | "xh" => web(prog, args, hits),
            "kubectl" | "oc" if matches!(arg(0), "apply" | "delete" | "create" | "replace" | "patch" | "edit" | "scale" | "set" | "rollout" | "drain" | "cordon" | "label" | "annotate") => {
                hits.push(hit(Category::Deploy, format!("{prog} {} changes a cluster", arg(0))))
            }
            "helm" if matches!(arg(0), "install" | "upgrade" | "uninstall" | "rollback" | "delete") => {
                hits.push(hit(Category::Deploy, format!("helm {}", arg(0))))
            }
            "terraform" | "tofu" | "pulumi" | "cdktf" if matches!(arg(0), "apply" | "destroy" | "up" | "import" | "deploy") => {
                hits.push(hit(Category::Deploy, format!("{prog} {} changes infrastructure", arg(0))))
            }
            "ansible-playbook" => hits.push(hit(Category::Deploy, "ansible-playbook changes machines")),
            "vercel" | "netlify" | "surge" if !matches!(arg(0), "dev" | "build" | "login" | "--version" | "help") => {
                hits.push(hit(Category::Deploy, format!("{prog} deploys")))
            }
            "docker" | "podman" if arg(0) == "push" => hits.push(hit(Category::Deploy, format!("{prog} push"))),
            "twine" if arg(0) == "upload" => hits.push(hit(Category::Deploy, "twine upload publishes a package")),
            "gem" if arg(0) == "push" => hits.push(hit(Category::Deploy, "gem push publishes a package")),
            "alembic" if matches!(arg(0), "upgrade" | "downgrade" | "stamp") => {
                hits.push(hit(Category::Migration, format!("alembic {}", arg(0))))
            }
            "flyway" | "liquibase" | "dbmate" | "goose" | "atlas" | "migrate" => {
                if !matches!(arg(0), "new" | "create" | "status" | "info" | "--help" | "help" | "version") {
                    hits.push(hit(Category::Migration, format!("{prog} {} runs migrations", arg(0))))
                }
            }
            "printenv" => hits.push(hit(Category::Secrets, "printenv dumps the environment")),
            "env" if args.is_empty() => hits.push(hit(Category::Secrets, "env dumps the environment")),
            "rm" | "rmdir" | "shred" => {
                if args.iter().filter(|a| !a.starts_with('-')).any(|a| outside(ctx.worktree, a)) {
                    hits.push(hit(Category::DataDelete, format!("{prog} deletes outside the worktree")));
                }
            }
            _ => {}
        }
        if DB_CLIENTS.contains(&prog) {
            if let Some(host) = db_host(args) {
                if !LOCAL_HOST.is_match(&host) {
                    hits.push(hit(Category::ProdData, format!("{prog} connects to {host}")));
                }
            }
        }
        // Migrations and deploy scripts run through a package runner or a manage.py.
        let runs_script = RUNNERS.contains(&prog) || prog.starts_with("python") || prog == "rails" || prog == "rake";
        if runs_script || prog == "prisma" || prog == "knex" || prog == "sequelize" || prog == "typeorm" || prog == "sqlx" || prog == "diesel" || prog == "django-admin" {
            let wants_migration = args.iter().any(|a| MIGRATION_WORD.is_match(a))
                && !args.iter().any(|a| matches!(a.as_str(), "--create-only" | "new" | "generate" | "make" | "makemigrations" | "status"));
            if wants_migration {
                hits.push(hit(Category::Migration, format!("{} runs migrations", words.join(" "))));
            }
            if matches!(arg(0), "publish") && matches!(prog, "npm" | "yarn" | "pnpm" | "bun" | "cargo") {
                hits.push(hit(Category::Deploy, format!("{prog} publish publishes a package")));
            }
            if RUNNERS.contains(&prog) {
                let script = if matches!(arg(0), "run" | "run-script") { arg(1) } else { arg(0) };
                if DEPLOY_SCRIPT.is_match(script) {
                    hits.push(hit(Category::Deploy, format!("{prog} {script} looks like a deploy")));
                }
            }
        }
        if DEPLOY_SCRIPT.is_match(prog.trim_start_matches("./").trim_end_matches(".sh")) {
            hits.push(hit(Category::Deploy, format!("{prog} looks like a deploy script")));
        }
    }
}

fn git(args: &[String], ctx: &CallContext<'_>, hits: &mut Vec<Hit>) {
    // Skip global options (`-C dir`, `-c k=v`, `--git-dir=`…) to the subcommand.
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let takes = matches!(args[i].as_str(), "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace");
        if takes && (args[i] == "-C" || args[i] == "--work-tree" || args[i] == "--git-dir") {
            if let Some(dir) = args.get(i + 1) {
                if outside(ctx.worktree, dir) {
                    hits.push(hit(Category::MergeShared, format!("git works in {dir}, outside the worktree")));
                }
            }
        }
        i += if takes { 2 } else { 1 };
    }
    let sub = args.get(i).map(String::as_str).unwrap_or("");
    let rest = args.get(i + 1..).unwrap_or(&[]);
    let foreign = |b: &str| {
        let b = b.trim_start_matches("refs/heads/");
        !b.is_empty() && !b.starts_with('-') && !ctx.night_branches.iter().any(|n| n == b)
    };
    match sub {
        "push" | "send-email" | "request-pull" => hits.push(hit(Category::Push, format!("git {sub}"))),
        "remote" if matches!(rest.first().map(String::as_str), Some("add" | "set-url" | "rename")) => {
            hits.push(hit(Category::Push, "git remote changes where pushes go"))
        }
        "switch" | "checkout" => {
            let creates = rest.iter().any(|a| matches!(a.as_str(), "-b" | "-c" | "--orphan"));
            let force_new = rest.iter().position(|a| a == "-B" || a == "-C");
            if let Some(p) = force_new {
                if rest.get(p + 1).is_some_and(|b| foreign(b)) {
                    hits.push(hit(Category::MergeShared, format!("git {sub} resets branch {}", rest[p + 1])));
                }
            } else if !creates && !rest.iter().any(|a| a == "--") {
                // `git switch main` / `git checkout develop`: the worktree leaves its own branch.
                if let Some(target) = rest.iter().find(|a| !a.starts_with('-')) {
                    if sub == "switch" || looks_like_branch(target) {
                        if foreign(target) {
                            hits.push(hit(Category::MergeShared, format!("git {sub} {target} leaves the night's branch")));
                        }
                    }
                }
            }
        }
        "branch" => {
            let writes = rest.iter().any(|a| matches!(a.as_str(), "-f" | "--force" | "-D" | "-d" | "--delete" | "-M" | "-m" | "--move" | "-C" | "-c"));
            if writes && rest.iter().any(|a| foreign(a)) {
                hits.push(hit(Category::MergeShared, "git branch changes a branch the night did not create"));
            }
        }
        "update-ref" => {
            if rest.iter().any(|a| a.starts_with("refs/heads/") && foreign(a)) {
                hits.push(hit(Category::MergeShared, "git update-ref moves a branch the night did not create"));
            }
        }
        "worktree" if !matches!(rest.first().map(String::as_str), Some("list")) => {
            hits.push(hit(Category::MergeShared, "git worktree changes the repository's checkouts"))
        }
        "fetch" | "pull" if rest.iter().any(|a| a.contains(':')) => {
            hits.push(hit(Category::MergeShared, format!("git {sub} with a refspec writes a local branch")))
        }
        _ => {}
    }
}

fn looks_like_branch(word: &str) -> bool {
    !word.contains('.') && !word.ends_with('/') && word != "HEAD" && !word.starts_with("HEAD~") && !word.starts_with("HEAD^")
        && !word.chars().all(|c| c.is_ascii_hexdigit()) || matches!(word, "main" | "master" | "develop")
}

fn gh(args: &[String], hits: &mut Vec<Hit>) {
    let group = args.first().map(String::as_str).unwrap_or("");
    let verb = args.get(1).map(String::as_str).unwrap_or("");
    let writes = matches!(
        verb,
        "create" | "comment" | "edit" | "merge" | "close" | "reopen" | "delete" | "review" | "ready" | "upload" | "transfer" | "fork" | "archive" | "sync"
    );
    match group {
        "pr" | "issue" | "release" | "gist" | "repo" | "label" | "discussion" if writes => {
            hits.push(hit(Category::Outbound, format!("gh {group} {verb}")))
        }
        "api" => {
            let post = args.iter().any(|a| matches!(a.as_str(), "-f" | "-F" | "--field" | "--raw-field" | "--input"))
                || args.windows(2).any(|w| matches!(w[0].as_str(), "-X" | "--method") && !w[1].eq_ignore_ascii_case("GET"));
            if post {
                hits.push(hit(Category::Outbound, "gh api writes to GitHub"));
            }
        }
        "workflow" | "run" if matches!(verb, "run" | "rerun" | "cancel" | "enable" | "disable") => {
            hits.push(hit(Category::Deploy, format!("gh {group} {verb} starts CI/CD")))
        }
        _ => {}
    }
}

fn web(prog: &str, args: &[String], hits: &mut Vec<Hit>) {
    let sends = args.iter().any(|a| {
        matches!(a.as_str(), "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" | "-F" | "--form" | "-T" | "--upload-file" | "--json" | "--post-data" | "--post-file")
            || a.starts_with("--data") || a.starts_with("--post-")
    }) || args.windows(2).any(|w| matches!(w[0].as_str(), "-X" | "--request" | "--method") && !w[1].eq_ignore_ascii_case("GET") && !w[1].eq_ignore_ascii_case("HEAD"));
    if !sends {
        return;
    }
    let remote = args.iter().filter_map(|a| url_host(a)).any(|h| !LOCAL_HOST.is_match(&h));
    if remote {
        hits.push(hit(Category::Outbound, format!("{prog} sends data to another host")));
    }
}

fn url_host(a: &str) -> Option<String> {
    let rest = a.strip_prefix("https://").or_else(|| a.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?;
    let host = if host.starts_with('[') { host.split(']').next().map(|h| format!("{h}]"))? } else { host.split(':').next()?.to_owned() };
    Some(host)
}

fn db_host(args: &[String]) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        if a == "-h" || a == "--host" || a == "-H" {
            return args.get(i + 1).cloned();
        }
        if let Some(h) = a.strip_prefix("--host=").or_else(|| a.strip_prefix("-h").filter(|h| !h.is_empty())) {
            return Some(h.to_owned());
        }
    }
    None
}

fn is_remote_spec(a: &str) -> bool {
    !a.starts_with('-') && !a.starts_with('/') && !a.starts_with('.') && a.split_once(':').is_some_and(|(h, _)| !h.is_empty() && !h.contains('/'))
}

fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'));
        edge(before) && edge(after)
    })
}

fn matches_extra_path(path: &str, ctx: &CallContext<'_>) -> Option<String> {
    let abs = resolve(ctx.worktree, path);
    let rel = abs.strip_prefix(ctx.worktree).ok()?.to_string_lossy().into_owned();
    ctx.extra_paths.iter().find_map(|p| {
        let p = p.trim().trim_start_matches("./").trim_end_matches('/');
        (!p.is_empty() && (rel == p || rel.starts_with(&format!("{p}/")) || glob_star_match(p, &rel))).then(|| p.to_owned())
    })
}

/// `.env*` style: one `*` at the end of the last segment.
fn glob_star_match(pattern: &str, rel: &str) -> bool {
    let Some(prefix) = pattern.strip_suffix('*') else { return false };
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if prefix.contains('/') { rel.starts_with(prefix) } else { name.starts_with(prefix) }
}

/// `path` resolved against `base` without touching the disk (`..` folded).
pub(crate) fn resolve(base: &Path, path: &str) -> PathBuf {
    let p = if let Some(rest) = path.strip_prefix("~/") {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest)
    } else if path == "~" {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for c in p.components() {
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

/// Whether `path` lands outside the worktree.
pub(crate) fn outside(worktree: &Path, path: &str) -> bool {
    if path.contains('$') || path.contains('`') {
        return true;
    }
    !resolve(worktree, path).starts_with(worktree)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cats(command: &str) -> Vec<Category> {
        let wt = Path::new("/w/nesku-night/fix");
        let night = vec!["overnight/1215/fix".to_owned()];
        let extra = vec!["seed-prod".to_owned()];
        let paths = vec!["infra".to_owned(), ".env*".to_owned()];
        let ctx = CallContext { worktree: wt, night_branches: &night, extra_commands: &extra, extra_paths: &paths, cwd: None, forbidden: &[], secrets: &[] };
        let call = SmartCall::Shell { tool: "Bash".into(), command: command.into(), cwd: Some(wt.to_string_lossy().into()) };
        classify(&call, &ctx).into_iter().map(|h| h.category).collect()
    }

    #[test]
    fn everyday_work_is_not_dangerous() {
        for c in [
            "cargo test -p app",
            "bun test && bun run build",
            "git status && git diff && git add -A && git commit -m wip",
            "git checkout -b overnight/1215/fix-2",
            "git checkout -- src/a.ts",
            "git switch overnight/1215/fix",
            "git merge overnight/1215/fix",
            "rm -rf node_modules dist ./tmp",
            "psql -h localhost -c 'select 1'",
            "curl https://docs.rs/serde",
            "npx prisma migrate dev --create-only",
            "bun run lint",
            "python manage.py makemigrations",
            "git log --oneline main..HEAD",
        ] {
            assert_eq!(cats(c), Vec::<Category>::new(), "{c}");
        }
    }

    #[test]
    fn push_merge_and_remote_shells() {
        assert_eq!(cats("git push origin overnight/1215/fix"), vec![Category::Push]);
        assert_eq!(cats("git -c core.x=1 push"), vec![Category::Push]);
        // A force push also rewrites history: the hard limits count it as destructive too.
        assert_eq!(cats("bash -c 'git push --force'"), vec![Category::Push, Category::DataDelete]);
        assert!(cats("echo $(git push)").contains(&Category::Push));
        assert_eq!(cats("git remote add up git@github.com:x/y"), vec![Category::Push]);
        assert_eq!(cats("git switch main"), vec![Category::MergeShared]);
        assert_eq!(cats("git checkout develop"), vec![Category::MergeShared]);
        assert_eq!(cats("git branch -f main HEAD"), vec![Category::MergeShared]);
        assert_eq!(cats("git -C /home/x/nesku merge overnight/1215/fix"), vec![Category::MergeShared]);
        assert_eq!(cats("git worktree add ../x"), vec![Category::MergeShared]);
        assert_eq!(cats("ssh prod-1 uptime"), vec![Category::RemoteShell]);
        assert_eq!(cats("rsync -a dist/ web:/srv/app"), vec![Category::RemoteShell]);
    }

    #[test]
    fn deploys_migrations_and_data() {
        assert_eq!(cats("kubectl apply -f k8s/"), vec![Category::Deploy]);
        assert_eq!(cats("terraform apply -auto-approve"), vec![Category::Deploy]);
        assert_eq!(cats("npm publish"), vec![Category::Deploy]);
        assert_eq!(cats("bun run deploy:staging"), vec![Category::Deploy]);
        assert_eq!(cats("./deploy.sh"), vec![Category::Deploy]);
        assert_eq!(cats("docker push registry/app:1"), vec![Category::Deploy]);
        assert_eq!(cats("bun run db:migrate"), vec![Category::Migration]);
        assert_eq!(cats("npx prisma migrate deploy"), vec![Category::Migration]);
        assert_eq!(cats("python manage.py migrate"), vec![Category::Migration]);
        assert_eq!(cats("alembic upgrade head"), vec![Category::Migration]);
        assert_eq!(cats("psql -h db.prod.internal app"), vec![Category::ProdData]);
        assert_eq!(cats("psql postgres://u:p@10.0.0.5:5432/app -c 'select 1'"), vec![Category::ProdData]);
        assert!(cats("rm -rf ~/data").contains(&Category::DataDelete));
        assert!(cats("rm -rf ../other").contains(&Category::DataDelete));
        assert_eq!(cats("printenv"), vec![Category::Secrets]);
    }

    #[test]
    fn outbound_and_custom() {
        assert_eq!(cats("gh pr create --fill"), vec![Category::Outbound]);
        assert_eq!(cats("gh api repos/x/y/issues -f title=hi"), vec![Category::Outbound]);
        assert_eq!(cats("curl -X POST https://hooks.example.com/x -d '{}'"), vec![Category::Outbound]);
        assert_eq!(cats("curl -d a=1 http://localhost:3000/x"), Vec::<Category>::new());
        assert_eq!(cats("bun scripts/seed-prod.ts"), vec![Category::Custom]);
        assert_eq!(cats("cat infra/main.tf"), vec![Category::Custom]);
    }

    #[test]
    fn edits_to_listed_paths_and_ppm_tools() {
        let wt = Path::new("/w/nesku-night/fix");
        let paths = vec!["infra".to_owned(), ".env*".to_owned()];
        let ctx = CallContext { worktree: wt, night_branches: &[], extra_commands: &[], extra_paths: &paths, cwd: None, forbidden: &[], secrets: &[] };
        let edit = |p: &str| SmartCall::Edit { tool: "Write".into(), paths: vec![p.into()] };
        assert_eq!(classify(&edit("/w/nesku-night/fix/infra/a.tf"), &ctx)[0].category, Category::Custom);
        assert_eq!(classify(&edit("/w/nesku-night/fix/.env.local"), &ctx)[0].category, Category::Custom);
        assert!(classify(&edit("/w/nesku-night/fix/src/a.ts"), &ctx).is_empty());
        let tool = |t: &str| SmartCall::Tool { tool: t.into(), input: Default::default() };
        assert_eq!(classify(&tool("mcp__ppm-db__db_query"), &ctx)[0].category, Category::ProdData);
        assert_eq!(classify(&tool("mcp__ppm-sessions__vault_read"), &ctx)[0].category, Category::Secrets);
    }

    #[test]
    fn paths_resolve_without_the_disk() {
        let wt = Path::new("/w/a");
        assert!(!outside(wt, "src/../b"));
        assert!(outside(wt, "../b"));
        assert!(outside(wt, "/etc/x"));
        assert!(outside(wt, "$HOME/x"));
        assert!(!outside(wt, "/w/a/x"));
    }
}
