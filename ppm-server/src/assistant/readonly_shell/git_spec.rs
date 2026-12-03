//! Read-only `git` subcommand and repository-boundary judgement for the PPM Assistant.
//! Exact port of `services/assistant/readonly-shell/readonly-git-spec.ts` (pin `b22b8718`).
use super::{
    argv::{flag_values, has_flag, parse_argv, FlagSpec, ValueKind},
    judge_read_path, ShellVerdict,
};
use crate::assistant::{
    private_paths::{canonical_path, entry_exists, is_inside},
    tool_policy::{assistant_read_roots, PolicyContext},
};
use regex::Regex;
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

const GIT_ENV_OVERRIDES: [&str; 15] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
    "GIT_EXEC_PATH",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

const LOG_FLAGS: &[&str] = &[
    "--oneline", "--stat", "--shortstat", "--numstat", "--name-only", "--name-status", "--graph",
    "--all", "--no-merges", "--merges", "--reverse", "--abbrev-commit", "--first-parent", "-p",
    "--patch", "-s", "--no-patch", "--follow", "--topo-order", "--date-order", "--left-right",
    "--boundary", "--no-color", "--summary", "-i", "--regexp-ignore-case", "--all-match",
    "--invert-grep", "-E", "-F", "--full-history", "--no-renames", "--no-ext-diff", "--no-textconv",
    "-w",
];
const LOG_ATTACHED: &[&str] = &[
    "--decorate", "--color", "--abbrev", "--pretty", "--stat", "--branches", "--tags", "--remotes",
];
const LOG_VALUES: &[(&str, ValueKind)] = &[
    ("-n", ValueKind::Number),
    ("--max-count", ValueKind::Number),
    ("--skip", ValueKind::Number),
    ("--since", ValueKind::Text),
    ("--after", ValueKind::Text),
    ("--until", ValueKind::Text),
    ("--before", ValueKind::Text),
    ("--author", ValueKind::Text),
    ("--committer", ValueKind::Text),
    ("--grep", ValueKind::Text),
    ("--format", ValueKind::Text),
    ("--date", ValueKind::Text),
    ("-S", ValueKind::Text),
    ("-G", ValueKind::Text),
    ("-L", ValueKind::Text),
];

const DIFF_FLAGS: &[&str] = &[
    "--stat", "--shortstat", "--numstat", "--name-only", "--name-status", "--cached", "--staged",
    "--no-color", "-w", "--ignore-all-space", "-b", "--ignore-space-change", "--ignore-blank-lines",
    "--no-ext-diff", "--no-textconv", "--check", "--summary", "-R", "--minimal", "--patience",
    "--histogram", "--raw", "-p", "--patch", "-s", "--no-patch", "--exit-code", "--quiet", "-M",
    "--no-renames", "--full-index",
];
const DIFF_ATTACHED: &[&str] = &[
    "--color", "--word-diff", "--stat", "--dirstat", "--find-renames", "--abbrev", "--relative",
];
const DIFF_VALUES: &[(&str, ValueKind)] = &[
    ("-U", ValueKind::Number),
    ("--unified", ValueKind::Number),
    ("--diff-filter", ValueKind::Text),
    ("--inter-hunk-context", ValueKind::Number),
    ("-S", ValueKind::Text),
    ("-G", ValueKind::Text),
];

const SHOW_FLAGS: &[&str] = &[
    "--oneline", "--stat", "--shortstat", "--numstat", "--name-only", "--name-status", "--graph",
    "--all", "--no-merges", "--merges", "--reverse", "--abbrev-commit", "--first-parent", "-p",
    "--patch", "-s", "--no-patch", "--follow", "--topo-order", "--date-order", "--left-right",
    "--boundary", "--no-color", "--summary", "-i", "--regexp-ignore-case", "--all-match",
    "--invert-grep", "-E", "-F", "--full-history", "--no-renames", "--no-ext-diff", "--no-textconv",
    "-w", "--cached", "--staged", "--ignore-all-space", "-b", "--ignore-space-change",
    "--ignore-blank-lines", "--check", "-R", "--minimal", "--patience", "--histogram", "--raw",
    "--exit-code", "--quiet", "-M", "--full-index",
];
const SHOW_ATTACHED: &[&str] = &[
    "--decorate", "--color", "--abbrev", "--pretty", "--stat", "--branches", "--tags", "--remotes",
    "--word-diff", "--dirstat", "--find-renames", "--relative",
];
const SHOW_VALUES: &[(&str, ValueKind)] = &[
    ("-n", ValueKind::Number),
    ("--max-count", ValueKind::Number),
    ("--skip", ValueKind::Number),
    ("--since", ValueKind::Text),
    ("--after", ValueKind::Text),
    ("--until", ValueKind::Text),
    ("--before", ValueKind::Text),
    ("--author", ValueKind::Text),
    ("--committer", ValueKind::Text),
    ("--grep", ValueKind::Text),
    ("--format", ValueKind::Text),
    ("--date", ValueKind::Text),
    ("-S", ValueKind::Text),
    ("-G", ValueKind::Text),
    ("-L", ValueKind::Text),
    ("-U", ValueKind::Number),
    ("--unified", ValueKind::Number),
    ("--diff-filter", ValueKind::Text),
    ("--inter-hunk-context", ValueKind::Number),
];

