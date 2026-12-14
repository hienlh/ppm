//! Whether a PowerShell script only reads, judged on the tree PowerShell's own parser built for it
//! (see `helper.rs`). Port of `powershell-readonly-judge.ts`.
//!
//! Pure: it reads the serialized tree and the file system paths the script names, so it runs
//! anywhere — including on recorded trees in tests. An allowlist from the top down: statements
//! (pipelines, assignments to plain locals, if, foreach, for, try,
//! break/continue/return/exit/throw), then commands (`command.rs`), then expressions
//! (`expressions.rs`). Any node type, property or name not listed asks. No function, class, trap,
//! `while`, `using`, `param` or named block: a script that needs one is not a read-only one-off.

use super::{
    ast::{child, child_of, inspect_tree, is_empty, is_node, is_null, is_true, list, node_type, str_prop, PsParseReply},
    command::{judge_command, judge_redirections},
    expressions::{judge_expression, local_variable_name},
    scope::{is_assignable_local, PsScope, Refusal},
};
use crate::assistant::{readonly_shell::ShellVerdict, tool_policy::PolicyContext};
use serde_json::Value;
use std::collections::HashSet;

/// The only places a node may be reached twice: a conversion's type is also its attribute.
const ALLOWED_REFS: &[&str] = &["ConvertExpressionAst.Attribute"];

const ASSIGNMENT_OPERATORS: &[&str] =
    &["Equals", "PlusEquals", "MinusEquals", "MultiplyEquals", "DivideEquals", "RemainderEquals"];

/// `env_given`: the caller passed the environment the command runs with (`PsScope::env_given`).
pub(crate) fn judge_powershell_ast(reply: &PsParseReply, ctx: &PolicyContext, env_given: bool) -> ShellVerdict {
    let (count, ast) = match reply {
        PsParseReply::Err(error) => return ShellVerdict::ask(format!("PowerShell could not parse the script ({error})")),
        PsParseReply::Ok { count, ast, .. } => (*count, ast),
    };
    let tree = inspect_tree(ast);
    if tree.nodes != count {
        return ShellVerdict::ask("the parsed script was not received whole");
    }
    if let Some(other) = tree.others.first() {
        return ShellVerdict::ask(format!("the script uses {other}, which PPM does not judge"));
    }
    if let Some(r) = tree.refs.iter().find(|r| !ALLOWED_REFS.contains(&r.as_str())) {
        return ShellVerdict::ask(format!("the script uses {r} in a way PPM does not judge"));
    }
    let mut scope = PsScope { ctx, platform: ctx.effective_platform().to_owned(), locals: HashSet::new(), env_given };
    match judge_script_block(Some(ast), &mut scope) {
        Some(refusal) => ShellVerdict::ask(refusal),
        None => ShellVerdict::readonly("every statement of the script only reads"),
    }
}

/// A script block, the script's own or one a cmdlet runs: an unnamed body and nothing else.
pub(crate) fn judge_script_block(n: Option<&Value>, s: &mut PsScope<'_>) -> Refusal {
    let Some(n) = n.filter(|n| node_type(n) == "ScriptBlockAst") else {
        return Some("a script block PPM cannot read".into());
    };
    for (key, value) in n.as_object().into_iter().flatten() {
        if key != "t" && key != "EndBlock" && !is_empty(Some(value)) {
            return Some(format!("a script block with {key}"));
        }
    }
    let Some(body) = child_of(n, "EndBlock", "NamedBlockAst") else {
        return Some("an empty script block".into());
    };
    if !is_true(body, "Unnamed") || !is_empty(body.get("Traps")) {
        return Some("a named block or a trap".into());
    }
    judge_statements(body, s)
}

pub(crate) fn judge_statement_block(n: Option<&Value>, s: &mut PsScope<'_>) -> Refusal {
    match n {
        Some(n) if node_type(n) == "StatementBlockAst" && is_empty(n.get("Traps")) => judge_statements(n, s),
        _ => Some("a block PPM cannot read".into()),
    }
}

fn judge_statements(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let Some(statements) = list(n, "Statements") else {
        return Some("statements PPM cannot read".into());
    };
    for statement in statements {
        if let Some(r) = judge_statement(is_node(statement).then_some(statement), s) {
            return Some(r);
        }
    }
    None
}

fn judge_pipeline(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    if is_true(n, "Background") {
        return Some("a pipeline started in the background".into());
    }
    let elements = match list(n, "PipelineElements") {
        Some(elements) if !elements.is_empty() => elements,
        _ => return Some("an empty pipeline".into()),
    };
    let mut labels: Vec<String> = Vec::new();
    for (i, element) in elements.iter().enumerate() {
        if !is_node(element) {
            return Some("a pipeline element PPM cannot read".into());
        }
        match node_type(element) {
            "CommandExpressionAst" => {
                if i > 0 {
                    return Some("an expression after |".into());
                }
                if let Some(r) = judge_redirections(element).or_else(|| judge_expression(child(element, "Expression"), s)) {
                    return Some(r);
                }
                labels.push("expression".into());
            }
            "CommandAst" => match judge_command(element, &labels, s) {
                Ok(label) => labels.push(label),
                Err(refusal) => return Some(refusal),
            },
            other => return Some(format!("{other} is not a command PPM judges")),
        }
    }
    None
}

