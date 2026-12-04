//! A first word that names no command: Commander's root errors, answered before anything else
//! starts. Without this an unknown word fell through `main.rs` to the scratch-server path and
//! started a server (`PPM_RS_PORT`), where TS prints `error: unknown command 'x'` and exits 1.
//!
//! The decision is Commander's own, run on a stub root (`cmdr::parse`) that holds the real root
//! command names, so the unknown-command / unknown-option text, the `(Did you mean …?)` line and
//! the `-V` / `-h` / `help <x>` answers are the ones TS prints (76b70b9d1, measured). One TS detail
//! is kept: aliases that extensions contribute join the suggestion list only when the first word is
//! not an option (`shouldLoadAliases`).

use super::{
    client::CliContext,
    profile_argv::{resolve_cli_profile, ProfileArgv, PROFILE_ENV},
    slice_d::{self, cmdr},
};
use crate::ops::upgrade::VERSION;
use std::{env, path::Path};

/// The commands TS registers on the root (`buildProgram()` of 76b70b9d1), in registration order.
/// `console-host` is here although its Rust command is still on a branch: TS suggests it.
pub(crate) const ROOT_NAMES: &[&str] = &[
    "start", "stop", "down", "restart", "status", "open", "logs", "report", "init", "projects", "config",
    "git", "chat", "tags", "manager", "theme", "ai", "keybindings", "proxy", "device-name", "settings",
    "notify", "telegram-bot", "ppmbot", "mcp", "accounts", "upgrade", "autostart", "cloud", "forward",
    "skills", "ext", "lsp", "speech", "console-host", "vault", "db", "backup", "restore", "jira", "system",
    "design", "group-chat", "teams", "schedule", "spec", "export",
];

/// Switch for the Rust-only developer doors (`token`, `check-claude`): the TS binary has neither,
/// so a plain `ppm token` is an unknown command and these answer only where a test or the trial
/// script names the variable.
pub(crate) const DEV_DOORS_ENV: &str = "PPM_RS_DEV_DOORS";

pub(crate) fn dev_doors_on() -> bool {
    env::var(DEV_DOORS_ENV).is_ok_and(|v| v == "1")
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// `-V` / `--version`: the version on stdout, exit 0.
    Version,
    /// `-h` / `--help`: the root help on stdout, exit 0.
    Help,
    /// Commander's error text for stderr, exit 1.
    Error(String),
}

fn stub_root(aliases: &[String]) -> cmdr::Cmd {
    let mut root = cmdr::Cmd::program("ppm", "", VERSION)
        .opt("--profile <name>", "")
        .opt("--instance <pid|id>", "");
    for name in ROOT_NAMES.iter().copied().chain(aliases.iter().map(String::as_str)) {
        root = root.sub(cmdr::Cmd::new(name, "").allow_unknown_option().allow_excess_arguments());
    }
    root
}

/// What Commander's root does with `tail` (argv after the program name and the profile options)
/// when its first word names no command. `aliases` are the extension aliases in force.
pub(crate) fn classify(tail: &[String], aliases: &[String]) -> Outcome {
    let first_is_word = tail.first().is_some_and(|t| !t.starts_with('-'));
    let named: &[String] = if first_is_word { aliases } else { &[] };
    match cmdr::parse(&stub_root(named), tail) {
        Err(exit) if exit.code == 0 && exit.stdout == format!("{VERSION}\n") => Outcome::Version,
        Err(exit) if exit.code == 0 => Outcome::Help,
        Err(exit) => Outcome::Error(exit.stderr),
        // The word is a TS command this binary does not have (yet): unknown here, no suggestion.
        Ok(_) => {
            let word = tail.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or("");
            Outcome::Error(format!("error: unknown command '{word}'\n"))
        }
    }
}

fn is_ppm_binary(argv0: &str) -> bool {
    Path::new(argv0)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| matches!(n.to_ascii_lowercase().as_str(), "ppm" | "ppm.exe"))
}

fn alias_names(parsed: &ProfileArgv) -> Vec<String> {
    let env_profile = env::var(PROFILE_ENV).ok();
    let Ok(profile) = resolve_cli_profile(parsed.profile.as_deref(), env_profile.as_deref()) else {
        return Vec::new();
    };
    CliContext::from_profile(profile, parsed.instance.clone())
        .map(|ctx| slice_d::extension_alias_names(&ctx))
        .unwrap_or_default()
}