struct GitSubSpec {
    spec: FlagSpec<'static>,
    positionals_need: &'static [&'static str],
}

fn subcommand_spec(sub: &str) -> Option<GitSubSpec> {
    Some(match sub {
        "status" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "-s", "--short", "-b", "--branch", "--long", "-v", "-z", "--show-stash",
                    "--ahead-behind", "--no-ahead-behind", "--no-renames", "-u", "-uno", "-unormal",
                    "-uall",
                ],
                attached: &[
                    "--porcelain", "--untracked-files", "--ignored", "--ignore-submodules",
                    "--column",
                ],
                ..FlagSpec::default()
            },
            positionals_need: &[],
        },
        "log" => GitSubSpec {
            spec: FlagSpec {
                flags: LOG_FLAGS,
                values: LOG_VALUES,
                attached: LOG_ATTACHED,
                numeric_shorthand: true,
                clusters: true,
            },
            positionals_need: &[],
        },
        "show" => GitSubSpec {
            spec: FlagSpec {
                flags: SHOW_FLAGS,
                values: SHOW_VALUES,
                attached: SHOW_ATTACHED,
                numeric_shorthand: false,
                clusters: true,
            },
            positionals_need: &[],
        },
        "diff" => GitSubSpec {
            spec: FlagSpec {
                flags: DIFF_FLAGS,
                values: DIFF_VALUES,
                attached: DIFF_ATTACHED,
                numeric_shorthand: false,
                clusters: true,
            },
            positionals_need: &[],
        },
        "branch" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "-a", "-r", "-v", "--all", "--remotes", "--verbose", "--list", "-l",
                    "--show-current", "--no-color",
                ],
                attached: &[
                    "--color", "--abbrev", "--merged", "--no-merged", "--contains", "--no-contains",
                ],
                values: &[("--sort", ValueKind::Text), ("--format", ValueKind::Text)],
                ..FlagSpec::default()
            },
            positionals_need: &["--list", "-l"],
        },
        "rev-parse" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "--show-toplevel", "--git-dir", "--is-inside-work-tree", "--is-bare-repository",
                    "--show-prefix", "--show-cdup", "--verify", "-q", "--quiet",
                    "--symbolic-full-name", "--absolute-git-dir", "--git-common-dir",
                ],
                attached: &["--short", "--abbrev-ref"],
                ..FlagSpec::default()
            },
            positionals_need: &[],
        },
        "ls-files" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "-c", "-m", "-o", "-d", "-s", "-z", "-t", "-v", "-u", "--cached", "--modified",
                    "--others", "--deleted", "--stage", "--exclude-standard", "--directory",
                    "--no-empty-directory", "--full-name", "--error-unmatch", "--unmerged", "--eol",
                ],
                attached: &["--abbrev"],
                values: &[("-x", ValueKind::Text), ("--exclude", ValueKind::Text)],
                ..FlagSpec::default()
            },
            positionals_need: &[],
        },
        "blame" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "-w", "-M", "-C", "-e", "-s", "-l", "-t", "-f", "-n", "-p", "-c", "-b",
                    "--porcelain", "--line-porcelain", "--show-email", "--show-name",
                    "--show-number", "--root",
                ],
                attached: &["--abbrev"],
                values: &[
                    ("-L", ValueKind::Text),
                    ("--date", ValueKind::Text),
                    ("--since", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals_need: &[],
        },
        "shortlog" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "-s", "-n", "-e", "-c", "--summary", "--numbered", "--email", "--committer",
                    "--all", "--no-merges",
                ],
                values: &[
                    ("--since", ValueKind::Text),
                    ("--until", ValueKind::Text),
                    ("--group", ValueKind::Text),
                    ("--format", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals_need: &[],
        },
        "describe" => GitSubSpec {
            spec: FlagSpec {
                flags: &[
                    "--tags", "--all", "--always", "--long", "--exact-match", "--first-parent",
                    "--contains",
                ],
                attached: &["--dirty", "--broken", "--abbrev"],
                values: &[
                    ("--match", ValueKind::Text),
                    ("--exclude", ValueKind::Text),
                    ("--candidates", ValueKind::Number),
                ],
                ..FlagSpec::default()
            },
            positionals_need: &[],
        },
        "tag" => GitSubSpec {
            spec: FlagSpec {
                flags: &["-l", "--list"],
                values: &[
                    ("-n", ValueKind::Number),
                    ("--sort", ValueKind::Text),
                    ("--format", ValueKind::Text),
                    ("--contains", ValueKind::Text),
                    ("--points-at", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals_need: &["-l", "--list"],
        },
        _ => return None,
    })
}

fn stays_in_repository(arg: &str) -> bool {
    let b = arg.as_bytes();
    if matches!(b.first(), Some(b'\\' | b'/' | b'~')) {
        return false;
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return false;
    }
    if arg.contains('\\') {
        return false;
    }
    !arg.split('/').any(|seg| seg == "..")
}

const BUILTIN_PRETTY: &[&str] = &[
    "oneline", "short", "medium", "full", "fuller", "reference", "email", "mboxrd", "raw",
];

fn judge_formats(values: &[&str]) -> Option<String> {
    static SIG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)%\(\s*signature").unwrap());
    for &value in values {
        if value.contains("%G") || SIG_RE.is_match(value) {
            return Some("a signature placeholder makes git run gpg to verify commits".into());
        }
        if !value.contains('%')
            && !value.starts_with("format:")
            && !value.starts_with("tformat:")
            && !BUILTIN_PRETTY.contains(&value)
        {
            return Some(format!(
                "the format \"{value}\" is not one git defines itself (a name from git config)"
            ));
        }
    }
    None
}

pub(crate) fn judge_git_argv_with_policy(
    args: &[String],
    ctx: &PolicyContext,
    smart_policy: bool,
) -> ShellVerdict {
    if let Some(&override_key) = GIT_ENV_OVERRIDES
        .iter()
        .find(|&&k| ctx.places.env.get(k).is_some_and(|v| !v.is_empty()))
    {
        return ShellVerdict::ask(format!("git runs with {override_key} set"));
    }
    let mut i = 0;
    let mut dir: Option<&str> = None;
    while i < args.len() && args[i].starts_with('-') {
        let arg = args[i].as_str();
        if matches!(arg, "--no-pager" | "-P" | "--no-optional-locks") {
            i += 1;
            continue;
        }
        if arg != "-C" || dir.is_some() || args.get(i + 1).is_none() {
            return ShellVerdict::ask(format!("git {arg} is not an option PPM knows to only read"));
        }
        i += 1;
        dir = Some(args[i].as_str());
        i += 1;
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return ShellVerdict::ask("git is not a subcommand PPM knows to only read");
    };
    if smart_policy && sub == "fetch" {
        return judge_smart_fetch(&args[i + 1..], dir, ctx);
    }
    if smart_policy {
        if let Some(refusal) = judge_smart_read(sub, &args[i + 1..]) {
            return match refusal {
                Some(reason) => ShellVerdict::ask(format!("git {sub}: {reason}")),
                None => judge_repository(dir, ctx),
            };
        }
    }
    let Some(sub_spec) = subcommand_spec(sub) else {
        return ShellVerdict::ask(format!("git {sub} is not a subcommand PPM knows to only read"));
    };
    let parsed = match parse_argv(&args[i + 1..], &sub_spec.spec, true) {
        Ok(p) => p,
        Err(reason) => return ShellVerdict::ask(format!("git {sub}: {reason}")),
    };
    if let Some(refusal) = judge_formats(&flag_values(&parsed, &["--pretty", "--format"])) {
        return ShellVerdict::ask(format!("git {sub}: {refusal}"));
    }
    if !parsed.positionals.is_empty()
        && !sub_spec.positionals_need.is_empty()
        && !has_flag(&parsed, sub_spec.positionals_need)
    {
        return ShellVerdict::ask(format!("git {sub} with an argument changes the repository"));
    }
    if let Some(leaving) = parsed.positionals.iter().find(|p| !stays_in_repository(p)) {
        return ShellVerdict::ask(format!(
            "git {sub} was given {leaving}, which may point outside the repository"
        ));
    }
    judge_repository(dir, ctx)
}

const FETCH_FLAGS: &[&str] = &[
    "-q",
    "--quiet",
    "-v",
    "--verbose",
    "--all",
    "-p",
    "--prune",
    "--tags",
    "--no-tags",
    "--multiple",
    "--no-recurse-submodules",
];

fn judge_smart_fetch(args: &[String], dir: Option<&str>, ctx: &PolicyContext) -> ShellVerdict {
    for arg in args {
        if arg.starts_with('-') {
            if !FETCH_FLAGS.contains(&arg.as_str()) {
                return ShellVerdict::ask(format!(
                    "git fetch {arg} is not an option PPM knows to only read"
                ));
            }
            continue;
        }
        if arg.contains(':') {
            return ShellVerdict::ask(format!(
                "git fetch {arg} may write a local ref or use a transport that runs a program"
            ));
        }
    }
    judge_repository(dir, ctx)
}

/// Returns `Some(None)` if `sub` is a smart read-only subcommand with acceptable args,
/// `Some(Some(reason))` if `sub` is handled by `SMART_READS` but refused, or `None` if not in `SMART_READS`.
fn judge_smart_read(sub: &str, args: &[String]) -> Option<Option<&'static str>> {
    match sub {
        "grep" => {
            if args
                .iter()
                .any(|x| x.starts_with("-O") || x.starts_with("--open-files-in-pager"))
            {
                Some(Some("-O opens the matches in a program"))
            } else {
                Some(None)
            }
        }
        "merge-base" | "rev-list" | "ls-tree" | "describe" | "show-ref" | "for-each-ref"
        | "cat-file" | "name-rev" => Some(None),
        "tag" => {
            static TAG_MUTATION: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"^(-d|--delete|-a|--annotate|-s|--sign|-f|--force|-m|--message|-F|--file|-u)").unwrap()
            });
            let is_list = args.iter().any(|x| x == "-l" || x == "--list");
            let mutates = args.iter().any(|x| TAG_MUTATION.is_match(x));
            if is_list && !mutates {
                Some(None)
            } else {
                Some(Some("a tag that is not a listing creates or deletes one"))
            }
        }
        _ => None,
    }
}

