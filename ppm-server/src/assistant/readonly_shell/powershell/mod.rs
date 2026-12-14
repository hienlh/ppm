//! Whether a PowerShell script the PPM Assistant wants to run only reads what it may read unasked,
//! so it can run without a card. Port of `powershell-readonly-classifier.ts` and the modules under
//! it (TS `services/assistant/readonly-shell/powershell-*.ts`).
//!
//! PowerShell's own parser builds the tree (in the long-lived helper, `helper.rs`) and `judge.rs`
//! walks it against an allowlist. Fails closed at every step: text PPM will not hand to the parser,
//! no PowerShell, a parse error, a helper that crashes or takes longer than 1.5 s, and anything the
//! judge does not know all answer `ask`.

pub(crate) mod ast;
mod cmdlet_rules;
mod cmdlet_specs;
mod command;
mod expressions;
pub(crate) mod helper;
mod helper_script;
pub(crate) mod judge;
mod path_args;
mod property_args;
mod scope;

#[cfg(test)]
mod corpus_tests;
#[cfg(test)]
mod helper_tests;

pub(crate) use ast::PsParseReply;
pub(crate) use helper::shared_powershell_helper;
pub(crate) use judge::judge_powershell_ast;

use super::ShellVerdict;
use crate::assistant::tool_policy::PolicyContext;

/// Something that turns a script into PowerShell's parse tree: the live helper, or a recording.
pub(crate) trait PsParser: Send + Sync {
    fn parse(&self, script: &str) -> PsParseReply;
}

/// Longer than any read-only one-off the Assistant writes; more text is more room for a
/// differential. Counted in UTF-16 code units, as the TypeScript judge counts.
const MAX_SCRIPT_LENGTH: usize = 8192;

/// Control characters other than tab and line breaks, which a command line would not carry intact.
fn has_control_characters(script: &str) -> bool {
    script.chars().any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'))
}

/// The verdict for one script, parsed with `parser`. A lone surrogate (which the TypeScript judge
/// refuses) cannot occur here: a Rust string is valid Unicode by construction, and the JSON the
/// script arrives in is rejected before this when it holds one.
///
/// `env_given`: the caller passed the environment the command runs with (`scope::PsScope::env_given`).
pub(crate) fn classify_powershell_command(script: &str, ctx: &PolicyContext, parser: &dyn PsParser, env_given: bool) -> ShellVerdict {
    if crate::basic::appearance::js_trim(script).is_empty() {
        return ShellVerdict::ask("the command is empty");
    }
    if script.encode_utf16().count() > MAX_SCRIPT_LENGTH {
        return ShellVerdict::ask("the script is longer than PPM judges");
    }
    if has_control_characters(script) {
        return ShellVerdict::ask("the script holds control characters");
    }
    let reply = parser.parse(script);
    judge_powershell_ast(&reply, ctx, env_given)
}