/// Called by `main.rs` once every command, extension alias and internal mode has declined the
/// argv. Returns `None` when the argv is for the legacy bare-server start (no word at all, or an
/// option first in a binary not named `ppm`, which the paired harnesses use for scratch servers).
/// `-V` / `-h` answer through the CLI's own root forms, so the argv to run is returned; anything
/// else is Commander's error, printed here before the process exits.
pub(crate) fn guard(parsed: &ProfileArgv) -> Option<ProfileArgv> {
    let tail = &parsed.argv[1.min(parsed.argv.len())..];
    let first = tail.first()?;
    let named_door = dev_doors_on() && matches!(first.as_str(), "token" | "check-claude");
    let ppm_binary = parsed.argv.first().is_some_and(|a| is_ppm_binary(a));
    if named_door || (first.starts_with('-') && !ppm_binary) {
        return None;
    }
    let aliases = if first.starts_with('-') { Vec::new() } else { alias_names(parsed) };
    let root_form = |flag: &str| {
        Some(ProfileArgv { argv: vec![parsed.argv[0].clone(), flag.to_owned()], ..parsed.clone() })
    };
    match classify(tail, &aliases) {
        Outcome::Version => root_form("--version"),
        Outcome::Help => root_form("--help"),
        Outcome::Error(text) => {
            eprint!("{text}");
            std::process::exit(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn err(a: &[&str], aliases: &[&str]) -> String {
        let aliases: Vec<String> = aliases.iter().map(|s| s.to_string()).collect();
        match classify(&tail(a), &aliases) {
            Outcome::Error(t) => t,
            other => panic!("{a:?}: {other:?}"),
        }
    }

    #[test]
    fn unknown_word_is_commanders_error_with_a_suggestion() {
        assert_eq!(err(&["bogus"], &[]), "error: unknown command 'bogus'\n(Did you mean logs?)\n");
        assert_eq!(err(&["sttus"], &[]), "error: unknown command 'sttus'\n(Did you mean status?)\n");
        assert_eq!(err(&["zzzzzz"], &[]), "error: unknown command 'zzzzzz'\n");
        assert_eq!(err(&["bogus", "-x"], &[]), "error: unknown command 'bogus'\n(Did you mean logs?)\n");
        assert_eq!(err(&["bogus", "extra"], &[]), "error: unknown command 'bogus'\n(Did you mean logs?)\n");
        assert_eq!(err(&["--", "bogus"], &[]), "error: unknown command 'bogus'\n(Did you mean logs?)\n");
    }

    #[test]
    fn a_leading_option_is_an_unknown_option() {
        assert_eq!(err(&["-x"], &[]), "error: unknown option '-x'\n");
        assert_eq!(err(&["-x", "bogus"], &[]), "error: unknown option '-x'\n");
        assert_eq!(err(&["--minimal"], &[]), "error: unknown option '--minimal'\n");
    }

    #[test]
    fn version_and_help_win_wherever_they_stand() {
        assert_eq!(classify(&tail(&["bogus", "--help"]), &[]), Outcome::Help);
        assert_eq!(classify(&tail(&["bogus", "-h"]), &[]), Outcome::Help);
        assert_eq!(classify(&tail(&["-x", "--help"]), &[]), Outcome::Help);
        assert_eq!(classify(&tail(&["--help", "-x"]), &[]), Outcome::Help);
        assert_eq!(classify(&tail(&["bogus", "--version"]), &[]), Outcome::Version);
        assert_eq!(classify(&tail(&["-x", "--version"]), &[]), Outcome::Version);
        assert_eq!(classify(&tail(&["bogus", "--help", "--version"]), &[]), Outcome::Version);
    }

    #[test]
    fn aliases_do_not_change_where_a_root_option_counts() {
        let aliases = ["hello".to_owned()];
        assert_eq!(classify(&tail(&["bogus", "--help"]), &aliases), Outcome::Help);
        assert_eq!(classify(&tail(&["bogus", "--version"]), &aliases), Outcome::Version);
        assert_eq!(classify(&tail(&["-x", "--help"]), &aliases), Outcome::Help);
    }

    #[test]
    fn a_ts_command_this_binary_lacks_is_an_unknown_command() {
        assert_eq!(err(&["console-host"], &[]), "error: unknown command 'console-host'\n");
    }

    #[test]
    fn aliases_join_the_suggestions_only_after_a_word() {
        assert_eq!(
            err(&["guardhelo"], &["guardhello"]),
            "error: unknown command 'guardhelo'\n(Did you mean guardhello?)\n"
        );
        assert_eq!(err(&["--versio"], &["hello"]), "error: unknown option '--versio'\n(Did you mean --version?)\n");
    }

    #[test]
    fn every_root_name_the_cli_routes_is_listed() {
        for name in ROOT_NAMES.iter().filter(|n| **n != "console-host") {
            let argv = vec!["ppm".to_owned(), (*name).to_owned()];
            assert!(super::super::is_cli_subcommand(&argv), "{name} is in ROOT_NAMES but not routed");
        }
    }
}
