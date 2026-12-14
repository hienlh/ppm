//! What every part of the PowerShell judge reads: the context the command is judged against and
//! the local variables the script has assigned so far. Port of `powershell-judge-scope.ts`.
//!
//! A rule answers `None` when the construct only reads, or a short English reason when it must ask.

use crate::assistant::tool_policy::PolicyContext;
use std::collections::HashSet;

pub(crate) type Refusal = Option<String>;

pub(crate) struct PsScope<'a> {
    pub ctx: &'a PolicyContext,
    /// The platform whose shell runs the script; decides which aliases exist.
    pub platform: String,
    /// Lower-cased names of plain local variables assigned earlier in the script.
    pub locals: HashSet<String>,
    /// Whether the caller gave the environment the command runs with, so a `$env:` folder in a
    /// path can be filled in. A Claude call carries the CLI's environment; a Codex approval
    /// carries none, and there such a path asks, as in TypeScript.
    pub env_given: bool,
}

/// Names a script may not assign to: PowerShell's automatic variables and the preference variables
/// that change how later commands behave (`$PSDefaultParameterValues` adds parameters PPM never
/// saw, `$PSNativeCommandArgumentPassing` changes what a program receives). Only `$null`
/// (discarding output) and the error/progress/warning preferences are writable.
const RESERVED_VARIABLES: &[&str] = &[
    "_", "psitem", "args", "input", "this", "true", "false", "error", "matches", "myinvocation", "host", "home", "pshome",
    "pwd", "pid", "shellid", "executioncontext", "stacktrace", "psboundparameters", "pscmdlet", "pscommandpath", "psscriptroot",
    "psversiontable", "psculture", "psuiculture", "psdebugcontext", "pssenderinfo", "lastexitcode", "foreach", "switch",
    "event", "eventargs", "eventsubscriber", "sender", "nestedpromptlevel", "profile", "ofs", "outputencoding",
    "psdefaultparametervalues", "psemailserver", "psmoduleautoloadingpreference", "psnativecommandargumentpassing",
    "psnativecommanduseerroractionpreference", "pssessionapplicationname", "pssessionconfigurationname", "pssessionoption",
    "psstyle", "maximumhistorycount", "isglobal", "iscoreclr", "islinux", "ismacos", "iswindows", "enabledexperimentalfeatures",
];
const WRITABLE_PREFERENCES: &[&str] = &["erroractionpreference", "progresspreference", "warningpreference"];

/// Whether `name` (as written after `$`) may be assigned as a plain local variable.
pub(crate) fn is_assignable_local(name: &str) -> bool {
    let lower = name.to_lowercase();
    if lower == "null" || WRITABLE_PREFERENCES.contains(&lower.as_str()) {
        return true;
    }
    let mut chars = lower.chars();
    let starts_with_letter = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    if !starts_with_letter || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return false;
    }
    !RESERVED_VARIABLES.contains(&lower.as_str()) && !lower.ends_with("preference")
}

/// Automatic variables a script may read: the pipeline item, constants and `-match` captures.
pub(crate) const READABLE_AUTOMATIC: &[&str] = &["_", "psitem", "null", "true", "false", "matches"];

/// Environment variables a script may read: folders, never values that may hold a secret.
pub(crate) const READABLE_ENV: &[&str] =
    &["userprofile", "home", "appdata", "localappdata", "temp", "tmp", "programdata", "systemroot"];

pub(crate) fn is_readable_env(name: &str) -> bool {
    READABLE_ENV.contains(&name.to_lowercase().as_str())
}

/// Member names that reach a secret wherever they appear: a process's command line, a service's
/// (`BinaryPathName` in PowerShell 7 — a tunnel service installed with `--token …` carries its
/// token there), the environment `Process.StartInfo` copies from PowerShell's own process on
/// Windows PowerShell, credentials, a window's title (a terminal names its window after the command
/// it runs, `--token …` included), and the reflection doors (`psobject`) through which a name can
/// be reached by a string the judge cannot see.
const DENIED_MEMBERS: &[&str] = &[
    "commandline", "binarypathname", "pathname", "startinfo", "environment", "environmentvariables", "password",
    "securepassword", "credential", "mainwindowtitle", "psobject", "psbase", "psadapted", "psextended",
    "ciminstanceproperties",
];

pub(crate) fn member_refusal(name: &str) -> Refusal {
    DENIED_MEMBERS
        .contains(&name.to_lowercase().as_str())
        .then(|| format!("the member {name} can reveal secrets"))
}
