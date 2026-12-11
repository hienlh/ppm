//! Custom read-only argv judgements for `find`, `ps`, `sqlite3`, and `docker`.
//! Exact port of `services/assistant/readonly-shell/readonly-tool-specs.ts` (pin `b22b8718`).
use super::{
    argv::{flag_values, has_flag, parse_argv, FlagSpec, ValueKind},
    judge_read_paths, judge_working_directory, ShellVerdict,
};
use crate::{
    assistant::tool_policy::PolicyContext,
    database::{
        assistant_proof::{assistant_sql_safety, Safety},
        sqlsplit::{split_sql_statements, Dialect, LexOptions},
    },
};
use regex::Regex;
use std::sync::LazyLock;

const FIND_TESTS_WITH_VALUE: &[&str] = &[
    "-name", "-iname", "-path", "-ipath", "-wholename", "-iwholename", "-type", "-maxdepth",
    "-mindepth", "-size", "-mtime", "-mmin", "-atime", "-amin", "-ctime", "-cmin", "-newer",
    "-regex", "-iregex", "-perm", "-user", "-group", "-links",
];

const FIND_WORDS: &[&str] = &[
    "-print", "-print0", "-empty", "-true", "-false", "-prune", "-depth", "-xdev", "-mount",
    "-nowarn", "-noleaf", "!", "-not", "-a", "-and", "-o", "-or", "(", ")",
];

pub(crate) fn judge_find_argv(args: &[String], ctx: &PolicyContext) -> ShellVerdict {
    let mut i = 0;
    while args.get(i).map(String::as_str) == Some("-P") {
        i += 1;
    }
    let is_expr = |a: &str| a.starts_with('-') || matches!(a, "!" | "(" | ")");
    let mut starts = Vec::new();
    while i < args.len() && !is_expr(&args[i]) {
        starts.push(args[i].clone());
        i += 1;
    }
    let mut newer = Vec::new();
    while i < args.len() {
        let word = args[i].as_str();
        if FIND_WORDS.contains(&word) {
            i += 1;
            continue;
        }
        if !FIND_TESTS_WITH_VALUE.contains(&word) {
            return ShellVerdict::ask(format!("find {word} is not a test PPM knows to only read"));
        }
        i += 1;
        let Some(value) = args.get(i) else {
            return ShellVerdict::ask(format!("find {word} needs a value"));
        };
        if matches!(word, "-maxdepth" | "-mindepth")
            && (value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()))
        {
            return ShellVerdict::ask(format!("find {word} takes a number"));
        }
        if word == "-newer" {
            newer.push(value.clone());
        }
        i += 1;
    }
    let newer_verdict = judge_read_paths(&newer, ctx, false);
    if newer_verdict.is_ask() {
        return newer_verdict;
    }
    if starts.is_empty() {
        judge_working_directory(ctx, true)
    } else {
        judge_read_paths(&starts, ctx, true)
    }
}

const PS_FIELDS: &[&str] = &[
    "pid", "ppid", "comm", "rss", "vsz", "%cpu", "%mem", "etime", "lstart", "stat", "user",
];

pub(crate) fn judge_ps_argv(args: &[String], ctx: &PolicyContext) -> ShellVerdict {
    static PS_COL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([%a-z]+)(=[A-Za-z0-9_%-]*)?$").unwrap());
    static PS_SEL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.,-]+$").unwrap());
    let darwin = ctx.effective_platform() == "darwin";
    let spec = FlagSpec {
        flags: if darwin {
            &["-A", "--no-headers"]
        } else {
            &["-e", "-A", "-H", "--no-headers"]
        },
        values: &[
            ("-o", ValueKind::Text),
            ("-p", ValueKind::Text),
            ("--pid", ValueKind::Text),
            ("-u", ValueKind::Text),
            ("-U", ValueKind::Text),
            ("-C", ValueKind::Text),
            ("--sort", ValueKind::Text),
        ],
        ..FlagSpec::default()
    };
    let parsed = match parse_argv(args, &spec, true) {
        Ok(p) => p,
        Err(reason) => return ShellVerdict::ask(format!("ps: {reason}")),
    };
    if !parsed.positionals.is_empty() {
        return ShellVerdict::ask(
            "ps options without a dash (`aux`, `e`) show command lines or the environment",
        );
    }
    let columns = flag_values(&parsed, &["-o"]);
    if columns.is_empty() {
        return ShellVerdict::ask("ps without -o shows columns that can include command lines");
    }
    for list in columns {
        for column in list.split(',') {
            let field = PS_COL_RE.captures(column).and_then(|c| c.get(1)).map(|m| m.as_str());
            if !field.is_some_and(|f| PS_FIELDS.contains(&f)) {
                return ShellVerdict::ask(format!(
                    "ps column {:?} is not one PPM shows unasked",
                    column
                ));
            }
        }
    }
    for sort_list in flag_values(&parsed, &["--sort"]) {
        for key in sort_list.split(',') {
            let bare = key.strip_prefix('+').or_else(|| key.strip_prefix('-')).unwrap_or(key);
            if !PS_FIELDS.contains(&bare) {
                return ShellVerdict::ask(format!(
                    "ps --sort {key} is not a column PPM shows unasked"
                ));
            }
        }
    }
    for sel in flag_values(&parsed, &["-p", "--pid", "-u", "-U", "-C"]) {
        if !PS_SEL_RE.is_match(sel) {
            return ShellVerdict::ask("ps was given an unusual process selector");
        }
    }
    ShellVerdict::readonly("every part of the command only reads")
}

