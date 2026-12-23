//! Native command specs for the Assistant's read-only shell classifier.
//! Port of `services/assistant/readonly-shell/readonly-command-specs.ts` (pin `b22b8718`), plus
//! `grep`'s unquoted name filters (see `docs/deviations.md`).
use super::{
    argv::{flag_values, has_flag, parse_argv, FlagSpec, ParsedArgv, ValueKind},
    git_spec::judge_git_argv_with_policy,
    judge_read_paths, judge_working_directory,
    tool_specs::{judge_docker_argv, judge_find_argv, judge_ps_argv, judge_sqlite3_argv},
    ShellVerdict,
};
use crate::assistant::tool_policy::PolicyContext;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PositionalUse {
    Paths,
    Text,
    None,
    PatternThenPaths,
}

#[derive(Clone, Copy)]
enum ModeCheck {
    Never,
    Always,
    IfFlag(&'static [&'static str]),
}

impl ModeCheck {
    fn eval(self, p: &ParsedArgv) -> bool {
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::IfFlag(names) => has_flag(p, names),
        }
    }
}

struct SimpleSpec {
    spec: FlagSpec<'static>,
    positionals: PositionalUse,
    max_positionals: Option<usize>,
    min_paths: usize,
    recursive: ModeCheck,
    uses_cwd: ModeCheck,
    pattern_flags: &'static [&'static str],
    forbidden_env: &'static [&'static str],
}

const HEAD_TAIL_FLAGS: &[&str] = &[
    "-q", "-v", "-z", "--quiet", "--silent", "--verbose", "--zero-terminated",
];
const HEAD_TAIL_VALUES: &[(&str, ValueKind)] = &[
    ("-n", ValueKind::Number),
    ("-c", ValueKind::Number),
    ("--lines", ValueKind::Number),
    ("--bytes", ValueKind::Number),
];

fn head_tail_spec() -> SimpleSpec {
    SimpleSpec {
        spec: FlagSpec {
            flags: HEAD_TAIL_FLAGS,
            values: HEAD_TAIL_VALUES,
            attached: &[],
            numeric_shorthand: true,
            clusters: true,
        },
        positionals: PositionalUse::Paths,
        max_positionals: None,
        min_paths: 0,
        recursive: ModeCheck::Never,
        uses_cwd: ModeCheck::Never,
        pattern_flags: &[],
        forbidden_env: &[],
    }
}

