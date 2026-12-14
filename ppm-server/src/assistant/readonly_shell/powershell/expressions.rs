//! The expression half of the PowerShell judge: constants, strings, variables, members, types and
//! operators. Port of `powershell-readonly-expressions.ts`.
//!
//! Everything not listed asks — in particular a script block, which is only accepted where a
//! cmdlet runs it over its input (the command judge decides those positions).

use super::{
    ast::{child, child_of, is_constant, is_empty, is_false, is_node, is_true, list, node_type, str_prop, type_name, variable_path},
    judge::{judge_statement, judge_statement_block},
    scope::{is_readable_env, member_refusal, PsScope, Refusal, READABLE_AUTOMATIC},
};
use serde_json::Value;

/// Types a script may name: plain values and `[math]`. Lower-cased without `System.`.
const ALLOWED_TYPES: &[&str] = &[
    "int", "int32", "long", "int64", "double", "decimal", "string", "bool", "boolean", "datetime", "timespan", "math",
    "pscustomobject", "management.automation.pscustomobject", "array", "hashtable", "collections.hashtable",
];

fn static_methods(type_key: &str) -> &'static [&'static str] {
    match type_key {
        "math" => &["min", "max", "round", "floor", "ceiling", "abs", "truncate"],
        "datetime" => &["parse"],
        _ => &[],
    }
}

fn static_properties(type_key: &str) -> &'static [&'static str] {
    match type_key {
        "datetime" => &["now", "utcnow"],
        _ => &[],
    }
}

/// Methods a script may call on any object. The receiver's type is unknown when the script is
/// judged, so a name is listed only when nothing a read can produce gives it a side effect — which
/// is why `Replace` is not here: on a `FileInfo` from `Get-Item` it overwrites a file. The
/// `-replace` operator does the string's job.
const INSTANCE_METHODS: &[&str] = &[
    "substring", "tostring", "touniversaltime", "tolocaltime", "tolower", "toupper", "trim", "trimstart", "trimend", "split",
    "contains", "startswith", "endswith", "indexof", "padleft", "padright", "addseconds", "addminutes", "addhours",
    "adddays", "gettype",
];

const PLAIN_BINARY_OPERATORS: &[&str] =
    &["Plus", "Minus", "Multiply", "Divide", "Rem", "DotDot", "Format", "And", "Or", "Xor", "Band", "Bor", "Bxor", "Shl", "Shr", "Join"];
/// Comparisons, each in its case-insensitive (`I…`) and case-sensitive (`C…`) token.
const COMPARISON_OPERATORS: &[&str] = &[
    "eq", "ne", "ge", "gt", "lt", "le", "like", "notlike", "match", "notmatch", "replace", "contains", "notcontains", "in", "notin",
    "split",
];
/// `-is`, `-isnot` and `-as` resolve their right side as a type, which must then be an allowed one.
const TYPE_OPERATORS: &[&str] = &["Is", "IsNot", "As"];
const UNARY_OPERATORS: &[&str] = &["Not", "Exclaim", "Minus", "Plus", "Bnot", "Join", "Isplit", "Csplit"];
const STEP_OPERATORS: &[&str] = &["PlusPlus", "MinusMinus", "PostfixPlusPlus", "PostfixMinusMinus"];

fn is_binary_operator(op: &str) -> bool {
    if PLAIN_BINARY_OPERATORS.contains(&op) {
        return true;
    }
    op.strip_prefix('I').or_else(|| op.strip_prefix('C')).is_some_and(|rest| COMPARISON_OPERATORS.contains(&rest))
}

/// `System.Int32` → `int32`; an array of a type (`System.String[]`) is judged as the type.
pub(crate) fn normalize_type_name(full_name: &str) -> String {
    let lower = full_name.to_lowercase();
    let lower = lower.strip_prefix("system.").unwrap_or(&lower);
    lower.strip_suffix("[]").unwrap_or(lower).to_owned()
}

pub(crate) fn judge_type_name(full_name: Option<&str>) -> Refusal {
    match full_name.filter(|f| !f.is_empty()) {
        None => Some("a type PPM cannot read".into()),
        Some(full) if ALLOWED_TYPES.contains(&normalize_type_name(full).as_str()) => None,
        Some(full) => Some(format!("the type [{full}] is not one PPM knows to be harmless")),
    }
}

/// A plain local variable as written on the left of `=` or after `foreach (`.
pub(crate) fn local_variable_name(n: Option<&Value>) -> Option<String> {
    let n = n.filter(|n| node_type(n) == "VariableExpressionAst" && is_false(n, "Splatted"))?;
    let path = variable_path(n)?;
    (path.is_unqualified && !path.is_drive_qualified).then(|| path.user_path.to_owned())
}

fn judge_variable_read(n: &Value, s: &PsScope<'_>) -> Refusal {
    if !is_false(n, "Splatted") {
        return Some("splatting passes parameters PPM cannot see".into());
    }
    let Some(path) = variable_path(n) else {
        return Some("a variable PPM cannot read".into());
    };
    if path.is_drive_qualified {
        // `split(":", 2)` in JavaScript keeps the first two pieces and drops the rest.
        let mut parts = path.user_path.split(':');
        let drive = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        if drive.to_lowercase() == "env" && is_readable_env(name) {
            return None;
        }
        return Some(format!("reading ${} may reveal a secret", path.user_path));
    }
    if !path.is_unqualified {
        return Some(format!("${} reaches outside the script's own variables", path.user_path));
    }
    let name = path.user_path.to_lowercase();
    if READABLE_AUTOMATIC.contains(&name.as_str()) || s.locals.contains(&name) {
        return None;
    }
    Some(format!("${} is not a variable the script set", path.user_path))
}