fn judge_repository(dir: Option<&str>, ctx: &PolicyContext) -> ShellVerdict {
    let start_owned: String;
    let start: &str = match dir {
        Some(d) => d,
        None => match ctx.cwd.as_deref().and_then(|p| p.to_str()) {
            Some(c) => {
                start_owned = c.to_owned();
                &start_owned
            }
            None => return ShellVerdict::ask("git acts on a working directory PPM cannot vouch for"),
        },
    };
    let start_verdict = judge_read_path(start, ctx, true);
    if start_verdict.is_ask() {
        return start_verdict;
    }
    let expanded = if start == "~" {
        ctx.places.home.clone()
    } else if let Some(rest) = start.strip_prefix("~/") {
        ctx.places.home.join(rest)
    } else {
        PathBuf::from(start)
    };
    let Some(real) = canonical_path(&expanded) else {
        return ShellVerdict::ask(format!("{start} cannot be resolved"));
    };
    let roots = assistant_read_roots(&ctx.project_roots, &ctx.places, &ctx.install_root);
    let mut d = real;
    while roots.iter().any(|r| is_inside(&d, r)) {
        let dot_git = d.join(".git");
        if entry_exists(&dot_git) {
            return judge_git_dirs(&d, &dot_git, ctx);
        }
        let Some(parent) = d.parent() else { break };
        if parent == d {
            break;
        }
        d = parent.to_owned();
    }
    ShellVerdict::ask("git would look for its repository above every read root")
}

