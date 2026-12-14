//! One command of a pipeline: a cmdlet from the table (`cmdlet_specs.rs`), bound parameter by
//! parameter, or a native program judged by the shared program specs. Port of
//! `powershell-command-judge.ts`.
//!
//! The call operators `&` and `.` ask whatever follows them, and so does any name not on either list.

use super::{
    ast::{child, child_of, is_false, is_node, list, literal_texts, node_type, str_prop},
    cmdlet_rules::judge_cmdlet_rules,
    cmdlet_specs::{common_alias, common_param, is_builtin_alias, resolve_cmdlet, CmdletSpec, ParamKind},
    expressions::judge_expression,
    path_args::judge_path_argument,
    property_args::{judge_properties, judge_script_block_argument},
    scope::{is_assignable_local, member_refusal, PsScope, Refusal},
};
use crate::assistant::readonly_shell::{command_specs, judge_working_directory, ShellVerdict};
use serde_json::Value;

/// One value given to a cmdlet parameter: an argument node, or `true`/`false` for a switch.
#[derive(Clone, Copy, Debug)]
pub(crate) enum BoundValue<'a> {
    Node(&'a Value),
    Switch(bool),
}

/// A cmdlet's arguments after binding: parameter name → the values given to it, in binding order.
#[derive(Default)]
pub(crate) struct BoundArgs<'a> {
    entries: Vec<(String, Vec<BoundValue<'a>>)>,
}

impl<'a> BoundArgs<'a> {
    pub(crate) fn get(&self, param: &str) -> Option<&[BoundValue<'a>]> {
        self.entries.iter().find(|(p, _)| p == param).map(|(_, v)| v.as_slice())
    }
    pub(crate) fn has(&self, param: &str) -> bool {
        self.get(param).is_some()
    }
    fn push(&mut self, param: &str, value: BoundValue<'a>) {
        match self.entries.iter_mut().find(|(p, _)| p == param) {
            Some((_, values)) => values.push(value),
            None => self.entries.push((param.to_owned(), vec![value])),
        }
    }
}

/// Programs a script may call by name. Names PowerShell treats as aliases (`ls`, `cat`, `sort`)
/// and names Windows gives another program (`find`, `date`, `echo`) are not here.
const NATIVE_PROGRAMS: &[&str] = &[
    "git", "rg", "sqlite3", "docker", "whoami", "hostname", "du", "df", "head", "tail", "wc", "grep", "cut", "tr", "uniq", "stat",
    "file", "which", "uname", "nproc", "free",
];
const ACTIONS: &[&str] = &["silentlycontinue", "stop", "continue", "ignore"];

/// `previous` holds the labels of the commands before this one in the pipeline. `Ok` carries this
/// command's label (the cmdlet's lower-cased name, or `native:<program>`).
pub(crate) fn judge_command(n: &Value, previous: &[String], s: &mut PsScope<'_>) -> Result<String, String> {
    if str_prop(n, "InvocationOperator") != Some("Unknown") {
        return Err("the call operator & or . runs whatever follows it".into());
    }
    if !matches!(n.get("DefiningKeyword"), None | Some(Value::Null)) {
        return Err("a dynamic keyword".into());
    }
    let elements = list(n, "CommandElements");
    let head = elements.and_then(|e| e.first());
    let plain_word = head.is_some_and(|h| {
        is_node(h) && node_type(h) == "StringConstantExpressionAst" && str_prop(h, "StringConstantType") == Some("BareWord")
    });
    let (Some(elements), Some(head), true) = (elements, head, plain_word) else {
        return Err("a command named by something other than a plain word".into());
    };
    let name = str_prop(head, "Value").unwrap_or("");
    if let Some(redirect) = judge_redirections(n) {
        return Err(redirect);
    }
    let args = &elements[1..];
    if let Some(spec) = resolve_cmdlet(name, &s.platform) {
        return match judge_cmdlet(spec, args, previous, s) {
            Some(refusal) => Err(refusal),
            None => Ok(spec.name.to_lowercase()),
        };
    }
    let lower = name.to_lowercase();
    let program = lower.strip_suffix(".exe").unwrap_or(&lower);
    if NATIVE_PROGRAMS.contains(&program) && !is_builtin_alias(program) {
        return match judge_native(program, args, !previous.is_empty(), s) {
            Some(refusal) => Err(refusal),
            None => Ok(format!("native:{program}")),
        };
    }
    Err(format!("{name} is not a command PPM knows to only read"))
}

fn variable_name(n: &Value) -> String {
    n.get("VariablePath").and_then(|p| p.get("UserPath")).and_then(Value::as_str).map(str::to_lowercase).unwrap_or_default()
}

fn param_kind(spec: &CmdletSpec, param: &str) -> Option<ParamKind> {
    spec.param(param).or_else(|| common_param(param))
}

