//! Two rules of the database rule (`block_ppm_db`) that look at what a simple command says rather than at one path:
//!
//! - PPM's own CLI is exempt from the path rule (it goes through the server), except `ppm token`, which prints the access
//!   token, and `ppm init`, every run of which but its help writes it (`--password`, `--no-auth`, or a password it
//!   prompts for or generates).
//! - Inline code (`python -c`, `node -e`, `bun -e`, …) or SQLite's own shell that puts the live database's path
//!   together itself (`Path.home() / '.ppm-rs' / 'ppm-rs.db'`, `process.env.PPM_RS_HOME + '/ppm-rs.db'`), which the
//!   path rule cannot see whole: the words name a database file and a PPM data folder or data-folder variable.
//!
//! Text only, like the rest of the guard: a script file, a path built from pieces that never name the folder, or a
//! renamed program goes unseen. It stops mistakes and casual attempts; it is no boundary.

use super::{
    command::{program_name, Simple},
    is_database_name, paths, runs_inline_code,
};

/// PPM's global options that take a value, in front of the command word.
const GLOBAL_VALUE_OPTIONS: [&str; 2] = ["--profile", "--instance"];
/// `ppm init`'s options that take a value: their value is never read as `-h`.
const INIT_VALUE_OPTIONS: [&str; 7] = ["--password", "-p", "--port", "-s", "--scan", "--device-name", "--profile"];
/// Folders that hold PPM's databases or their backups, as a word of a path.
const DATA_FOLDERS: [&str; 4] = [".ppm", ".ppm-rs", ".ppm-backups", ".ppm-rs-backups"];

/// `ppm token`, or a `ppm init` that is not only asking for its help.
pub(super) fn touches_access_token(simple: &Simple) -> bool {
    let words = &simple.words;
    if words.is_empty() || program_name(&words[0]) != "ppm" {
        return false;
    }
    let mut at = 1;
    while let Some(word) = words.get(at).map(String::as_str) {
        if GLOBAL_VALUE_OPTIONS.contains(&word) {
            at += 2;
        } else if GLOBAL_VALUE_OPTIONS.iter().any(|o| word.starts_with(&format!("{o}="))) {
            at += 1;
        } else {
            break;
        }
    }
    match words.get(at).map(String::as_str) {
        Some("token") => true,
        Some("init") => !asks_help(&words[at + 1..]),
        _ => false,
    }
}

fn asks_help(args: &[String]) -> bool {
    let mut at = 0;
    while let Some(arg) = args.get(at).map(String::as_str) {
        match arg {
            "-h" | "--help" => return true,
            _ if INIT_VALUE_OPTIONS.contains(&arg) => at += 2,
            _ => at += 1,
        }
    }
    false
}

/// Inline code or SQLite's shell whose words name a PPM database file together with a PPM data folder (unless the
/// command sets the home folder in front of itself, which the folder is then read under), or with a PPM data-folder
/// variable while `scratch` is false. `scratch`: the command set such a variable itself, so it names a scratch folder.
pub(super) fn script_names_database(simple: &Simple, scratch: bool) -> bool {
    let Some(first) = simple.words.first() else { return false };
    let program = program_name(first);
    if !(runs_inline_code(&program) || matches!(program.as_str(), "sqlite3" | "sqlite" | "litecli")) {
        return false;
    }
    let text = simple.words[1..].join(" ").to_lowercase();
    let file_words = || text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')));
    if !file_words().any(is_database_name) {
        return false;
    }
    if file_words().any(|w| DATA_FOLDERS.contains(&w)) && !sets_home(simple) {
        return true;
    }
    !scratch
        && text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|w| paths::PPM_HOME_VARS.iter().any(|v| v.eq_ignore_ascii_case(w)))
}

/// The command sets the home folder in front of itself (`HOME=/tmp/h python3 …`), so a folder its code finds under the
/// home folder is a scratch one. A PPM data-folder variable it did not set still names the live folder.
fn sets_home(simple: &Simple) -> bool {
    simple.assigns.iter().any(|a| {
        let name = a.split('=').next().unwrap_or("").trim();
        let name = if crate::ascii_prefix::starts_with_ignore_ascii_case(name, "$env:") { &name[5..] } else { name };
        name.eq_ignore_ascii_case("HOME") || name.eq_ignore_ascii_case("USERPROFILE")
    })
}