fn judge_git_dirs(repo: &Path, dot_git: &Path, ctx: &PolicyContext) -> ShellVerdict {
    let repo_str = repo.to_string_lossy();
    let repo_verdict = judge_read_path(&repo_str, ctx, true);
    if repo_verdict.is_ask() {
        return repo_verdict;
    }
    static GITDIR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^gitdir:\s*(.+)$").unwrap());
    static COMMON_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^(.+)$").unwrap());
    match pointer(dot_git, &GITDIR_RE) {
        Pointer::Directory => ShellVerdict::readonly("every part of the command only reads"),
        Pointer::Unreadable => ShellVerdict::ask(format!("{} could not be read", dot_git.display())),
        Pointer::Target(git_dir) => {
            let git_dir_str = git_dir.to_string_lossy();
            let v = judge_read_path(&git_dir_str, ctx, true);
            if v.is_ask() {
                return v;
            }
            let common_file = git_dir.join("commondir");
            if !entry_exists(&common_file) {
                return ShellVerdict::readonly("every part of the command only reads");
            }
            match pointer(&common_file, &COMMON_RE) {
                Pointer::Target(common) => judge_read_path(&common.to_string_lossy(), ctx, true),
                _ => ShellVerdict::ask(format!("{} could not be read", common_file.display())),
            }
        }
    }
}

enum Pointer {
    Directory,
    Unreadable,
    Target(PathBuf),
}

fn pointer(file: &Path, pattern: &Regex) -> Pointer {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == std::io::ErrorKind::IsADirectory || file.is_dir() => Pointer::Directory,
        Err(_) => Pointer::Unreadable,
        Ok(text) => {
            let Some(caps) = pattern.captures(&text) else {
                return Pointer::Unreadable;
            };
            let named = caps[1].trim();
            if named.is_empty() {
                return Pointer::Unreadable;
            }
            let p = Path::new(named);
            if p.is_absolute() {
                Pointer::Target(p.to_owned())
            } else {
                Pointer::Target(file.parent().unwrap_or(Path::new("/")).join(p))
            }
        }
    }
}
