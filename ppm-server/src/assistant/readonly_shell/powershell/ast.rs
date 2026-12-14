//! The PowerShell AST as the parser helper serializes it (`helper_script.rs`).
//! Port of `powershell-ast-types.ts`.
//!
//! Every node is `{ "t": <.NET type name>, <property>: <value>, ... }` with the .NET property
//! names kept, so the judge reads `Left`, `CommandElements` and so on exactly as PowerShell's own
//! documentation names them. Values that are not nodes carry a `$k` marker (`type`, `var`, `ref`,
//! `other`).
//!
//! Nothing here trusts the shape: every accessor answers `None` for a value of the wrong kind, and
//! the judge asks whenever it gets `None` where it needed something.

use serde_json::Value;

/// One reply from the helper.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PsParseReply {
    Ok { count: u64, ast: Value, ps_version: String },
    Err(String),
}

impl PsParseReply {
    pub(crate) fn err(reason: impl Into<String>) -> Self {
        Self::Err(reason.into())
    }

    /// A reply line (or a recorded reply) as the judge's input; anything not shaped like one is a
    /// failed parse. Port of `powershell-ast-helper-process.ts:toReply`.
    pub(crate) fn from_message(msg: &Value, ps_version: &str) -> Self {
        let ast = msg.get("ast");
        if msg.get("ok") == Some(&Value::Bool(true)) {
            if let (Some(count), Some(ast)) = (msg.get("count").and_then(Value::as_f64), ast) {
                if is_node(ast) && count >= 0.0 && count.fract() == 0.0 {
                    return Self::Ok { count: count as u64, ast: ast.clone(), ps_version: ps_version.to_owned() };
                }
            }
        }
        if msg.get("ok") == Some(&Value::Bool(false)) {
            if let Some(error) = msg.get("error").and_then(Value::as_str) {
                return Self::Err(error.to_owned());
            }
        }
        Self::err("PowerShell wrote a malformed reply")
    }
}

/// Whether `v` is an AST node: an object with a string `t`.
pub(crate) fn is_node(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.get("t").is_some_and(Value::is_string))
}

/// The node type, or "" for a value that is not a node.
pub(crate) fn node_type(n: &Value) -> &str {
    n.get("t").and_then(Value::as_str).unwrap_or("")
}

/// `Some(v)` when `v` is a node.
pub(crate) fn as_node(v: &Value) -> Option<&Value> {
    is_node(v).then_some(v)
}

/// The property `key` of `n` when it is a node.
pub(crate) fn child<'a>(n: &'a Value, key: &str) -> Option<&'a Value> {
    n.get(key).filter(|v| is_node(v))
}

/// The property `key` of `n` when it is a node of type `ty`.
pub(crate) fn child_of<'a>(n: &'a Value, key: &str, ty: &str) -> Option<&'a Value> {
    child(n, key).filter(|v| node_type(v) == ty)
}

/// The property `key` of `n` as a list; `null` reads as empty, anything else (missing included) as `None`.
pub(crate) fn list<'a>(n: &'a Value, key: &str) -> Option<&'a [Value]> {
    match n.get(key) {
        Some(Value::Null) => Some(&[]),
        Some(Value::Array(items)) => Some(items.as_slice()),
        _ => None,
    }
}

pub(crate) fn str_prop<'a>(n: &'a Value, key: &str) -> Option<&'a str> {
    n.get(key).and_then(Value::as_str)
}

/// Whether the property `key` is exactly JSON `true`.
pub(crate) fn is_true(n: &Value, key: &str) -> bool {
    n.get(key) == Some(&Value::Bool(true))
}

/// Whether the property `key` is exactly JSON `false`.
pub(crate) fn is_false(n: &Value, key: &str) -> bool {
    n.get(key) == Some(&Value::Bool(false))
}

/// Whether the property `key` is present and JSON `null`.
pub(crate) fn is_null(n: &Value, key: &str) -> bool {
    n.get(key) == Some(&Value::Null)
}

