//! Shell hard-limit detection rules and tables.
//! Exact port of `src/services/smart-approval/hard-limit-shell-tables.ts` and
//! `src/services/smart-approval/hard-limit-shell.ts` (TS `76b70b9d1`).

use super::{
    pr_discussion::PR_API_COMMENT_PATH,
    shell_groups::{MARK_CLOSE, MARK_OPEN_INLINE, MARK_OPEN_SUBSHELL, MARK_TOO_DEEP, MARK_UNREADABLE},
    shell_launchers::{cmd_inner_commands, is_cmd_variable_program, is_comspec, started_process, WorkingDir},
    shell_nested_script::{nested_script, NestedScript, ScriptFolder},
    shell_path_anchor::{anchor, drive_of},
    shell_temp_paths::{
        expand_word, inside_temp, is_abs_like, lexical_resolve, shell_variables, ExpandedWord,
        ShellVar,
    },
    shell_words::{base_name, split_commands, Dialect, PS_UNREAD_CALL},
    js_re::{DOT, NOT_WS, WS, WS_CHARS},
    types::{has_secret_env_ref, is_secret_path, HardLimitCategory, HardLimitHit},
};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

// ---- Tables (hard-limit-shell-tables.ts) ----

pub(crate) static MESSAGE_HOSTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)hooks\.slack\.com|slack\.com/api|api\.telegram\.org|discord(?:app)?\.com/api|api\.twilio\.com|graph\.microsoft\.com|gmail\.googleapis\.com|api\.sendgrid\.com|api\.mailgun\.net|outlook\.office(?:365)?\.com|api\.zalo|graph\.facebook\.com").unwrap()
});

static MAIL_PROGRAMS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| HashSet::from(["sendmail", "mail", "mailx", "mutt", "msmtp", "swaks"]));

static MESSAGE_WORDS_CORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)slack|telegram|discord|whatsapp|zalo|teams|gmail|email|e-mail|sms|messenger")
        .unwrap()
});

static SEND_WORDS_CORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)send|post|reply|message|comment|chat|notify|dm").unwrap()
});

static SEND_API: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i-u)postMessage|sendMessage|send_message|post_message|chat\.post|chat_post|\.send\(|smtplib|sendmail|requests\.post|httpx\.post|urlopen\((?u:[^)])*data=|method{WS}*[:=]{WS}*["']POST"#
    ))
    .unwrap()
});

static INLINE_CODE_FLAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(-c|-e|--eval|-p|--print|-r)$").unwrap());

static SCRIPT_RUNNERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^(python3?|py|node|bun|deno|ruby|php|perl|curl|wget|https?|xh|pwsh|powershell|bash|sh|{DOT}+\.(py|js|ts|sh|rb|ps1))$"
    ))
    .unwrap()
});

static TEST_RUNNERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(test|jest|vitest|pytest|mocha|ava|tap|playwright)$").unwrap()
});

static DEPLOY: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("kubectl", Regex::new(r"^(apply|delete|rollout|scale|patch|replace|set|create|edit|drain|cordon)$").unwrap()),
        ("helm", Regex::new(r"^(install|upgrade|uninstall|rollback|delete)$").unwrap()),
        ("terraform", Regex::new(r"^(apply|destroy|import)$").unwrap()),
        ("tofu", Regex::new(r"^(apply|destroy)$").unwrap()),
        ("pulumi", Regex::new(r"^(up|destroy|update)$").unwrap()),
        ("fly", Regex::new(r"^(deploy|launch|scale|secrets)$").unwrap()),
        ("flyctl", Regex::new(r"^(deploy|launch|scale|secrets)$").unwrap()),
        ("firebase", Regex::new(r"^deploy$").unwrap()),
        ("wrangler", Regex::new(r"^(deploy|publish)$").unwrap()),
        ("serverless", Regex::new(r"^deploy$").unwrap()),
        ("sls", Regex::new(r"^deploy$").unwrap()),
        ("cdk", Regex::new(r"^(deploy|destroy)$").unwrap()),
        ("eb", Regex::new(r"^deploy$").unwrap()),
        ("railway", Regex::new(r"^up$").unwrap()),
        ("docker", Regex::new(r"^push$").unwrap()),
        ("podman", Regex::new(r"^push$").unwrap()),
        ("cargo", Regex::new(r"^publish$").unwrap()),
        ("gem", Regex::new(r"^push$").unwrap()),
        ("twine", Regex::new(r"^upload$").unwrap()),
    ]
});

static PUBLISHERS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| HashSet::from(["npm", "pnpm", "yarn", "bun"]));

/// A name that is a release branch by itself, as the first or last `/` part: `main`, `release/1.2`, `eu/prod`.
static RELEASE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(main|master|trunk|stable|prod|production|releases?|live)$").unwrap()
});
/// A release name with a version or a place joined to it: `release-1.2`, `prod2`, `production_us`, `eu-prod`.
/// `stable` counts only with a version (`stable-1.2`, `stable28`), so `stable-sort` stays a work branch.
static RELEASE_NAME_JOINED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(releases?|prod|production)([-_.]|[0-9])|^stable[-_.]?[0-9]|[-_.](prod|production)$").unwrap()
});
/// A folder whose branches are places to deploy to, so a joined name counts in the last part too: `env/prod-eu`.
static DEPLOY_FOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(envs?|environments?|deploy|deployments?)$").unwrap());

