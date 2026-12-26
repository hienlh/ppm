//! Smart approvals core: hard-limit categories, secret path/env matchers, shell word splitter,
//! classifier, project approval settings, Bypass hard-limit switch, and Ask→Smart upgrade.
//! Reference: TS `76b70b9d1` `src/shared/{hard-limit-category,project-approval-settings}.ts` and
//! `src/services/smart-approval/`.

pub(crate) mod classifier;
pub(crate) mod context;
pub(crate) mod decision;
pub(crate) mod hard_limit_shell;
pub(crate) mod hard_limits;
pub(crate) mod hard_limits_in_bypass;
pub(crate) mod judge;
pub(crate) mod judge_cache;
mod judge_check;
pub(crate) mod judge_service;
pub(crate) mod js_re;
mod node_path;
pub(crate) mod pr_discussion;
pub(crate) mod project_settings;
pub(crate) mod read_only_tools;
pub(crate) mod shell_groups;
pub(crate) mod shell_launchers;
pub(crate) mod shell_nested_script;
pub(crate) mod shell_path_anchor;
pub(crate) mod shell_temp_paths;
pub(crate) mod shell_words;
pub(crate) mod smart_call;
pub(crate) mod types;
pub(crate) mod upgrade;

#[cfg(test)]
mod judge_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod windows_path_holes_tests;
#[cfg(test)]
mod shell_bypass_tests;
#[cfg(test)]
mod shell_syntax_bypass_tests;

pub(crate) use judge_check::run_smart_judge_check_cli;

/// Classifier-only CLI harness (`ppm-server __smart_check__`) used by paired contract tests to
/// compare every pinned classifier, hard-limit, smart-shell, project-settings, and waiver case
/// directly against TS `76b70b9d1` without executing any command.
pub(crate) fn run_smart_check_cli() -> std::io::Result<()> {
    use crate::chat::remembered_approvals::{approval_pattern_for, ApprovalRequestShape};
    use serde_json::{json, Value};
    use std::{
        collections::HashMap,
        io::{BufRead, Write},
        path::Path,
    };

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(trimmed)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tool = req["tool"].as_str().unwrap_or("");
        let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
        let project_root = req["projectRoot"].as_str().filter(|s| !s.is_empty());
        let cwd = req["cwd"].as_str().filter(|s| !s.is_empty());
        let home = req["home"].as_str().filter(|s| !s.is_empty()).map(Path::new);
        let settings = project_settings::project_approval_settings_of(
            req.get("settings").unwrap_or(&Value::Null),
        );
        let prod = hard_limits::ProductionMarkers {
            keywords: settings.production_keywords.clone(),
            hosts: settings.production_hosts.clone(),
        };
        let env: HashMap<String, String> = req["env"]
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let ppm_dir = home.map(|h| h.join(".ppm"));
        let call = smart_call::claude_smart_call(tool, &input, cwd);
        let facts = classifier::smart_facts(
            &call,
            &classifier::SmartContext {
                project_root,
                cwd,
                production: Some(&prod),
                home,
                ppm_dir: ppm_dir.as_deref(),
                env: Some(&env),
            },
        );
        let shell_verdict = classifier::smart_shell_verdict(
            &call,
            project_root,
            home,
            ppm_dir.as_deref(),
            Some(&env),
        );
        let categories: Vec<types::HardLimitCategory> =
            facts.hard_limits.iter().map(|h| h.category).collect();
        let waiver = approval_pattern_for(&ApprovalRequestShape {
            tool,
            input: &input,
            project_path: project_root.unwrap_or(""),
            hard_limits: &categories,
        })
        .map(|p| json!({"kind": p.kind, "pattern": p.pattern, "label": p.label}));
        let live_objects = matches!(&call, smart_call::SmartCall::Shell { command, .. } if classifier::is_live_objects_command(command));
        let resp = json!({
            "callTool": call.tool(),
            "hardLimits": categories.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
            "hardLimitReasons": facts.hard_limits.iter().map(|h| h.reason.as_str()).collect::<Vec<_>>(),
            "readOnly": facts.read_only.is_some(),
            "projectEdit": facts.project_edit.is_some(),
            "agentRules": facts.agent_rules.is_some(),
            "prDiscussion": facts.pr_discussion.is_some(),
            "smartShellReadOnly": shell_verdict.read_only.is_some(),
            "smartShellLooksReadOnly": shell_verdict.looks_read_only,
            "waiver": waiver,
            "liveObjects": live_objects,
            "strictness": settings.strictness.as_str(),
        });
        serde_json::to_writer(&mut out, &resp)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    Ok(())
}