pub(crate) fn judge_sqlite3_argv(args: &[String], ctx: &PolicyContext) -> ShellVerdict {
    static SQLITE_CLI_FNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(readfile|writefile|edit|load_extension|fts3_tokenizer)\b").unwrap()
    });
    if args.iter().any(|a| a == "--") {
        return ShellVerdict::ask("sqlite3 was given --");
    }
    let normalized: Vec<String> = args
        .iter()
        .map(|a| a.strip_prefix("--").map(|rest| format!("-{rest}")).unwrap_or_else(|| a.clone()))
        .collect();
    let spec = FlagSpec {
        flags: &[
            "-readonly", "-header", "-noheader", "-column", "-csv", "-json", "-line", "-list",
            "-box", "-table", "-markdown", "-html", "-quote", "-tabs", "-ascii", "-bail",
            "-nofollow",
        ],
        values: &[
            ("-separator", ValueKind::Text),
            ("-nullvalue", ValueKind::Text),
            ("-newline", ValueKind::Text),
        ],
        attached: &[],
        numeric_shorthand: false,
        clusters: false,
    };
    let parsed = match parse_argv(&normalized, &spec, true) {
        Ok(p) => p,
        Err(reason) => return ShellVerdict::ask(format!("sqlite3: {reason}")),
    };
    if !has_flag(&parsed, &["-readonly"]) {
        return ShellVerdict::ask("sqlite3 without -readonly can write");
    }
    if parsed.positionals.len() != 2 {
        return ShellVerdict::ask("sqlite3 must be given exactly one database and one SQL argument");
    }
    let database = &parsed.positionals[0];
    let sql = &parsed.positionals[1];
    if sql.trim().starts_with('.') {
        return ShellVerdict::ask("sqlite3 dot-commands can run programs and write files");
    }
    if SQLITE_CLI_FNS.is_match(sql) {
        return ShellVerdict::ask(
            "the SQL names a sqlite3 shell function that reaches files or loads code",
        );
    }
    if split_sql_statements(sql, Dialect::Sqlite, LexOptions::default()).len() != 1 {
        return ShellVerdict::ask("the SQL holds more than one statement");
    }
    match assistant_sql_safety(sql, Dialect::Sqlite, None) {
        Safety::Proven => {}
        Safety::Unproven(reason) => {
            return ShellVerdict::ask(format!("the SQL is not proven to only read: {reason}"));
        }
    }
    // SQLite parses the database and runs its stored views: a file the user sent is not granted here.
    super::judge_read_path_as(database, ctx, false, true)
}

pub(crate) fn judge_docker_argv(args: &[String], _ctx: &PolicyContext) -> ShellVerdict {
    let Some(sub) = args.first().map(String::as_str) else {
        return ShellVerdict::ask("docker is not a subcommand PPM knows to only read");
    };
    let (spec, allow_positionals, needs): (FlagSpec<'static>, bool, Option<&str>) = match sub {
        "ps" => (
            FlagSpec {
                flags: &["-a", "-q", "-l", "-s", "--all", "--quiet", "--latest", "--size"],
                values: &[
                    ("-n", ValueKind::Number),
                    ("--last", ValueKind::Number),
                    ("-f", ValueKind::Text),
                    ("--filter", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            false,
            None,
        ),
        "images" => (
            FlagSpec {
                flags: &["-a", "-q", "--all", "--quiet", "--digests"],
                values: &[("-f", ValueKind::Text), ("--filter", ValueKind::Text)],
                ..FlagSpec::default()
            },
            false,
            None,
        ),
        "version" => (FlagSpec::default(), false, None),
        "stats" => (
            FlagSpec {
                flags: &["--no-stream", "-a", "--all"],
                ..FlagSpec::default()
            },
            true,
            Some("--no-stream"),
        ),
        _ => {
            return ShellVerdict::ask(format!(
                "docker {sub} is not a subcommand PPM knows to only read"
            ));
        }
    };
    let parsed = match parse_argv(&args[1..], &spec, true) {
        Ok(p) => p,
        Err(reason) => return ShellVerdict::ask(format!("docker {sub}: {reason}")),
    };
    if !allow_positionals && !parsed.positionals.is_empty() {
        return ShellVerdict::ask(format!("docker {sub} takes no arguments here"));
    }
    if let Some(req) = needs {
        if !has_flag(&parsed, &[req]) {
            return ShellVerdict::ask(format!("docker {sub} without {req} never ends"));
        }
    }
    ShellVerdict::readonly("every part of the command only reads")
}