/// Whether a push to `name`, or a merge into it, may release: the one rule for Smart's hard limits and for signed
/// papers (ppm/89). Letter case and a leading `refs/heads/` do not matter.
/// Work branches are left alone: `product-page`, `live-preview-fix`, `feature/prod-config`; so are `staging`, `develop`
/// and `hotfix/x`, which reach users only through another merge. A name that starts like a release branch is taken for
/// one (`release-notes-fix`, `prod-config-fix`): a needless card costs less than an unseen release.
/// Known misses, no one spelling being usual: `v1.2`, `1.x`, `api-prod-eu`, `eu-prod2`, `eu-live`, `app-release`,
/// `main-v2`.
pub(crate) fn is_protected_branch(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_prefix("refs/").unwrap_or(&name);
    let name = name.strip_prefix("heads/").unwrap_or(name);
    let first = name.split('/').next().unwrap_or(name);
    let last = name.rsplit('/').next().unwrap_or(name);
    RELEASE_NAME.is_match(first)
        || RELEASE_NAME.is_match(last)
        || RELEASE_NAME_JOINED.is_match(first)
        || (DEPLOY_FOLDER.is_match(first) && RELEASE_NAME_JOINED.is_match(last))
}

static RELEASE_SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)deploy|release|publish|ship|rollout").unwrap());

static PRODUCTION_ARG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)^(prod|production|live)$").unwrap());

static ENV_FLAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(--env|--environment|--stage)$").unwrap());

