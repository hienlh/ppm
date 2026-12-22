//! The options of the `git` reads only Smart approvals run without asking, and what the reference
//! lets through there (see `docs/deviations.md`). Anything not listed asks: git takes shortened
//! long options and joined short ones, so a list of the dangerous names can never be complete.
use super::{
    argv::{FlagSpec, ValueKind},
    git_spec::GitSubSpec,
};
use regex::Regex;
use std::sync::LazyLock;

/// Refusals that hold wherever the word stands, even as another option's value.
pub(super) fn refusal(sub: &str, args: &[String]) -> Option<&'static str> {
    static TAG_MUTATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(-d|--delete|-a|--annotate|-s|--sign|-f|--force|-m|--message|-F|--file|-u)").unwrap()
    });
    match sub {
        "grep" if args.iter().any(|x| x.starts_with("-O") || x.starts_with("--open-files-in-pager")) => {
            Some("-O opens the matches in a program")
        }
        "tag"
            if !args.iter().any(|x| x == "-l" || x == "--list")
                || args.iter().any(|x| TAG_MUTATION.is_match(x)) =>
        {
            Some("a tag that is not a listing creates or deletes one")
        }
        _ => None,
    }
}

/// The options Smart approvals accept for `sub`, or `None` when it has the same ones as the
/// Assistant's own check. Left out on purpose:
/// - `--output` (`rev-list`) writes a file;
/// - `-O` and `--textconv` (`grep`), `--textconv` and `--filters` (`cat-file`) run a program;
/// - `--show-signature` runs gpg;
/// - `-f` and `--no-index` (`grep`) read outside the repository;
/// - `--stdin` and its kin take more arguments from a place this check cannot see.
pub(super) fn subcommand_spec(sub: &str) -> Option<GitSubSpec> {
    use ValueKind::{Number, Text};
    let spec = match sub {
        "grep" => FlagSpec {
            flags: &[
                "-v", "--invert-match", "-i", "--ignore-case", "-w", "--word-regexp", "-a", "--text",
                "-I", "-r", "--recursive", "-E", "--extended-regexp", "-G", "--basic-regexp", "-F",
                "--fixed-strings", "-P", "--perl-regexp", "-n", "--line-number", "--column", "-h",
                "-H", "--full-name", "-l", "--files-with-matches", "--name-only", "-L",
                "--files-without-match", "-z", "--null", "-o", "--only-matching", "-c", "--count",
                "--no-color", "--break", "--heading", "-p", "--show-function", "-W",
                "--function-context", "--and", "--or", "--not", "-q", "--quiet", "--all-match",
                "--cached",
            ],
            attached: &["--color"],
            values: &[
                ("-e", Text),
                ("-A", Number),
                ("--after-context", Number),
                ("-B", Number),
                ("--before-context", Number),
                ("-C", Number),
                ("--context", Number),
                ("-m", Number),
                ("--max-count", Number),
                ("--max-depth", Number),
                ("--threads", Number),
            ],
            numeric_shorthand: true,
            ..FlagSpec::default()
        },
        "merge-base" => FlagSpec {
            flags: &["-a", "--all", "--octopus", "--independent", "--is-ancestor", "--fork-point"],
            ..FlagSpec::default()
        },
        "rev-list" => FlagSpec {
            flags: &[
                "--count", "--all", "--quiet", "--parents", "--children", "--objects", "--topo-order",
                "--date-order", "--author-date-order", "--reverse", "--first-parent", "--merges",
                "--no-merges", "--left-right", "--left-only", "--right-only", "--cherry-pick",
                "--cherry-mark", "--cherry", "--boundary", "--graph", "--abbrev-commit",
                "--no-abbrev-commit", "--no-abbrev", "--oneline", "--header", "--timestamp",
                "--no-commit-header", "--not", "--simplify-by-decoration", "--full-history", "-i",
                "--regexp-ignore-case", "-E", "-F", "--invert-grep", "--all-match",
            ],
            // git takes the value of `--format` only after `=`.
            attached: &[
                "--pretty", "--format", "--abbrev", "--branches", "--tags", "--remotes", "--glob",
                "--exclude", "--no-walk", "--ancestry-path", "--min-parents", "--max-parents",
                "--max-age", "--min-age", "--disk-usage",
            ],
            values: &[
                ("-n", Number),
                ("--max-count", Number),
                ("--skip", Number),
                ("--since", Text),
                ("--after", Text),
                ("--until", Text),
                ("--before", Text),
                ("--author", Text),
                ("--committer", Text),
                ("--grep", Text),
                ("--date", Text),
            ],
            numeric_shorthand: true,
            ..FlagSpec::default()
        },
        "ls-tree" => FlagSpec {
            flags: &[
                "-d", "-r", "-t", "-z", "-l", "--long", "--name-only", "--name-status",
                "--object-only", "--full-name", "--full-tree",
            ],
            attached: &["--abbrev"],
            values: &[("--format", Text)],
            ..FlagSpec::default()
        },
        "show-ref" => FlagSpec {
            flags: &[
                "--head", "--tags", "--heads", "--branches", "-d", "--dereference", "-s", "--verify",
                "-q", "--quiet", "--exists",
            ],
            attached: &["--hash", "--abbrev"],
            ..FlagSpec::default()
        },
        "for-each-ref" => FlagSpec {
            flags: &[
                "-s", "--shell", "-p", "--perl", "--python", "--tcl", "--omit-empty", "--ignore-case",
                "--include-root-refs",
            ],
            attached: &["--color"],
            values: &[
                ("--count", Number),
                ("--format", Text),
                ("--exclude", Text),
                ("--sort", Text),
                ("--points-at", Text),
                ("--merged", Text),
                ("--no-merged", Text),
                ("--contains", Text),
                ("--no-contains", Text),
            ],
            ..FlagSpec::default()
        },
        "cat-file" => FlagSpec {
            flags: &["-p", "-t", "-s", "-e", "--batch-all-objects", "--unordered", "--buffer"],
            attached: &["--batch", "--batch-check"],
            ..FlagSpec::default()
        },
        "name-rev" => FlagSpec {
            flags: &["--name-only", "--tags", "--all", "--always", "--undefined", "--no-undefined"],
            values: &[("--refs", Text), ("--exclude", Text)],
            ..FlagSpec::default()
        },
        "tag" => {
            return Some(GitSubSpec {
                spec: FlagSpec {
                    flags: &[
                        "-l", "--list", "-i", "--ignore-case", "--no-color", "--no-column",
                        "--omit-empty",
                    ],
                    attached: &["--color", "--column"],
                    values: &[
                        ("-n", Number),
                        ("--sort", Text),
                        ("--format", Text),
                        ("--contains", Text),
                        ("--no-contains", Text),
                        ("--merged", Text),
                        ("--no-merged", Text),
                        ("--points-at", Text),
                    ],
                    ..FlagSpec::default()
                },
                positionals_need: &["-l", "--list"],
            })
        }
        _ => return None,
    };
    Some(GitSubSpec { spec, positionals_need: &[] })
}