fn judge_member(n: &Value, s: &mut PsScope<'_>, invoked: bool) -> Refusal {
    let name = child_of(n, "Member", "StringConstantExpressionAst").and_then(|m| str_prop(m, "Value")).filter(|v| !v.is_empty());
    let Some(name) = name else {
        return Some("a member named by an expression PPM cannot read".into());
    };
    if let Some(denied) = member_refusal(name) {
        return Some(denied);
    }
    if !is_empty(n.get("GenericTypeArguments")) {
        return Some("a generic method call".into());
    }
    let Some(target) = child(n, "Expression") else {
        return Some("a member of something PPM cannot read".into());
    };
    let lower = name.to_lowercase();
    if is_true(n, "Static") {
        let ty = if node_type(target) == "TypeExpressionAst" { type_name(target, "TypeName") } else { None };
        let key = ty.map(normalize_type_name).unwrap_or_default();
        let allowed = if invoked { static_methods(&key) } else { static_properties(&key) };
        return if allowed.contains(&lower.as_str()) {
            None
        } else {
            Some(format!("[{}]::{name} is not a static member PPM knows to only read", ty.unwrap_or("?")))
        };
    }
    if !is_false(n, "Static") {
        return Some("a member access PPM cannot read".into());
    }
    if invoked && !INSTANCE_METHODS.contains(&lower.as_str()) {
        return Some(format!("the method {name}() is not one PPM knows to only read"));
    }
    judge_expression(Some(target), s)
}

fn judge_conversion_type(n: &Value) -> Refusal {
    judge_type_name(child_of(n, "Type", "TypeConstraintAst").and_then(|c| type_name(c, "TypeName")))
}

fn judge_binary(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let op = str_prop(n, "Operator").unwrap_or("");
    let right = child(n, "Right");
    if TYPE_OPERATORS.contains(&op) {
        let Some(right) = right.filter(|r| node_type(r) == "TypeExpressionAst") else {
            return Some(format!("-{} with a type named by a string", op.to_lowercase()));
        };
        return judge_type_name(type_name(right, "TypeName")).or_else(|| judge_expression(child(n, "Left"), s));
    }
    if !is_binary_operator(op) {
        return Some(format!("the operator {op} is not one PPM knows to only compute"));
    }
    judge_expression(child(n, "Left"), s).or_else(|| judge_expression(right, s))
}

fn judge_unary(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let op = str_prop(n, "TokenKind").unwrap_or("");
    let operand = child(n, "Child");
    if STEP_OPERATORS.contains(&op) {
        let known = local_variable_name(operand).is_some_and(|name| s.locals.contains(&name.to_lowercase()));
        return if known { None } else { Some("++ or -- on something other than the script's own variable".into()) };
    }
    if UNARY_OPERATORS.contains(&op) {
        judge_expression(operand, s)
    } else {
        Some(format!("the operator {op} is not one PPM knows to only compute"))
    }
}

fn judge_hashtable(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let Some(pairs) = list(n, "KeyValuePairs") else {
        return Some("a hashtable PPM cannot read".into());
    };
    for pair in pairs {
        let Some(pair) = pair.as_array().filter(|p| p.len() == 2 && is_node(&p[0]) && is_node(&p[1])) else {
            return Some("a hashtable entry PPM cannot read".into());
        };
        if !is_constant(Some(&pair[0])) {
            return Some("a hashtable key computed by an expression".into());
        }
        if let Some(r) = judge_statement(Some(&pair[1]), s) {
            return Some(r);
        }
    }
    None
}

pub(crate) fn judge_expressions(values: Option<&[Value]>, s: &mut PsScope<'_>) -> Refusal {
    let Some(values) = values else {
        return Some("a list PPM cannot read".into());
    };
    for v in values {
        if let Some(r) = judge_expression(is_node(v).then_some(v), s) {
            return Some(r);
        }
    }
    None
}

pub(crate) fn judge_expression(n: Option<&Value>, s: &mut PsScope<'_>) -> Refusal {
    let Some(n) = n else {
        return Some("an expression PPM cannot read".into());
    };
    match node_type(n) {
        "StringConstantExpressionAst" | "ConstantExpressionAst" => None,
        "ExpandableStringExpressionAst" => judge_expressions(list(n, "NestedExpressions"), s),
        "VariableExpressionAst" => judge_variable_read(n, s),
        "MemberExpressionAst" => judge_member(n, s, false),
        "InvokeMemberExpressionAst" => judge_member(n, s, true).or_else(|| judge_expressions(list(n, "Arguments"), s)),
        "TypeExpressionAst" => judge_type_name(type_name(n, "TypeName")),
        "ConvertExpressionAst" => judge_conversion_type(n).or_else(|| judge_expression(child(n, "Child"), s)),
        "BinaryExpressionAst" => judge_binary(n, s),
        "UnaryExpressionAst" => judge_unary(n, s),
        "ParenExpressionAst" => judge_statement(child(n, "Pipeline"), s),
        "SubExpressionAst" | "ArrayExpressionAst" => judge_statement_block(child_of(n, "SubExpression", "StatementBlockAst"), s),
        "ArrayLiteralAst" => judge_expressions(list(n, "Elements"), s),
        "HashtableAst" => judge_hashtable(n, s),
        "IndexExpressionAst" => judge_expression(child(n, "Target"), s).or_else(|| judge_expression(child(n, "Index"), s)),
        "ScriptBlockExpressionAst" => Some("a script block outside the cmdlets that run one over their input".into()),
        other => Some(format!("{other} is not syntax PPM judges")),
    }
}