fn bind<'a>(spec: &CmdletSpec, args: &'a [Value]) -> Result<BoundArgs<'a>, String> {
    let mut bound = BoundArgs::default();
    let add = |bound: &mut BoundArgs<'a>, param: &str, value: BoundValue<'a>| -> Refusal {
        if bound.get(param).is_some_and(|v| !v.is_empty()) && !spec.repeatable.contains(&param) {
            return Some(format!("-{param} is given twice"));
        }
        bound.push(param, value);
        None
    };
    let mut positionals = 0usize;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if !is_node(arg) {
            return Err("an argument PPM cannot read".into());
        }
        if node_type(arg) != "CommandParameterAst" {
            let is_block = node_type(arg) == "ScriptBlockExpressionAst";
            let param = match spec.positional_for {
                Some(positional_for) => positional_for(positionals, is_block),
                None => spec.positional.iter().copied().find(|p| !bound.has(p)),
            };
            positionals += 1;
            let Some(param) = param else {
                return Err(format!("{} was given more arguments than PPM binds", spec.name));
            };
            if let Some(r) = add(&mut bound, param, BoundValue::Node(arg)) {
                return Err(r);
            }
            i += 1;
            continue;
        }
        let written = str_prop(arg, "ParameterName").unwrap_or("").to_lowercase();
        let param = spec.alias(&written).or_else(|| common_alias(&written)).map(str::to_owned).unwrap_or_else(|| written.clone());
        let kind = param_kind(spec, &param);
        let Some(kind) = kind.filter(|_| written != "-") else {
            return Err(format!("-{written} is not a parameter PPM knows {} to only read with", spec.name));
        };
        let attached = child(arg, "Argument");
        let value = if kind == ParamKind::Switch {
            match attached {
                None => BoundValue::Switch(true),
                Some(a) if node_type(a) == "VariableExpressionAst" && matches!(variable_name(a).as_str(), "true" | "false") => {
                    BoundValue::Switch(variable_name(a) == "true")
                }
                Some(_) => return Err(format!("-{written} given a value PPM cannot read")),
            }
        } else if let Some(a) = attached {
            BoundValue::Node(a)
        } else {
            match args.get(i + 1) {
                Some(next) if is_node(next) && node_type(next) != "CommandParameterAst" => {
                    i += 1;
                    BoundValue::Node(next)
                }
                _ => return Err(format!("-{written} is missing its value")),
            }
        };
        if let Some(r) = add(&mut bound, &param, value) {
            return Err(r);
        }
        i += 1;
    }
    Ok(bound)
}

fn judge_cmdlet(spec: &CmdletSpec, args: &[Value], previous: &[String], s: &mut PsScope<'_>) -> Refusal {
    if spec.source && !previous.is_empty() {
        return Some(format!("{} must start its pipeline: given input, it would read what it was handed", spec.name));
    }
    let bound = match bind(spec, args) {
        Ok(bound) => bound,
        Err(refusal) => return Some(refusal),
    };
    let recursive = spec
        .recursive_when
        .iter()
        .any(|p| bound.get(p).is_some_and(|values| values.iter().any(|v| !matches!(v, BoundValue::Switch(false)))));
    let mut path_given = false;
    for (param, values) in &bound.entries {
        let kind = param_kind(spec, param).expect("a bound parameter has a kind");
        for value in values {
            if matches!(kind, ParamKind::Path | ParamKind::LiteralPath) {
                path_given = true;
            }
            let r = match value {
                BoundValue::Switch(_) => None,
                BoundValue::Node(node) => judge_value(kind, node, s, recursive),
            };
            if let Some(r) = r {
                return Some(format!("{} -{param}: {r}", spec.name));
            }
        }
    }
    if !path_given && spec.needs_path {
        return Some(format!("{} was given no path", spec.name));
    }
    if !path_given && spec.uses_cwd {
        if let ShellVerdict::Ask(reason) = judge_working_directory(s.ctx, recursive) {
            return Some(reason);
        }
    }
    judge_cmdlet_rules(spec, &bound, previous)
}

fn string_constant(value: &Value) -> Option<&str> {
    if node_type(value) == "StringConstantExpressionAst" {
        str_prop(value, "Value")
    } else {
        None
    }
}