fn simple_spec(name: &str) -> Option<SimpleSpec> {
    Some(match name {
        "ls" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-l", "-a", "-A", "-h", "-1", "-R", "-t", "-r", "-S", "-d", "-F", "-s", "-i",
                    "-n", "-p", "-C", "-x", "-X", "-U", "-c", "-u", "-g", "-o", "-v", "-G",
                    "--all", "--almost-all", "--human-readable", "--recursive", "--reverse",
                    "--directory", "--classify", "--group-directories-first", "--full-time",
                    "--size", "--inode", "--numeric-uid-gid",
                ],
                attached: &[
                    "--color", "--colour", "--time-style", "--sort", "--time", "--indicator-style",
                    "--quoting-style",
                ],
                values: &[
                    ("-w", ValueKind::Number),
                    ("--width", ValueKind::Number),
                    ("-I", ValueKind::Text),
                    ("--ignore", ValueKind::Text),
                    ("--hide", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::IfFlag(&["-R", "--recursive"]),
            uses_cwd: ModeCheck::Always,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "cat" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-n", "-A", "-b", "-e", "-E", "-s", "-t", "-T", "-v", "-u", "--number",
                    "--number-nonblank", "--show-all", "--squeeze-blank", "--show-ends",
                    "--show-tabs",
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "head" | "tail" => head_tail_spec(),
        "wc" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-l", "-w", "-c", "-m", "-L", "--lines", "--words", "--bytes", "--chars",
                    "--max-line-length",
                ],
                attached: &["--total"],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "stat" => SimpleSpec {
            spec: FlagSpec {
                flags: &["-f", "-t", "--file-system", "--terse"],
                values: &[
                    ("-c", ValueKind::Text),
                    ("--format", ValueKind::Text),
                    ("--printf", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 1,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "file" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-b", "-i", "-N", "-E", "-k", "--brief", "--mime", "--mime-type",
                    "--mime-encoding", "--no-pad", "--keep-going",
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 1,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "grep" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-i", "-n", "-r", "-c", "-l", "-L", "-v", "-w", "-x", "-o", "-h", "-H", "-s",
                    "-q", "-E", "-F", "-G", "-P", "-I", "-a", "-z", "-b", "-T", "-Z", "-U",
                    "--ignore-case", "--no-ignore-case", "--line-number", "--recursive", "--count",
                    "--files-with-matches", "--files-without-match", "--invert-match",
                    "--word-regexp", "--line-regexp", "--only-matching", "--no-filename",
                    "--with-filename", "--no-messages", "--quiet", "--silent", "--extended-regexp",
                    "--fixed-strings", "--basic-regexp", "--perl-regexp", "--text", "--null",
                    "--null-data", "--byte-offset", "--initial-tab", "--binary",
                ],
                attached: &["--color", "--colour"],
                values: &[
                    ("-e", ValueKind::Text),
                    ("--regexp", ValueKind::Text),
                    ("-A", ValueKind::Number),
                    ("-B", ValueKind::Number),
                    ("-C", ValueKind::Number),
                    ("-m", ValueKind::Number),
                    ("--after-context", ValueKind::Number),
                    ("--before-context", ValueKind::Number),
                    ("--context", ValueKind::Number),
                    ("--max-count", ValueKind::Number),
                    ("--include", ValueKind::Text),
                    ("--exclude", ValueKind::Text),
                    ("--exclude-dir", ValueKind::Text),
                    ("--label", ValueKind::Text),
                    ("--binary-files", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::PatternThenPaths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::IfFlag(&["-r", "--recursive"]),
            uses_cwd: ModeCheck::IfFlag(&["-r", "--recursive"]),
            pattern_flags: &["-e", "--regexp"],
            forbidden_env: &["GREP_OPTIONS"],
        },
        "rg" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-i", "-n", "-N", "-l", "-c", "-w", "-v", "-F", "-S", "-s", "-u", "-.", "-H",
                    "-I", "-o", "-0", "-x", "-U", "-P", "-a", "-q", "-b", "--hidden", "--no-ignore",
                    "--no-ignore-vcs", "--no-ignore-dot", "--no-config", "--no-filename",
                    "--with-filename", "--null", "--json", "--vimgrep", "--no-heading", "--heading",
                    "--count", "--count-matches", "--files-with-matches", "--files-without-match",
                    "--files", "--type-list", "--stats", "--trim", "--line-regexp", "--multiline",
                    "--multiline-dotall", "--pcre2", "--text", "--quiet", "--byte-offset",
                    "--column", "--no-messages", "--line-number", "--no-line-number",
                    "--ignore-case", "--smart-case", "--case-sensitive", "--fixed-strings",
                    "--word-regexp", "--invert-match", "--only-matching", "--passthru",
                    "--unrestricted", "--crlf",
                ],
                values: &[
                    ("-e", ValueKind::Text),
                    ("--regexp", ValueKind::Text),
                    ("-g", ValueKind::Text),
                    ("--glob", ValueKind::Text),
                    ("--iglob", ValueKind::Text),
                    ("-t", ValueKind::Text),
                    ("--type", ValueKind::Text),
                    ("-T", ValueKind::Text),
                    ("--type-not", ValueKind::Text),
                    ("-A", ValueKind::Number),
                    ("-B", ValueKind::Number),
                    ("-C", ValueKind::Number),
                    ("--context", ValueKind::Number),
                    ("--after-context", ValueKind::Number),
                    ("--before-context", ValueKind::Number),
                    ("-m", ValueKind::Number),
                    ("--max-count", ValueKind::Number),
                    ("-d", ValueKind::Number),
                    ("--max-depth", ValueKind::Number),
                    ("-M", ValueKind::Number),
                    ("--max-columns", ValueKind::Number),
                    ("-j", ValueKind::Number),
                    ("--threads", ValueKind::Number),
                    ("--sort", ValueKind::Text),
                    ("--sortr", ValueKind::Text),
                    ("--color", ValueKind::Text),
                    ("--colors", ValueKind::Text),
                    ("-E", ValueKind::Text),
                    ("--encoding", ValueKind::Text),
                    ("--max-filesize", ValueKind::Text),
                    ("--engine", ValueKind::Text),
                    ("-r", ValueKind::Text),
                    ("--replace", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::PatternThenPaths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Always,
            uses_cwd: ModeCheck::Always,
            pattern_flags: &["-e", "--regexp"],
            forbidden_env: &["RIPGREP_CONFIG_PATH"],
        },
        "du" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-s", "-h", "-a", "-c", "-k", "-m", "-b", "-x", "-S", "--summarize",
                    "--human-readable", "--all", "--total", "--apparent-size", "--si",
                    "--separate-dirs", "--one-file-system",
                ],
                values: &[
                    ("-d", ValueKind::Number),
                    ("--max-depth", ValueKind::Number),
                    ("--exclude", ValueKind::Text),
                    ("-t", ValueKind::Text),
                    ("--threshold", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Always,
            uses_cwd: ModeCheck::Always,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "df" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-h", "-H", "-T", "-i", "-l", "-k", "-m", "-a", "-P", "--total",
                    "--human-readable", "--si", "--local", "--all", "--print-type", "--inodes",
                    "--portability",
                ],
                attached: &["--output"],
                values: &[
                    ("-t", ValueKind::Text),
                    ("--type", ValueKind::Text),
                    ("-x", ValueKind::Text),
                    ("--exclude-type", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "free" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-h", "-m", "-g", "-k", "-b", "-t", "-w", "-l", "--human", "--total", "--wide",
                    "--si", "--kilo", "--mega", "--giga", "--bytes", "--kibi", "--mebi", "--gibi",
                    "--lohi",
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "uptime" => SimpleSpec {
            spec: FlagSpec { flags: &["-p", "-s", "--pretty", "--since"], ..FlagSpec::default() },
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "uname" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-a", "-s", "-n", "-r", "-v", "-m", "-p", "-i", "-o", "--all", "--kernel-name",
                    "--nodename", "--kernel-release", "--kernel-version", "--machine",
                    "--operating-system",
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "hostname" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-s", "-f", "-d", "-i", "-I", "--short", "--fqdn", "--domain", "--ip-address",
                    "--all-ip-addresses",
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "nproc" => SimpleSpec {
            spec: FlagSpec {
                flags: &["--all"],
                values: &[("--ignore", ValueKind::Number)],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "whoami" => SimpleSpec {
            spec: FlagSpec::default(),
            positionals: PositionalUse::None,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "which" => SimpleSpec {
            spec: FlagSpec { flags: &["-a"], ..FlagSpec::default() },
            positionals: PositionalUse::Text,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "sort" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-n", "-r", "-u", "-h", "-f", "-b", "-V", "-M", "-R", "-s", "-z", "-g", "-c",
                    "-C", "-d", "-i", "-m", "--numeric-sort", "--reverse", "--unique",
                    "--human-numeric-sort", "--ignore-case", "--stable", "--general-numeric-sort",
                    "--version-sort", "--random-sort", "--dictionary-order",
                    "--ignore-nonprinting", "--zero-terminated", "--merge",
                    "--ignore-leading-blanks", "--month-sort", "--debug",
                ],
                attached: &["--check"],
                values: &[
                    ("-k", ValueKind::Text),
                    ("--key", ValueKind::Text),
                    ("-t", ValueKind::Text),
                    ("--field-separator", ValueKind::Text),
                    ("-S", ValueKind::Text),
                    ("--buffer-size", ValueKind::Text),
                    ("--parallel", ValueKind::Number),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "uniq" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-c", "-d", "-D", "-u", "-i", "-z", "--count", "--repeated", "--unique",
                    "--ignore-case", "--zero-terminated",
                ],
                values: &[
                    ("-f", ValueKind::Number),
                    ("-s", ValueKind::Number),
                    ("-w", ValueKind::Number),
                    ("--skip-fields", ValueKind::Number),
                    ("--skip-chars", ValueKind::Number),
                    ("--check-chars", ValueKind::Number),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: Some(1),
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "cut" => SimpleSpec {
            spec: FlagSpec {
                flags: &["-s", "-z", "-n", "--complement", "--only-delimited", "--zero-terminated"],
                values: &[
                    ("-d", ValueKind::Text),
                    ("-f", ValueKind::Text),
                    ("-c", ValueKind::Text),
                    ("-b", ValueKind::Text),
                    ("--delimiter", ValueKind::Text),
                    ("--fields", ValueKind::Text),
                    ("--characters", ValueKind::Text),
                    ("--bytes", ValueKind::Text),
                    ("--output-delimiter", ValueKind::Text),
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Paths,
            max_positionals: None,
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        "tr" => SimpleSpec {
            spec: FlagSpec {
                flags: &[
                    "-d", "-s", "-c", "-C", "-t", "--delete", "--squeeze-repeats", "--complement",
                    "--truncate-set1",
                ],
                ..FlagSpec::default()
            },
            positionals: PositionalUse::Text,
            max_positionals: Some(2),
            min_paths: 0,
            recursive: ModeCheck::Never,
            uses_cwd: ModeCheck::Never,
            pattern_flags: &[],
            forbidden_env: &[],
        },
        _ => return None,
    })
}

pub(crate) fn is_pipe_filter(name: &str) -> bool {
    matches!(name, "head" | "tail" | "wc" | "sort" | "uniq" | "grep" | "cut" | "tr")
}

pub(crate) fn is_known_readonly_command(name: &str) -> bool {
    simple_spec(name).is_some()
        || matches!(name, "git" | "gh" | "find" | "ps" | "sqlite3" | "docker" | "echo" | "date")
}

fn judge_gh_argv(args: &[String], smart_policy: bool) -> ShellVerdict {
    if !smart_policy {
        return ShellVerdict::ask("gh is not a program PPM knows to only read");
    }
    let sub = args.first().map(String::as_str).unwrap_or("");
    let verb = args.get(1).map(String::as_str).unwrap_or("");
    let ok = match sub {
        "pr" => matches!(verb, "view" | "list" | "diff" | "checks" | "status"),
        "issue" => matches!(verb, "view" | "list" | "status"),
        "run" => matches!(verb, "view" | "list"),
        "repo" => verb == "view",
        _ => false,
    };
    if !ok {
        let text = format!("gh {sub} {verb} is not a command PPM knows to only read");
        return ShellVerdict::ask(crate::basic::appearance::js_trim(&text).to_owned());
    }
    ShellVerdict::readonly(format!("gh {sub} {verb} only reads"))
}

pub(crate) fn judge_native_argv_with_policy(
    argv: &[String],
    ctx: &PolicyContext,
    smart_policy: bool,
) -> ShellVerdict {
    let Some(name) = argv.first().map(String::as_str) else {
        return ShellVerdict::ask("there is no command");
    };
    let args = &argv[1..];
    match name {
        "git" => judge_git_argv_with_policy(args, ctx, smart_policy),
        "gh" => judge_gh_argv(args, smart_policy),
        "find" => judge_find_argv(args, ctx),
        "ps" => judge_ps_argv(args, ctx),
        "sqlite3" => judge_sqlite3_argv(args, ctx),
        "docker" => judge_docker_argv(args, ctx),
        "echo" => ShellVerdict::readonly("echo only prints its arguments"),
        "date" => judge_date_argv(args, ctx),
        other => match simple_spec(other) {
            Some(spec) => judge_simple(other, &spec, args, ctx),
            None => ShellVerdict::ask(format!("{other} is not a program PPM knows to only read")),
        },
    }
}

/// Whether bash can only turn the unquoted glob `args[index]` of a `grep` into more filters on the
/// names it searches (`--include=*.md`). Every name the glob matches keeps the literal
/// `--include=` it starts with, so it stays that option, whatever the working directory holds
/// (under `nocaseglob` it may come back in capitals, which `grep` refuses).
/// That needs `grep` to be reading options at that word: not after `--`, where the names would be
/// files to read, and not as the value of the option before it, which would take the next word
/// instead if the glob expanded to nothing.
pub(crate) fn is_grep_name_filter(args: &[String], index: usize, ctx: &PolicyContext) -> bool {
    let (before, word) = (&args[..index], &args[index]);
    ["--include=", "--exclude=", "--exclude-dir="].iter().any(|option| word.starts_with(option))
        && before.iter().all(|arg| arg != "--")
        && simple_spec("grep")
            .is_some_and(|grep| parse_argv(before, &grep.spec, getopt_permutes("grep", ctx)).is_ok())
}

/// Whether the program reads options that come after its first file name (BSD's getopt does not).
fn getopt_permutes(name: &str, ctx: &PolicyContext) -> bool {
    name == "rg" || ctx.effective_platform() != "darwin"
}

fn judge_simple(name: &str, spec: &SimpleSpec, args: &[String], ctx: &PolicyContext) -> ShellVerdict {
    if let Some(&set_var) = spec
        .forbidden_env
        .iter()
        .find(|&&k| ctx.places.env.get(k).is_some_and(|v| !v.is_empty()))
    {
        return ShellVerdict::ask(format!(
            "{name} runs with {set_var} set, which can add options PPM does not see"
        ));
    }
    let parsed = match parse_argv(args, &spec.spec, getopt_permutes(name, ctx)) {
        Ok(p) => p,
        Err(reason) => return ShellVerdict::ask(format!("{name}: {reason}")),
    };
    let mut positionals: &[String] = &parsed.positionals;
    if spec.positionals == PositionalUse::None && !positionals.is_empty() {
        return ShellVerdict::ask(format!("{name} takes no arguments here"));
    }
    if spec.max_positionals.is_some_and(|max| positionals.len() > max) {
        return ShellVerdict::ask(format!("{name} was given more arguments than it only reads"));
    }
    if spec.positionals == PositionalUse::Text {
        return ShellVerdict::readonly("every part of the command only reads");
    }
    if spec.positionals == PositionalUse::PatternThenPaths {
        let lists_files = name == "rg" && has_flag(&parsed, &["--files", "--type-list"]);
        let pattern_given = !flag_values(&parsed, spec.pattern_flags).is_empty();
        if !lists_files && !pattern_given {
            if positionals.is_empty() {
                return ShellVerdict::ask(format!("{name} was given no pattern"));
            }
            positionals = &positionals[1..];
        }
    }
    let paths: Vec<String> = positionals.iter().filter(|p| p.as_str() != "-").cloned().collect();
    if spec.min_paths > 0 && paths.len() < spec.min_paths {
        return ShellVerdict::ask(format!("{name} was given no path"));
    }
    let recursive = spec.recursive.eval(&parsed);
    let value_verdict = judge_read_paths(&parsed.value_paths, ctx, false);
    if value_verdict.is_ask() {
        return value_verdict;
    }
    if paths.is_empty() {
        if spec.uses_cwd.eval(&parsed) {
            judge_working_directory(ctx, recursive)
        } else {
            ShellVerdict::readonly("every part of the command only reads")
        }
    } else {
        // `file` runs libmagic over the contents: a file the user sent is not granted to it.
        super::judge_read_paths_as(&paths, ctx, recursive, name == "file")
    }
}

fn judge_date_argv(args: &[String], ctx: &PolicyContext) -> ShellVerdict {
    let spec = FlagSpec {
        flags: &[
            "-u", "-R", "--utc", "--universal", "--rfc-email", "-I", "-Idate", "-Ihours",
            "-Iminutes", "-Iseconds", "-Ins",
        ],
        attached: &["--iso-8601"],
        values: &[
            ("-d", ValueKind::Text),
            ("--date", ValueKind::Text),
            ("--rfc-3339", ValueKind::Text),
        ],
        ..FlagSpec::default()
    };
    let parsed = match parse_argv(args, &spec, ctx.effective_platform() != "darwin") {
        Ok(p) => p,
        Err(reason) => return ShellVerdict::ask(format!("date: {reason}")),
    };
    if parsed.positionals.len() > 1
        || (parsed.positionals.len() == 1 && !parsed.positionals[0].starts_with('+'))
    {
        return ShellVerdict::ask("date was given an argument that would set the clock");
    }
    ShellVerdict::readonly("every part of the command only reads")
}