/// The full name of a `{"$k":"type"}` value under `key`.
pub(crate) fn type_name<'a>(n: &'a Value, key: &str) -> Option<&'a str> {
    let v = n.get(key)?.as_object()?;
    if v.get("$k").and_then(Value::as_str) != Some("type") {
        return None;
    }
    v.get("FullName").and_then(Value::as_str)
}

/// A variable's `VariablePath` (`{"$k":"var", ...}`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct VarPath<'a> {
    pub user_path: &'a str,
    pub is_drive_qualified: bool,
    pub is_unqualified: bool,
}

pub(crate) fn variable_path(n: &Value) -> Option<VarPath<'_>> {
    let v = n.get("VariablePath")?;
    let o = v.as_object()?;
    if o.get("$k").and_then(Value::as_str) != Some("var") {
        return None;
    }
    Some(VarPath {
        user_path: o.get("UserPath").and_then(Value::as_str)?,
        is_drive_qualified: o.get("IsDriveQualified") == Some(&Value::Bool(true)),
        is_unqualified: o.get("IsUnqualified") == Some(&Value::Bool(true)),
    })
}

/// A string or number written out literally, with nothing expanded inside it.
pub(crate) fn is_constant(n: Option<&Value>) -> bool {
    matches!(n.map(node_type), Some("StringConstantExpressionAst" | "ConstantExpressionAst"))
}

/// The literal strings and numbers a value is written as, or `None` when any part is computed.
pub(crate) fn literal_texts(value: &Value) -> Option<Vec<String>> {
    static NULL: Value = Value::Null;
    let items: Vec<&Value> = if node_type(value) == "ArrayLiteralAst" {
        match list(value, "Elements") {
            Some(elements) => elements.iter().collect(),
            None => vec![&NULL],
        }
    } else {
        vec![value]
    };
    items
        .into_iter()
        .map(|e| if is_node(e) && is_constant(Some(e)) { str_prop(e, "Value").map(str::to_owned) } else { None })
        .collect()
}

/// The one bare expression a statement holds (`@{ LogName = 'System' }`'s value), or `None`.
pub(crate) fn sole_expression(statement: Option<&Value>) -> Option<&Value> {
    let statement = statement.filter(|s| is_node(s) && node_type(s) == "PipelineAst")?;
    let elements = list(statement, "PipelineElements")?;
    let [first] = elements else { return None };
    if !is_node(first) || node_type(first) != "CommandExpressionAst" || !is_empty(first.get("Redirections")) {
        return None;
    }
    child(first, "Expression")
}

/// A property that must be absent in an allowed construct: missing, null, false or an empty list.
pub(crate) fn is_empty(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::Array(items)) => items.is_empty(),
        _ => false,
    }
}

/// How many nodes the tree holds, and where it carries a repeated node or a value the helper could
/// not serialize, each as `<owner type>.<property>`.
#[derive(Debug, Default)]
pub(crate) struct TreeInfo {
    pub nodes: u64,
    pub refs: Vec<String>,
    pub others: Vec<String>,
}

/// A count that differs from the helper's own `FindAll` count means a subtree was lost between the
/// two, so the caller treats the tree as unreadable.
pub(crate) fn inspect_tree(root: &Value) -> TreeInfo {
    fn walk(v: &Value, owner: &str, key: &str, out: &mut TreeInfo) {
        match v {
            Value::Array(items) => {
                for item in items {
                    walk(item, owner, key, out);
                }
            }
            Value::Object(o) => {
                if is_node(v) {
                    out.nodes += 1;
                    let ty = node_type(v);
                    for (k, value) in o {
                        if k != "t" {
                            walk(value, ty, k, out);
                        }
                    }
                    return;
                }
                match o.get("$k").and_then(Value::as_str) {
                    Some("ref") => out.refs.push(format!("{owner}.{key}")),
                    Some("other") => out.others.push(format!("{owner}.{key}")),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let mut out = TreeInfo::default();
    walk(root, "", "", &mut out);
    out
}