pub(crate) static SQL_DESTRUCTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i-u)\b(drop{WS}+(table|database|schema|index|view|collection)|truncate{WS}+(table{WS}+)?["`\w]|delete{WS}+from{WS}+["`\w.\[]|alter{WS}+table{WS}+{NOT_WS}+{WS}+drop\b)"#
    ))
    .unwrap()
});

static SECRET_STORES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("security", Regex::new(r"^(find-generic-password|find-internet-password|dump-keychain)$").unwrap()),
        ("pass", Regex::new(r"^show$").unwrap()),
        ("op", Regex::new(r"^(read|item|document)$").unwrap()),
        ("bw", Regex::new(r"^(get|list)$").unwrap()),
        ("vault", Regex::new(r"^(read|kv)$").unwrap()),
        ("gpg", Regex::new(r"^(-d|--decrypt)$").unwrap()),
    ]
});

static CLOUD: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from(["aws", "gcloud", "az", "doctl", "hcloud", "linode-cli", "vultr-cli"])
});

static CLOUD_SPEND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(create|run-instances|launch|provision|deploy|scale|purchase|buy|start-instances|request-spot-instances)$").unwrap()
});

static CLOUD_DELETE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(delete|delete-[A-Za-z0-9_-]+|destroy|remove|rm|rb|purge|terminate-instances|terminate)$").unwrap()
});

pub(crate) static NESTED_SHELLS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(bash|sh|zsh|dash|ksh|fish|pwsh|powershell|cmd)$").unwrap()
});


pub(crate) static DELETE_PROGRAMS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "rm",
        "rmdir",
        "del",
        "erase",
        "rd",
        "remove-item",
        "ri",
        "shred",
        "unlink",
        "srm",
    ])
});

pub(crate) static PPM_PERMISSION_ROUTES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i-u)/permission-mode\b|/spec-approvals\b|sessions-collab/approvals|approval-rules|ai-approvals|/api/settings/ai\b|/api/projects/(?u:[^{WS_CHARS}/'"])+/settings|/api/assistant/settings|/api/feature-intros|/api/overnight/"#
    ))
    .unwrap()
});

/// PPM's own database files: TS's `ppm.db` / `ppm.<profile>.db` and ppm-rs's `ppm-rs.db` / `ppm-rs.<profile>.db`,
/// with their `-wal` / `-shm` siblings (the `\b` after `db` lets those through to the match).
static PPM_DB_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)ppm(?:-rs)?(?:\.[a-z0-9_-]+)?\.db\b").unwrap());

const MAX_NESTING: usize = 3;

static INTERPRETERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(python3?|py|node|bun|deno|ruby|php|perl|pwsh|powershell|bash|sh|zsh)$").unwrap()
});

static LIST_ONLY: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "ls",
        "dir",
        "test-path",
        "get-childitem",
        "gci",
        "stat",
        "test",
        "[",
        "tree",
        "which",
        "where",
    ])
});

static SEARCHES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    HashSet::from([
        "grep",
        "egrep",
        "fgrep",
        "rg",
        "findstr",
        "select-string",
        "sls",
    ])
});

/// Matches `re` bounded on both sides by non-ASCII-letter characters: `(?<![a-z])...(?![a-z])/i`.
fn has_ascii_letter_bounded(text: &str, re: &Regex) -> bool {
    let bytes = text.as_bytes();
    let mut offset = 0usize;
    while offset < text.len() {
        let Some(m) = re.find_at(text, offset) else {
            break;
        };
        let left_ok = m.start() == 0 || !bytes[m.start() - 1].is_ascii_alphabetic();
        let right_ok = m.end() == bytes.len() || !bytes[m.end()].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
        offset = text[m.start()..]
            .chars()
            .next()
            .map_or(text.len(), |c| m.start() + c.len_utf8());
    }
    false
}

fn read_words<'a>(prog: &str, args: &'a [String]) -> Vec<&'a str> {
    if LIST_ONLY.contains(prog) {
        return Vec::new();
    }
    if !SEARCHES.contains(prog) {
        return args.iter().map(String::as_str).collect();
    }
    let mut out = Vec::new();
    let mut pattern_seen = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a.eq_ignore_ascii_case("-e")
            || a.eq_ignore_ascii_case("--regexp")
            || a.eq_ignore_ascii_case("-pattern")
        {
            i += 2;
            pattern_seen = true;
            continue;
        }
        if a.starts_with('-') {
            out.push(a);
            i += 1;
            continue;
        }
        if !pattern_seen {
            pattern_seen = true;
            i += 1;
            continue;
        }
        out.push(a);
        i += 1;
    }
    out
}

fn points_to_temp(word: &str, vars: &HashMap<String, ShellVar>) -> bool {
    match expand_word(word, vars) {
        None => false,
        Some(ExpandedWord::Temp) => true,
        Some(ExpandedWord::Text(text)) => inside_temp(&text),
    }
}

fn isolated_ppm_home(vars: &HashMap<String, ShellVar>) -> bool {
    let Some(home) = vars.get("PPM_HOME").or_else(|| vars.get("ppm_home")) else {
        return false;
    };
    match home {
        ShellVar::Temp => true,
        ShellVar::Path(val) => inside_temp(val),
        ShellVar::Unknown => false,
    }
}

/// Lexical `path.relative(from, to)` over normalized `/` paths.
fn relative_path(from: &str, to: &str) -> String {
    let f = lexical_resolve(from);
    let t = lexical_resolve(to);
    let fold = |s: &str| if cfg!(windows) { s.to_lowercase() } else { s.to_owned() };
    let ff = fold(&f);
    let tf = fold(&t);
    if ff == tf {
        return String::new();
    }
    // Different Windows drives -> absolute target
    let f_drive = ff.as_bytes().get(1).copied() == Some(b':');
    let t_drive = tf.as_bytes().get(1).copied() == Some(b':');
    if f_drive && t_drive && ff.as_bytes()[0] != tf.as_bytes()[0] {
        return t;
    }
    let f_parts: Vec<&str> = ff.split('/').filter(|s| !s.is_empty()).collect();
    let t_orig_parts: Vec<&str> = t.split('/').filter(|s| !s.is_empty()).collect();
    let t_fold_parts: Vec<&str> = tf.split('/').filter(|s| !s.is_empty()).collect();
    let mut common = 0usize;
    while common < f_parts.len()
        && common < t_fold_parts.len()
        && f_parts[common] == t_fold_parts[common]
    {
        common += 1;
    }
    let mut out: Vec<&str> = Vec::new();
    for _ in common..f_parts.len() {
        out.push("..");
    }
    for part in &t_orig_parts[common..] {
        out.push(part);
    }
    out.join("/")
}

fn path_dirname(p: &str) -> String {
    let norm = lexical_resolve(p);
    match norm.rfind('/') {
        None => ".".into(),
        Some(0) => "/".into(),
        Some(idx) => {
            let head = &norm[..idx];
            if head.len() == 2 && head.as_bytes()[1] == b':' {
                format!("{head}/")
            } else {
                head.to_owned()
            }
        }
    }
}

fn path_basename(p: &str) -> String {
    let norm = lexical_resolve(p);
    norm.rsplit('/').next().unwrap_or("").to_owned()
}

/// `~`, `~/x`, and also `~-` (the previous folder), `~+` and `~user`: never a name inside the project, in every shell
/// (Git's tools started from cmd expand `~` themselves).
fn is_home_tilde(target: &str, _dialect: Dialect) -> bool {
    target.starts_with('~')
}

/// Bash's brace expansion of one `{a,b}` group (repeated for further groups), at most 32 words; `None` when a
/// group is malformed or a sequence (`{1..9}`), which is then judged unknown.
fn expand_braces(word: &str) -> Option<Vec<String>> {
    let Some(open) = word.find('{') else {
        return Some(vec![word.to_owned()]);
    };
    let close = open + word[open..].find('}')?;
    let inner = &word[open + 1..close];
    if inner.contains('{') || inner.contains("..") || !inner.contains(',') {
        return None;
    }
    let mut out = Vec::new();
    for alt in inner.split(',') {
        for tail in expand_braces(&word[close + 1..])? {
            let expanded = format!("{}{alt}{tail}", &word[..open]);
            // Bash drops a word that expands to nothing: `{,src}` is just `src`.
            if expanded.is_empty() {
                continue;
            }
            out.push(expanded);
            if out.len() > 32 {
                return None;
            }
        }
    }
    Some(out)
}

fn scratch_path(target: &str, base: Option<&str>, project_root: Option<&str>, dialect: Dialect) -> bool {
    // Only a plain path can be a scratch delete: a pattern, a brace or `..` (`x{,/../../..}`) may reach past the temp
    // folder once the shell expands it.
    if is_home_tilde(target, dialect)
        || target.contains(['*', '?', '[', '{', '}'])
        || target.split(['/', '\\']).any(|seg| seg == "..")
    {
        return false;
    }
    // Git Bash's `/tmp` is a mount of the user's temp folder, not a folder on the shell's drive, so bash's rooted
    // paths are judged as written; PowerShell's and cmd's `\tmp` is on the shell's drive.
    let abs = if dialect == Dialect::Bash && is_abs_like(target) {
        target.to_owned()
    } else {
        match anchor(base, target, dialect) {
            Some(a) => a,
            None => return false,
        }
    };
    if !inside_temp(&abs) {
        return false;
    }
    let Some(root) = project_root else {
        return true;
    };
    let down = relative_path(root, &abs);
    let up = relative_path(&abs, root);
    let inside = down.is_empty() || (!down.starts_with("..") && !is_abs_like(&down));
    let holds = !up.starts_with("..") && !is_abs_like(&up);
    !inside && !holds
}

fn inside_sibling_copy(abs: &str, project_root: &str) -> bool {
    let project = lexical_resolve(project_root);
    let rel = relative_path(&path_dirname(&project), abs);
    if rel.is_empty() || rel.starts_with("..") || is_abs_like(&rel) {
        return false;
    }
    let mut parts = rel.split(['/', '\\']);
    let sibling = parts.next().unwrap_or("");
    let first = parts.next().unwrap_or("");
    let prefix = format!("{}-", path_basename(&project));
    sibling.starts_with(&prefix) && !first.is_empty() && !first.eq_ignore_ascii_case(".git")
}

fn deletes_outside(target: &str, base: Option<&str>, project_root: Option<&str>, dialect: Dialect) -> bool {
    let Some(root) = project_root else {
        return true;
    };
    if target.contains('$')
        || target.contains('`')
        || target.contains('%')
        || (dialect == Dialect::Cmd && target.contains('!'))
        // PowerShell's splat `@p` passes a hashtable of parameters (its `Path` among them).
        || (dialect == Dialect::PowerShell && target.starts_with('@'))
        || is_home_tilde(target, dialect)
    {
        return true;
    }
    if dialect == Dialect::Bash && target.contains('{') {
        // `x{,/../../..}` expands to `x` and `x/../../..`: each is judged.
        return match expand_braces(target) {
            Some(words) if words.is_empty() => false,
            Some(words) if words.len() > 1 || words[0] != target => {
                words.iter().any(|w| deletes_outside(w, base, project_root, dialect))
            }
            _ => true,
        };
    }
    let mut path = target.to_owned();
    if let Some(glob_idx) = path.find(['*', '?', '[', '{']) {
        // `src/*/../../..` climbs out after the pattern.
        if path[glob_idx..].contains("..") {
            return true;
        }
        let head = &path[..glob_idx];
        let cut = head.rfind(['/', '\\']);
        path = match cut {
            Some(c) => head[..=c].to_owned(),
            None => ".".to_owned(),
        };
    }
    // `C:..` and `\x` are judged where the shell's folder puts them; unknown is outside.
    let Some(abs) = anchor(base, &path, dialect) else {
        return true;
    };
    if inside_sibling_copy(&abs, root) {
        return false;
    }
    let rel = relative_path(root, &abs);
    if rel.is_empty() || rel.starts_with("..") || is_abs_like(&rel) {
        return true;
    }
    static DOT_GIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)^\.git([/\\]|$)").unwrap());
    DOT_GIT.is_match(&rel)
}