fn judge_assignment(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let Some(name) = local_variable_name(child(n, "Left")).filter(|name| is_assignable_local(name)) else {
        return Some("an assignment to something other than a plain local variable".into());
    };
    let op = str_prop(n, "Operator");
    if !op.is_some_and(|op| ASSIGNMENT_OPERATORS.contains(&op)) {
        return Some(format!("the assignment operator {}", op.unwrap_or("undefined")));
    }
    if let Some(r) = judge_statement(child(n, "Right"), s) {
        return Some(r);
    }
    s.locals.insert(name.to_lowercase());
    None
}

fn judge_if(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    let clauses = match list(n, "Clauses") {
        Some(clauses) if !clauses.is_empty() => clauses,
        _ => return Some("an if statement PPM cannot read".into()),
    };
    for clause in clauses {
        let pair = clause.as_array().filter(|p| p.len() == 2 && is_node(&p[0]) && is_node(&p[1]));
        let Some(pair) = pair else {
            return Some("an if clause PPM cannot read".into());
        };
        if let Some(r) = judge_statement(Some(&pair[0]), s).or_else(|| judge_statement_block(Some(&pair[1]), s)) {
            return Some(r);
        }
    }
    if is_null(n, "ElseClause") {
        None
    } else {
        judge_statement_block(child(n, "ElseClause"), s)
    }
}

fn judge_for_each(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    if str_prop(n, "Flags") != Some("None") || !is_empty(n.get("ThrottleLimit")) {
        return Some("a parallel foreach".into());
    }
    let name = local_variable_name(child(n, "Variable"))
        .filter(|name| is_assignable_local(name) && name.to_lowercase() != "null");
    let Some(name) = name else {
        return Some("a foreach over something other than a plain local variable".into());
    };
    if let Some(r) = judge_statement(child(n, "Condition"), s) {
        return Some(r);
    }
    s.locals.insert(name.to_lowercase());
    judge_statement_block(child(n, "Body"), s)
}

fn judge_for(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    for key in ["Initializer", "Condition", "Iterator"] {
        if is_null(n, key) {
            continue;
        }
        if let Some(r) = judge_statement(child(n, key), s) {
            return Some(r);
        }
    }
    judge_statement_block(child(n, "Body"), s)
}

fn judge_try(n: &Value, s: &mut PsScope<'_>) -> Refusal {
    if let Some(r) = judge_statement_block(child(n, "Body"), s) {
        return Some(r);
    }
    static NULL: Value = Value::Null;
    for clause in list(n, "CatchClauses").unwrap_or(std::slice::from_ref(&NULL)) {
        if !is_node(clause) || node_type(clause) != "CatchClauseAst" {
            return Some("a catch clause PPM cannot read".into());
        }
        // A catch type is only matched against the error; it is never constructed or invoked.
        let types = list(clause, "CatchTypes").unwrap_or(std::slice::from_ref(&NULL));
        if !types.iter().all(|t| is_node(t) && node_type(t) == "TypeConstraintAst") {
            return Some("a catch type PPM cannot read".into());
        }
        if let Some(r) = judge_statement_block(child(clause, "Body"), s) {
            return Some(r);
        }
    }
    if is_null(n, "Finally") {
        None
    } else {
        judge_statement_block(child(n, "Finally"), s)
    }
}

/// Any statement: a pipeline and the control flow around pipelines.
pub(crate) fn judge_statement(n: Option<&Value>, s: &mut PsScope<'_>) -> Refusal {
    let Some(n) = n else {
        return Some("a statement PPM cannot read".into());
    };
    match node_type(n) {
        "PipelineAst" => judge_pipeline(n, s),
        "CommandExpressionAst" => judge_redirections(n).or_else(|| judge_expression(child(n, "Expression"), s)),
        "PipelineChainAst" => {
            if is_true(n, "Background") {
                return Some("a pipeline chain started in the background".into());
            }
            judge_statement(child(n, "LhsPipelineChain"), s).or_else(|| judge_statement(child(n, "RhsPipeline"), s))
        }
        "AssignmentStatementAst" => judge_assignment(n, s),
        "IfStatementAst" => judge_if(n, s),
        "ForEachStatementAst" => judge_for_each(n, s),
        "ForStatementAst" => judge_for(n, s),
        "TryStatementAst" => judge_try(n, s),
        "BreakStatementAst" | "ContinueStatementAst" => {
            if is_null(n, "Label") || child_of(n, "Label", "StringConstantExpressionAst").is_some() {
                None
            } else {
                Some("a loop label computed by an expression".into())
            }
        }
        "ReturnStatementAst" | "ExitStatementAst" | "ThrowStatementAst" => {
            if is_null(n, "Pipeline") {
                None
            } else {
                judge_statement(child(n, "Pipeline"), s)
            }
        }
        other => Some(format!("{other} is not a statement PPM judges")),
    }
}