fn judge_value(kind: ParamKind, value: &Value, s: &mut PsScope<'_>, recursive: bool) -> Refusal {
    match kind {
        ParamKind::Path | ParamKind::LiteralPath => judge_path_argument(value, s, kind == ParamKind::LiteralPath, recursive),
        ParamKind::Text => match literal_texts(value) {
            Some(_) => None,
            None => Some("a value computed by an expression where PPM needs a literal".into()),
        },
        ParamKind::Pattern => {
            let names_in_folder = literal_texts(value).is_some_and(|texts| {
                texts.iter().all(|t| !t.is_empty() && !t.contains(['\\', '/', ':']) && !t.contains(".."))
            });
            if names_in_folder {
                None
            } else {
                Some("a name pattern that is not a literal name in the folder".into())
            }
        }
        ParamKind::Expr => judge_expression(Some(value), s),
        ParamKind::Props => judge_properties(value, s),
        ParamKind::Member => match string_constant(value).filter(|n| !n.is_empty()) {
            Some(name) if !name.contains(['*', '?', '[', ']']) => member_refusal(name),
            _ => Some("a member name that is not a literal".into()),
        },
        ParamKind::Block => judge_script_block_argument(value, s),
        ParamKind::Action => match string_constant(value).filter(|a| !a.is_empty()) {
            Some(action) if ACTIONS.contains(&action.to_lowercase().as_str()) => None,
            _ => Some("an action other than SilentlyContinue, Stop, Continue or Ignore".into()),
        },
        ParamKind::ErrorVariable => {
            let name = string_constant(value).map(|n| n.strip_prefix('+').unwrap_or(n)).filter(|n| !n.is_empty());
            match name {
                Some(name) if is_assignable_local(name) && name.to_lowercase() != "null" => {
                    s.locals.insert(name.to_lowercase());
                    None
                }
                _ => Some("an error variable that is not a plain local name".into()),
            }
        }
        ParamKind::Switch => Some("a switch given a value".into()),
    }
}

/// A program's argument as it receives it. Only literal words and strings are accepted, never a
/// variable or expression, and never what Windows PowerShell passes on differently from how it is
/// written: an empty string (dropped), a `"` or a trailing `\` (re-quoted with known bugs), `-x:v`
/// (split in two), `--` (dropped by some versions) or a leading `~` (passed on unexpanded).
fn native_argument(n: &Value, s: &PsScope<'_>) -> Result<String, String> {
    if node_type(n) == "CommandParameterAst" {
        let name = str_prop(n, "ParameterName").filter(|name| !name.is_empty() && *name != "-");
        return match name {
            Some(name) if child(n, "Argument").is_none() => Ok(format!("-{name}")),
            _ => Err("a program argument PowerShell may pass on differently from how it is written".into()),
        };
    }
    let ty = str_prop(n, "StringConstantType");
    let value = match node_type(n) {
        "ConstantExpressionAst" => str_prop(n, "Value"),
        "StringConstantExpressionAst" if !matches!(ty, Some("SingleQuotedHereString" | "DoubleQuotedHereString")) => str_prop(n, "Value"),
        _ => None,
    };
    let Some(value) = value else {
        return Err("a program argument computed by an expression".into());
    };
    if node_type(n) == "ConstantExpressionAst" && !(!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())) {
        return Err("a numeric program argument PowerShell may rewrite".into());
    }
    if value.is_empty() || value.contains('"') || value.ends_with('\\') || value.starts_with('~') || value.starts_with("--%") {
        let quoted = serde_json::to_string(value).unwrap_or_default();
        return Err(format!("the program argument {quoted} may reach the program differently from how it is written"));
    }
    if s.platform != "win32" && ty == Some("BareWord") && value.contains(['*', '?', '[', ']']) {
        return Err("a bare word PowerShell expands as a wildcard".into());
    }
    Ok(value.to_owned())
}

fn judge_native(program: &str, args: &[Value], piped: bool, s: &PsScope<'_>) -> Refusal {
    if piped && !command_specs::is_pipe_filter(program) {
        return Some(format!("{program} after | is not a filter that only reads its input"));
    }
    let mut argv = vec![program.to_owned()];
    for arg in args {
        if !is_node(arg) {
            return Some("a program argument PPM cannot read".into());
        }
        match native_argument(arg, s) {
            Ok(value) => argv.push(value),
            Err(refusal) => return Some(refusal),
        }
    }
    let mut ctx = s.ctx.clone();
    ctx.platform = Some(s.platform.clone());
    match command_specs::judge_native_argv_with_policy(&argv, &ctx, false) {
        ShellVerdict::Ask(reason) => Some(reason),
        ShellVerdict::Readonly(_) => None,
    }
}

/// Output may only be discarded (`>$null`, `2>$null`, `*>$null`) or have errors joined to it (`2>&1`).
pub(crate) fn judge_redirections(n: &Value) -> Refusal {
    let Some(redirections) = list(n, "Redirections") else {
        return Some("a redirection PPM cannot read".into());
    };
    for r in redirections {
        if !is_node(r) {
            return Some("a redirection PPM cannot read".into());
        }
        if node_type(r) == "MergingRedirectionAst"
            && str_prop(r, "FromStream") == Some("Error")
            && str_prop(r, "ToStream") == Some("Output")
        {
            continue;
        }
        let target = child_of(r, "Location", "VariableExpressionAst");
        if node_type(r) == "FileRedirectionAst" && target.is_some_and(|t| is_false(t, "Splatted") && variable_name(t) == "null") {
            continue;
        }
        return Some("a redirection that writes somewhere other than $null".into());
    }
    None
}
