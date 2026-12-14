//! The arguments that name what to read from each input object: property names, calculated
//! properties (`@{ n = 'MB'; e = { $_.WS / 1MB } }`) and the script blocks Where-Object,
//! ForEach-Object and friends run over their input. Port of `powershell-property-arguments.ts`.
//!
//! These are the only places a script block is accepted, and its body is judged by the same rules
//! as the script around it.

use super::{
    ast::{child_of, is_constant, is_node, list, node_type, sole_expression, str_prop},
    judge::{judge_script_block, judge_statement},
    scope::{member_refusal, PsScope, Refusal},
};
use serde_json::Value;

/// A script block given to a cmdlet that runs it over its input.
pub(crate) fn judge_script_block_argument(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    if node_type(n) != "ScriptBlockExpressionAst" {
        return Some("a value other than a script block".into());
    }
    judge_script_block(child_of(n, "ScriptBlock", "ScriptBlockAst"), s)
}

/// A property name read from every input object: literal, no wildcard, not a secret-bearing member.
fn judge_property_name(n: &Value) -> Refusal {
    let name = if node_type(n) == "StringConstantExpressionAst" { str_prop(n, "Value") } else { None };
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return Some("a property name PPM cannot read".into());
    };
    // `*` selects every property, the secret-bearing ones included.
    if name.contains(['*', '?', '[', ']']) {
        return Some(format!("the property pattern {name} may select members that reveal secrets"));
    }
    member_refusal(name)
}

/// PowerShell matches a calculated property's keys by prefix (`ex` is `expression`), so a key is
/// read as the expression whenever it could be one; the other recognised keys hold plain values.
const VALUE_KEYS: &[&str] = &["name", "label", "width", "alignment", "formatstring", "ascending", "descending"];

fn judge_calculated_property(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    static NULL: Value = Value::Null;
    for pair in list(n, "KeyValuePairs").unwrap_or(std::slice::from_ref(&NULL)) {
        let Some(pair) = pair.as_array().filter(|p| p.len() == 2 && is_node(&p[0]) && is_constant(Some(&p[0]))) else {
            return Some("a calculated property PPM cannot read".into());
        };
        let key = str_prop(&pair[0], "Value").unwrap_or("").to_lowercase();
        if !key.is_empty() && "expression".starts_with(key.as_str()) {
            let Some(expr) = sole_expression(Some(&pair[1])) else {
                return Some("a calculated property's expression PPM cannot read".into());
            };
            let r = if node_type(expr) == "ScriptBlockExpressionAst" {
                judge_script_block_argument(expr, s)
            } else {
                judge_property_name(expr)
            };
            if r.is_some() {
                return r;
            }
        } else if !key.is_empty() && VALUE_KEYS.iter().any(|k| k.starts_with(key.as_str())) {
            let r = if is_node(&pair[1]) {
                judge_statement(Some(&pair[1]), s)
            } else {
                Some("a calculated property PPM cannot read".into())
            };
            if r.is_some() {
                return r;
            }
        } else {
            let shown = if key.is_empty() { "?" } else { key.as_str() };
            return Some(format!("the calculated property key {shown} is not one PPM knows"));
        }
    }
    None
}

/// `-Property` and friends: one item or a list of names, calculated properties and script blocks.
pub(crate) fn judge_properties(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let items: &[Value] = if node_type(n) == "ArrayLiteralAst" {
        match list(n, "Elements") {
            Some(items) => items,
            None => return Some("a property list PPM cannot read".into()),
        }
    } else {
        std::slice::from_ref(n)
    };
    for item in items {
        if !is_node(item) {
            return Some("a property PPM cannot read".into());
        }
        let r = match node_type(item) {
            "HashtableAst" => judge_calculated_property(item, s),
            "ScriptBlockExpressionAst" => judge_script_block_argument(item, s),
            _ => judge_property_name(item),
        };
        if r.is_some() {
            return r;
        }
    }
    None
}