fn git_args(words: &[String]) -> &[String] {
    let mut i = 1usize;
    while i < words.len() && words[i].starts_with('-') {
        let takes_val = matches!(
            words[i].as_str(),
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--exec-path"
                | "--config-env"
        );
        i += if takes_val { 2 } else { 1 };
    }
    if i < words.len() {
        &words[i..]
    } else {
        &[]
    }
}

pub(crate) fn shell_hard_limits(
    command: &str,
    project_root: Option<&str>,
    cwd: Option<&str>,
    powershell: bool,
) -> Vec<HardLimitHit> {
    let dialect = if powershell { Dialect::PowerShell } else { Dialect::Bash };
    let base: Option<String> = cwd
        .or(project_root)
        .map(str::to_owned)
        .or_else(|| std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()));
    shell_hard_limits_inner(command, project_root, base, dialect, 0)
}

/// `base` is the folder the shell is in, `None` once it cannot be known (`cd $X`); a nested shell starts there, so an
/// unknown folder stays unknown inside `bash -c '…'`.
fn shell_hard_limits_inner(
    command: &str,
    project_root: Option<&str>,
    mut base: Option<String>,
    dialect: Dialect,
    depth: usize,
) -> Vec<HardLimitHit> {
    let mut hits: Vec<HardLimitHit> = Vec::new();
    let mut add = |category: HardLimitCategory, reason: String| {
        if !hits.iter().any(|h| h.category == category) {
            hits.push(HardLimitHit { category, reason });
        }
    };
    // Judges a command another runs (a nested shell's script, `eval`, `Start-Process`). Past `MAX_NESTING` it is not
    // split any further, so it fails closed.
    let nest = |add: &mut dyn FnMut(HardLimitCategory, String), script: &str, base: Option<String>, nested: Dialect| {
        if depth >= MAX_NESTING {
            add(
                HardLimitCategory::Destructive,
                "it nests shells deeper than can be checked".into(),
            );
            return;
        }
        for h in shell_hard_limits_inner(script, project_root, base, nested, depth + 1) {
            add(h.category, h.reason);
        }
    };

    if MESSAGE_HOSTS.is_match(command) {
        add(HardLimitCategory::Message, "it calls a messaging service".into());
    }
    // Commands longer than this are not split: they fail closed.
    const MAX_COMMAND_LEN: usize = 256 * 1024;
    if command.len() > MAX_COMMAND_LEN {
        add(HardLimitCategory::Destructive, "it is too long to check".into());
        return hits;
    }
    // PowerShell deleting or running code through .NET, a member named by a string or a variable, or a script block
    // built from text: no command name or path to judge.
    static DOTNET_CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)delete|\.\s*invoke\s*\(|invokescript|addscript|\[scriptblock\]|::\s*(create|invoke\w*|move\w*|replace)\s*\(|\.\s*\$\w+\s*\(|\.\s*['"][^'"]*['"]\s*\("#,
        )
        .unwrap()
    });
    // PowerShell reads the curly quotes ‘ ’ ‚ ‛ “ ” „ as quotes; the splitter does not.
    if dialect == Dialect::PowerShell
        && (DOTNET_CALL.is_match(command) || command.contains(['\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}', '\u{201c}', '\u{201d}', '\u{201e}']))
    {
        add(
            HardLimitCategory::Destructive,
            "it runs .NET code or uses quoting that cannot be checked".into(),
        );
    }
    if SQL_DESTRUCTIVE.is_match(command) {
        add(
            HardLimitCategory::Destructive,
            "it drops, truncates or deletes from a table".into(),
        );
    }
    let vars = shell_variables(command);
    if has_secret_env_ref(command) {
        add(
            HardLimitCategory::Secrets,
            "it reads a secret from the environment".into(),
        );
    }
    if PPM_PERMISSION_ROUTES.is_match(command) {
        add(
            HardLimitCategory::Permissions,
            "it calls PPM's own approval or permission settings".into(),
        );
    }

    static PUSH_FORCE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(-f|--force|--force-with-lease{DOT}*|--force-if-includes|--mirror|--delete|-d|--prune)$"
        ))
        .unwrap()
    });
    static CLEAN_FORCE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)^-[a-z]*f").unwrap());
    static ENV_EQ_PROD_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)^--(env|environment|stage)=(prod|production|live)$").unwrap());
    static GH_METHOD_FLAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(-X|--method)$").unwrap());
    static GH_WRITE_METHOD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)^(POST|PATCH|PUT|DELETE)$").unwrap());
    static GH_WRITE_FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(-f|-F|--field|--raw-field|--input)$|^--(raw-)?field=").unwrap());
    static MUTATION_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)\bmutation\b").unwrap());
    // cmd's switches (`/s`, `/a:h`, `/s/q`, and Git Bash's `//s`). Only cmd has them: in bash `/e` is the folder `/e`,
    // and in PowerShell `/w` is `\w` on the current drive.
    static CMD_SWITCH_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)^(//?[a-z](:[-a-z]+)?)+$").unwrap());
    static DB_WIPE_ARG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^db:(drop|reset|purge|schema:load)$").unwrap());
    static APPROVAL_PERM_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i-u)approval|permission").unwrap());
    let is_switch = |a: &str| dialect == Dialect::Cmd && CMD_SWITCH_RE.is_match(a);

    let commands = split_commands(command, dialect)
        .into_iter()
        .flat_map(|words| if dialect == Dialect::Cmd { cmd_inner_commands(words) } else { vec![words] });
    // The folder before each open group, and whether the group's folder changes stay inside it (a subshell).
    let mut groups: Vec<(Option<String>, bool)> = Vec::new();
    for mut words in commands {
        match words.first().map(String::as_str) {
            Some(MARK_OPEN_SUBSHELL) => {
                groups.push((base.clone(), true));
                continue;
            }
            Some(MARK_OPEN_INLINE) => {
                groups.push((base.clone(), false));
                continue;
            }
            Some(MARK_CLOSE) => {
                // A subshell's folder is gone after it; a PowerShell block may or may not have run, so a folder it
                // changed is unknown after it.
                if let Some((before, subshell)) = groups.pop() {
                    if subshell {
                        base = before;
                    } else if base != before {
                        base = None;
                    }
                }
                continue;
            }
            Some(MARK_TOO_DEEP) => {
                add(
                    HardLimitCategory::Destructive,
                    "it nests commands deeper than can be checked".into(),
                );
                continue;
            }
            Some(MARK_UNREADABLE) => {
                add(
                    HardLimitCategory::Destructive,
                    "it uses shell syntax that cannot be checked".into(),
                );
                continue;
            }
            _ => {}
        }
        if words.first().is_some_and(|p| is_comspec(p, dialect)) {
            words[0] = "cmd".into();
        }
        let prog = words.first().map(String::as_str).unwrap_or("");
        let sub = words.get(1).map(String::as_str).unwrap_or("");
        let rest = if words.len() > 2 { &words[2..] } else { &[] };
        let args = if words.len() > 1 { &words[1..] } else { &[] };
        let joined = words.join(" ");

        // Secret path in non-listing / non-pattern / non-temp words.
        let mut named: Vec<&str> = Vec::with_capacity(args.len() + 1);
        named.push(prog);
        named.extend(read_words(prog, args));
        if named
            .into_iter()
            .filter(|w| !points_to_temp(w, &vars))
            .any(|w| is_secret_path(&format!(" {w} ")))
        {
            add(
                HardLimitCategory::Secrets,
                "it names a file that holds secrets".into(),
            );
        }

        if dialect == Dialect::Cmd && is_cmd_variable_program(prog) {
            add(
                HardLimitCategory::Destructive,
                "it runs a program named by a variable, which cannot be checked".into(),
            );
        }

        // A program the command does not name (`$R`, `$(…)`, `` `…` ``, `& ('Remove'+'-Item')`) run on a path written
        // out that lies outside the project is judged like a delete there.
        // A program the command does not spell out (bash's `$R`, `$(…)`, `` `…` ``, a leftover option such as `-c`;
        // PowerShell's `& $x`, `& (…)`) cannot be judged, whatever its arguments.
        let unnamed_program = match dialect {
            Dialect::Bash => prog.starts_with(['$', '-']) || prog.contains(['`', '\\']),
            Dialect::PowerShell => prog == PS_UNREAD_CALL,
            Dialect::Cmd => false,
        };
        if unnamed_program {
            add(
                HardLimitCategory::Destructive,
                "it runs a program it cannot read".into(),
            );
        }
        // Programs that run a command given as text or as their arguments: what they run cannot be read when it is a
        // shell (`xargs sh -c …`, `find … -exec sh -c …`), and `watch`, `su -c`, `script -c` always run text.
        let runs_shell = |w: &String| NESTED_SHELLS.is_match(&base_name(w)) || matches!(base_name(w).as_str(), "eval" | "xargs");
        let runner_runs_shell = (prog == "xargs" && args.iter().any(runs_shell))
            || (prog == "find"
                && args.iter().enumerate().any(|(i, a)| {
                    matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") && args.get(i + 1).is_some_and(runs_shell)
                }))
            || (matches!(prog, "watch" | "su" | "script") && !args.is_empty());
        if runner_runs_shell {
            add(
                HardLimitCategory::Destructive,
                "it runs a shell command that cannot be read".into(),
            );
        }
        // Bash expands a program written as a pattern (`{rm,-rf,/x}`, `r?`): what runs cannot be read.
        // `{` and `}` alone open and close a group of commands; `[`/`[[` are tests.
        if dialect == Dialect::Bash && prog.contains(['{', '}', '*', '?', '[']) && !matches!(prog, "[" | "[[" | "{" | "}") {
            add(
                HardLimitCategory::Destructive,
                "its program is a pattern the shell expands".into(),
            );
        }

        if matches!(prog, "popd" | "pop-location") {
            base = None;
            continue;
        }
        if dialect != Dialect::Bash && prog.len() == 2 && prog.ends_with(':') && prog.as_bytes()[0].is_ascii_alphabetic() {
            // `D:` alone moves to drive D's current folder: the same folder on the same drive, unknown on another.
            let same = base.as_deref().and_then(drive_of).is_some_and(|d| d.eq_ignore_ascii_case(&(prog.as_bytes()[0] as char)));
            if !same {
                base = None;
            }
            continue;
        }
        if matches!(prog, "cd" | "pushd" | "chdir" | "set-location" | "sl" | "push-location") {
            let to = args.iter().find(|a| !a.starts_with('-') && !is_switch(a.as_str()));
            // cmd's `cd D:\x` without `/d` sets drive D's folder but stays on the current drive.
            let stays = dialect == Dialect::Cmd
                && prog != "pushd"
                && prog != "push-location"
                && !args.iter().any(|a| a.eq_ignore_ascii_case("/d") || a.eq_ignore_ascii_case("//d"));
            base = match to {
                None => None,
                Some(t)
                    if t.contains('$')
                        || t.contains('`')
                        || t.contains('~')
                        || t.contains('%')
                        || (dialect == Dialect::Cmd && t.contains('!')) =>
                {
                    None
                }
                Some(t) => {
                    let moved = anchor(base.as_deref(), t, dialect);
                    let other_drive = |m: &str| {
                        let d = |p: &str| p.as_bytes().get(..2).filter(|b| b[1] == b':').map(|b| b[0].to_ascii_lowercase());
                        base.as_deref().and_then(d).is_some_and(|bd| d(m).is_some_and(|md| md != bd))
                    };
                    match moved {
                        Some(m) if stays && other_drive(&m) => base.clone(),
                        m => m,
                    }
                }
            };
            continue;
        }

        // A nested shell's script, `eval`, `Invoke-Expression` and `forfiles /c`, each split by its own quoting:
        // PowerShell and cmd keep `\` as a path separator, or `cmd /c rd /s /q C:\Users\bob` reads as `C:Usersbob`, a
        // name inside the project; cmd also has no `'` quote and escapes with `^`.
        match nested_script(prog, args, dialect) {
            NestedScript::None => {}
            NestedScript::Script { script, dialect: nested, folder } => {
                let script_base = match folder {
                    ScriptFolder::Same => base.clone(),
                    ScriptFolder::At(dir) => anchor(base.as_deref(), &dir, dialect),
                    ScriptFolder::Unknown => None,
                };
                nest(&mut add, &script, script_base, nested);
            }
            NestedScript::Unreadable(reason) => add(HardLimitCategory::Destructive, reason.into()),
        }
        // PowerShell's `Start-Process` (`start`, `saps`) runs its file with its argument list.
        if dialect == Dialect::PowerShell && matches!(prog, "start-process" | "start" | "saps") {
            if let Some(started) = started_process(args) {
                if !started.readable {
                    add(
                        HardLimitCategory::Destructive,
                        "Start-Process runs a program or script it does not spell out".into(),
                    );
                }
                let started_base = match &started.working_dir {
                    WorkingDir::Same => base.clone(),
                    WorkingDir::At(wd) => anchor(base.as_deref(), wd, dialect),
                    WorkingDir::Unknown => None,
                };
                nest(&mut add, &started.line, started_base, started.dialect);
            }
        }

        // Messages to people.
        if MAIL_PROGRAMS.contains(prog) {
            add(HardLimitCategory::Message, format!("{prog} sends mail"));
        }
        let test_run = TEST_RUNNERS.is_match(sub)
            || args
                .iter()
                .any(|a| TEST_RUNNERS.is_match(a) || a == "--test");
        if SCRIPT_RUNNERS.is_match(prog) && !test_run {
            let code_at = args.iter().position(|a| INLINE_CODE_FLAG.is_match(a));
            let inline = code_at
                .and_then(|idx| args.get(idx + 1))
                .map(String::as_str)
                .unwrap_or("");
            let mut argv_parts: Vec<&str> = Vec::with_capacity(args.len() + 1);
            argv_parts.push(prog);
            for (idx, a) in args.iter().enumerate() {
                if code_at.is_some_and(|c| idx == c + 1) {
                    continue;
                }
                argv_parts.push(a.as_str());
            }
            let argv = argv_parts.join(" ");
            let argv_sends = has_ascii_letter_bounded(&argv, &MESSAGE_WORDS_CORE)
                && has_ascii_letter_bounded(&argv, &SEND_WORDS_CORE);
            let inline_sends = has_ascii_letter_bounded(inline, &MESSAGE_WORDS_CORE)
                && SEND_API.is_match(inline);
            if argv_sends || inline_sends {
                add(
                    HardLimitCategory::Message,
                    "it looks like it sends a message".into(),
                );
            }
        }

        if prog == "gh" {
            let r0 = rest.first().map(String::as_str).unwrap_or("");
            if sub == "issue" && r0 == "create" {
                add(
                    HardLimitCategory::Message,
                    "gh issue create writes where other people read it".into(),
                );
            }
            let writes = (args.iter().any(|a| GH_METHOD_FLAG.is_match(a))
                && args.iter().any(|a| GH_WRITE_METHOD.is_match(a)))
                || args.iter().any(|a| GH_WRITE_FIELD.is_match(a));
            let graphql_read = r0 == "graphql" && !MUTATION_RE.is_match(&joined);
            let pr_comment = rest.iter().any(|a| PR_API_COMMENT_PATH.is_match(a));
            if sub == "api" && writes && !graphql_read && !pr_comment {
                add(HardLimitCategory::Message, "gh api writes to GitHub".into());
            }
            if sub == "release" && r0 == "create" {
                add(
                    HardLimitCategory::Production,
                    "gh release create publishes a release".into(),
                );
            }
            if matches!(sub, "repo" | "release") && r0 == "delete" {
                add(
                    HardLimitCategory::Destructive,
                    format!("gh {sub} delete cannot be undone"),
                );
            }
            if sub == "auth" && r0 == "token" {
                add(
                    HardLimitCategory::Secrets,
                    "gh auth token prints a GitHub token".into(),
                );
            }
        }

        // Production.
        for (name, verbs) in DEPLOY.iter() {
            if prog == *name {
                if let Some(matched) = args.iter().find(|w| verbs.is_match(w)) {
                    add(
                        HardLimitCategory::Production,
                        format!("{prog} {matched} changes a deployment or publishes"),
                    );
                }
            }
        }
        if PUBLISHERS.contains(prog) && args.iter().any(|a| a == "publish") {
            add(
                HardLimitCategory::Production,
                format!("{prog} publish releases a package"),
            );
        }
        if matches!(prog, "vercel" | "netlify") && args.iter().any(|a| a.starts_with("--prod")) {
            add(
                HardLimitCategory::Production,
                format!("{prog} deploys to production"),
            );
        }
        if prog == "gcloud" && args.iter().any(|a| a == "deploy") {
            add(HardLimitCategory::Production, "gcloud deploy".into());
        }
        let env_production = args.iter().enumerate().any(|(i, a)| {
            (i > 0 && ENV_FLAG.is_match(&args[i - 1]) && PRODUCTION_ARG.is_match(a))
                || ENV_EQ_PROD_RE.is_match(a)
        });
        let script = if INTERPRETERS.is_match(prog) { sub } else { prog };
        if env_production
            || (RELEASE_SCRIPT.is_match(script) && args.iter().any(|a| PRODUCTION_ARG.is_match(a)))
        {
            add(
                HardLimitCategory::Production,
                "it runs against production".into(),
            );
        }

        // Deletes that are hard to get back.
        if prog == "git" {
            let g = git_args(&words);
            let gsub = g.first().map(String::as_str).unwrap_or("");
            let grest = if g.len() > 1 { &g[1..] } else { &[] };
            if gsub == "push" {
                let refs: Vec<&str> = grest
                    .iter()
                    .map(String::as_str)
                    .filter(|a| !a.starts_with('-'))
                    .collect();
                if grest.iter().any(|a| PUSH_FORCE_RE.is_match(a))
                    || refs.iter().any(|r| r.starts_with('+') || r.starts_with(':'))
                {
                    add(
                        HardLimitCategory::Destructive,
                        "a forced or deleting push rewrites what others have".into(),
                    );
                }
                let pushes_protected = refs.get(1..).unwrap_or(&[]).iter().any(|r| {
                    let dst = r.rsplit(':').next().unwrap_or(r);
                    is_protected_branch(dst)
                });
                if pushes_protected
                    || grest.iter().any(|a| a == "--tags" || a == "--all")
                {
                    add(
                        HardLimitCategory::Production,
                        "it pushes to a release branch".into(),
                    );
                }
            }
            if gsub == "reset" && grest.iter().any(|a| a == "--hard") {
                add(
                    HardLimitCategory::Destructive,
                    "git reset --hard throws away uncommitted work".into(),
                );
            }
            if gsub == "clean"
                && grest
                    .iter()
                    .any(|a| CLEAN_FORCE_RE.is_match(a) || a == "--force")
            {
                add(
                    HardLimitCategory::Destructive,
                    "git clean -f deletes untracked files for good".into(),
                );
            }
            if gsub == "credential" && grest.first().map(String::as_str) == Some("fill") {
                add(
                    HardLimitCategory::Secrets,
                    "git credential fill prints a stored password".into(),
                );
            }
        }

        // `robocopy <empty> <dest> /MIR` (or `/PURGE`) deletes what `<dest>` holds beyond the source.
        // `/MOVE` (`/MOV`) deletes the source once copied.
        let robocopy_switch = |names: &[&str]| {
            prog == "robocopy"
                && args.iter().any(|a| names.contains(&a.to_ascii_lowercase().trim_start_matches(['/', '-'])))
        };
        let robocopy_mirror = robocopy_switch(&["mir", "purge"]);
        let robocopy_move = robocopy_switch(&["move", "mov"]);
        if DELETE_PROGRAMS.contains(prog) || robocopy_mirror || robocopy_move {
            let targets: Vec<&str> = if robocopy_mirror || robocopy_move {
                let positional: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with(['/', '-'])).collect();
                let mut t = Vec::new();
                if robocopy_move {
                    t.extend(positional.first().copied());
                }
                if robocopy_mirror {
                    t.extend(positional.get(1).copied());
                }
                t
            } else {
                args.iter()
                    .map(String::as_str)
                    .filter_map(|a| {
                        // `-Path:C:\x` and `-LiteralPath:C:\x` name a target; any other `-…` is a parameter.
                        if let Some((name, value)) = a.split_once(':').filter(|_| a.starts_with('-')) {
                            let name = name.to_ascii_lowercase();
                            let path_param = name.len() >= 2
                                && ["-path", "-literalpath", "-pspath", "-lp"].iter().any(|p| p.starts_with(name.as_str()));
                            return path_param.then_some(value);
                        }
                        (!a.starts_with('-') && !is_switch(a)).then_some(a)
                    })
                    .collect()
            };
            let outside = targets.iter().any(|t| {
                let Some(expanded) = expand_word(t, &vars) else {
                    return true;
                };
                match expanded {
                    ExpandedWord::Temp => false,
                    ExpandedWord::Text(text) => {
                        if scratch_path(&text, base.as_deref(), project_root, dialect) {
                            false
                        } else {
                            deletes_outside(&text, base.as_deref(), project_root, dialect)
                        }
                    }
                }
            });
            if targets.is_empty() || outside {
                add(
                    HardLimitCategory::Destructive,
                    format!("{prog} deletes outside the project or its history"),
                );
            }
        }

        if prog == "find"
            && (args.iter().any(|a| a == "-delete")
                || args.iter().enumerate().any(|(i, a)| {
                    matches!(a.as_str(), "-exec" | "-execdir" | "-ok")
                        && args
                            .get(i + 1)
                            .is_some_and(|next| DELETE_PROGRAMS.contains(base_name(next).as_str()))
                }))
        {
            let stop = args
                .iter()
                .position(|a| a.starts_with('-') || a.starts_with('(') || a.starts_with('!'))
                .unwrap_or(0);
            let starts: Vec<&str> = if stop > 0 {
                args[..stop].iter().map(String::as_str).collect()
            } else {
                vec!["."]
            };
            if starts
                .into_iter()
                .any(|t| deletes_outside(t, base.as_deref(), project_root, dialect))
            {
                add(
                    HardLimitCategory::Destructive,
                    "find deletes outside the project".into(),
                );
            }
        }

        if prog == "xargs"
            && args
                .iter()
                .any(|a| DELETE_PROGRAMS.contains(base_name(a).as_str()))
        {
            add(
                HardLimitCategory::Destructive,
                "xargs deletes whatever it is handed".into(),
            );
        }

        if matches!(prog, "docker" | "podman") {
            let r0 = rest.first().map(String::as_str).unwrap_or("");
            if (sub == "volume" && matches!(r0, "rm" | "prune")) || (sub == "system" && r0 == "prune")
            {
                add(
                    HardLimitCategory::Destructive,
                    format!("{prog} {sub} {r0} deletes data"),
                );
            }
        }

        if prog == "dropdb"
            || (prog == "redis-cli"
                && args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("flushall") || a.eq_ignore_ascii_case("flushdb")))
        {
            add(
                HardLimitCategory::Destructive,
                format!("{prog} deletes a database"),
            );
        }

        if (prog == "aws" && sub == "s3" && matches!(rest.first().map(String::as_str), Some("rm" | "rb")))
            || (prog == "gsutil" && matches!(sub, "rm" | "rb"))
        {
            add(
                HardLimitCategory::Destructive,
                "it deletes cloud storage".into(),
            );
        }

        if CLOUD.contains(prog) && args.iter().any(|a| CLOUD_DELETE.is_match(a)) {
            add(
                HardLimitCategory::Destructive,
                format!("{prog} deletes cloud resources"),
            );
        }

        let prisma_wipe = prog == "prisma"
            && ((sub == "migrate" && rest.first().map(String::as_str) == Some("reset"))
                || (sub == "db"
                    && rest
                        .iter()
                        .any(|a| a == "--force-reset" || a == "--accept-data-loss")));
        let rails_wipe = args.iter().any(|a| DB_WIPE_ARG.is_match(a));
        let django_wipe = args.iter().any(|a| a == "flush")
            && words.iter().any(|w| w.ends_with("manage.py"));
        if prisma_wipe || rails_wipe || django_wipe {
            add(HardLimitCategory::Destructive, "it wipes a database".into());
        }

        // Money and secrets.
        if prog == "printenv" || (prog == "env" && words.len() == 1) {
            add(
                HardLimitCategory::Secrets,
                format!("{prog} prints the environment"),
            );
        }
        for (name, verbs) in SECRET_STORES.iter() {
            if prog == *name && verbs.is_match(sub) {
                add(
                    HardLimitCategory::Secrets,
                    format!("{prog} {sub} reads a secret store"),
                );
            }
        }
        if (prog == "aws" && sub == "secretsmanager")
            || (prog == "gcloud"
                && args.iter().any(|a| a == "secrets")
                && args.iter().any(|a| a == "access"))
            || (prog == "kubectl"
                && sub == "get"
                && matches!(rest.first().map(String::as_str), Some("secret" | "secrets")))
        {
            add(
                HardLimitCategory::Secrets,
                "it reads a cloud secret".into(),
            );
        }
        if CLOUD.contains(prog) && args.iter().any(|a| CLOUD_SPEND.is_match(a)) {
            add(
                HardLimitCategory::Money,
                format!("{prog} creates resources that cost money"),
            );
        }
        if prog == "stripe"
            && args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "charges"
                        | "payment_intents"
                        | "invoices"
                        | "refunds"
                        | "payouts"
                        | "transfers"
                )
            })
        {
            add(HardLimitCategory::Money, "stripe moves money".into());
        }

        // What an AI may do: PPM's own CLI and database.
        if prog == "ppm"
            && !isolated_ppm_home(&vars)
            && ((sub == "chat" && rest.first().map(String::as_str) == Some("mode"))
                || (sub == "config"
                    && matches!(
                        rest.first().map(String::as_str),
                        Some("set" | "unset" | "reset" | "import" | "edit")
                    ))
                || (matches!(sub, "project" | "projects")
                    && rest.iter().any(|a| a == "settings")
                    && rest
                        .iter()
                        .any(|a| matches!(a.as_str(), "set" | "unset" | "patch" | "reset")))
                || args.iter().any(|a| APPROVAL_PERM_RE.is_match(a)))
        {
            add(
                HardLimitCategory::Permissions,
                format!("ppm {sub} changes what an AI may do"),
            );
        }
        if matches!(prog, "sqlite" | "sqlite3")
            && args
                .iter()
                .any(|a| PPM_DB_FILE.is_match(a) && !points_to_temp(a, &vars))
        {
            add(
                HardLimitCategory::Permissions,
                "it opens PPM's own database".into(),
            );
        }
    }

    hits
}

#[cfg(test)]
mod tests {
    use super::super::shell_temp_paths::is_abs_like_on;

    /// Windows: a path rooted on the current drive (`\x`, `/x`), a drive path and a UNC path are absolute, as Node's
    /// win32 `isAbsolute` says. Rust's `Path::is_absolute` called the first two relative.
    #[test]
    fn windows_rooted_paths_are_absolute() {
        for p in [r"\Users\bob\stuff", "/var/lib/build", "/", r"\", r"C:\Users\bob", "C:/x", r"\\server\share\x", "/c/Users/bob"] {
            assert!(is_abs_like_on(p, true), "{p}");
        }
        for p in ["x", "./x", r"..\x", r"src\a.ts", "C:relative", ""] {
            assert!(!is_abs_like_on(p, true), "{p}");
        }
    }

    /// POSIX keeps its own rule (`/` only), plus drive and Git Bash forms, as before.
    #[test]
    fn posix_rooted_paths_are_absolute() {
        for p in ["/var/lib/build", "/", "/c/Users/bob", r"C:\Users\bob"] {
            assert!(is_abs_like_on(p, false), "{p}");
        }
        for p in [r"\Users\bob", "x", "./x", ""] {
            assert!(!is_abs_like_on(p, false), "{p}");
        }
    }
}
