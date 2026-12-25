//! Fixed-rule Smart approvals classifier (`smart_facts`) and smart-policy shell verdict
//! (`smart_shell_verdict`).
//! Exact port of `src/services/smart-approval/smart-classifier.ts` and
//! `src/services/smart-approval/smart-shell-readonly.ts` (TS `76b70b9d1`).

use super::{
    hard_limits::{hard_limits_of, HardLimitContext, ProductionMarkers},
    pr_discussion::pr_discussion_reason,
    read_only_tools::is_read_only_tool,
    shell_temp_paths::{is_abs_like_on, lexical_resolve},
    smart_call::SmartCall,
    types::HardLimitHit,
};
use crate::assistant::{
    private_paths::Places,
    readonly_shell::{classify_bash_command, classify_bash_command_smart, ShellVerdict},
    tool_policy::{InstallRoot, PolicyContext},
};
use regex::Regex;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SmartFacts {
    pub hard_limits: Vec<HardLimitHit>,
    pub read_only: Option<String>,
    pub project_edit: Option<String>,
    pub agent_rules: Option<String>,
    pub pr_discussion: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SmartContext<'a> {
    pub project_root: Option<&'a str>,
    pub cwd: Option<&'a str>,
    pub production: Option<&'a ProductionMarkers>,
    pub home: Option<&'a Path>,
    pub ppm_dir: Option<&'a Path>,
    pub env: Option<&'a HashMap<String, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SmartShellVerdict {
    pub read_only: Option<String>,
    pub looks_read_only: bool,
}

static AGENT_CONTROL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)^(\.git|\.claude|\.codex|\.ppm|\.husky)([/\\]|$)").unwrap());

static AGENT_RULES_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)^(CLAUDE|AGENTS|GEMINI)(\.local)?\.md$|^\.mcp\.json$").unwrap());

/// Exact port of `LIVE_OBJECTS` in `smart-shell-readonly.ts` without lookarounds.
pub(crate) fn is_live_objects_command(text: &str) -> bool {
    static CORE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)get-process|gps|ps|get-ciminstance|gcim|get-wmiobject|gwmi|get-service|gsv")
            .unwrap()
    });
    let bytes = text.as_bytes();
    let mut offset = 0usize;
    while offset < text.len() {
        let Some(m) = CORE.find_at(text, offset) else {
            break;
        };
        let left_ok = m.start() == 0
            || !matches!(
                bytes[m.start() - 1],
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'$' | b'.' | b'-'
            );
        let right_ok = m.end() == bytes.len()
            || !matches!(
                bytes[m.end()],
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'
            );
        if left_ok && right_ok {
            return true;
        }
        offset = text[m.start()..]
            .chars()
            .next()
            .map_or(text.len(), |c| m.start() + c.len_utf8());
    }
    false
}

/// Deepest existing ancestor resolved through symlinks, plus the remaining non-existent tail.
fn real_path(abs: &Path) -> PathBuf {
    let mut dir = abs.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    for _ in 0..64 {
        if let Ok(canon) = std::fs::canonicalize(&dir) {
            let mut out = canon;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = dir.file_name().map(|s| s.to_os_string()) else {
            return abs.to_path_buf();
        };
        let Some(up) = dir.parent() else {
            return abs.to_path_buf();
        };
        if up == dir {
            return abs.to_path_buf();
        }
        tail.push(name);
        dir = up.to_path_buf();
    }
    abs.to_path_buf()
}

/// Whether an edited file lies inside the project (and outside its agent-control folders). Absolute by the same rule
/// as the hard limits ([`is_abs_like`]): judged by Rust's rule, `/Users/PC/AppData/.../Startup/x.bat` on Windows was
/// "relative", got joined under the project root, and a write there was auto-approved as a project edit.
fn inside_project(path: &str, root: &str) -> bool {
    inside_project_on(path, root, cfg!(windows))
}

fn inside_project_on(path: &str, root: &str, windows: bool) -> bool {
    // `C:..\x` is under drive C's current folder, which an edit's path does not tell: never a project edit.
    if super::shell_path_anchor::is_drive_relative(path) {
        return false;
    }
    let abs_str = if is_abs_like_on(path, windows) {
        lexical_resolve(path)
    } else {
        lexical_resolve(&format!("{}/{}", root.trim_end_matches(['/', '\\']), path))
    };
    let root_str = lexical_resolve(root);
    let real_root = real_path(Path::new(&root_str));
    let real_abs = real_path(Path::new(&abs_str));
    let Ok(rel) = real_abs.strip_prefix(&real_root) else {
        return false;
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    !rel_str.is_empty() && !AGENT_CONTROL.is_match(&rel_str)
}

fn policy_context_for(
    project_root: &str,
    cwd: Option<&str>,
    home: Option<&Path>,
    ppm_dir: Option<&Path>,
    env: Option<&HashMap<String, String>>,
) -> PolicyContext {
    let home_dir = home
        .map(Path::to_path_buf)
        .or_else(crate::platform::user_home_dir)
        .unwrap_or_default();
    let ppm = ppm_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home_dir.join(".ppm"));
    let env_map = env.cloned().unwrap_or_else(|| {
        std::env::vars()
            .filter(|(_, v)| !v.is_empty())
            .collect()
    });
    let places = Places {
        backups: vec![
            home_dir.join(".ppm-backups"),
            home_dir.join(".ppm-rs-backups"),
            ppm.join("backups"),
        ],
        home: home_dir,
        ppm_dir: ppm,
        env: env_map,
    };
    PolicyContext { granted_files: Vec::new(),
        cwd: Some(PathBuf::from(cwd.unwrap_or(project_root))),
        project_roots: vec![PathBuf::from(project_root)],
        places,
        install_root: InstallRoot::Discover,
        platform: None,
    }
}

fn read_only_reason(call: &SmartCall, ctx: &SmartContext<'_>) -> Option<String> {
    match call {
        SmartCall::Tool { tool, .. } => {
            is_read_only_tool(tool).then(|| format!("{tool} only reads"))
        }
        SmartCall::Shell { tool, command, cwd } if tool == "Bash" => {
            let root = ctx.project_root?;
            let pctx = policy_context_for(
                root,
                cwd.as_deref().or(ctx.cwd),
                ctx.home,
                ctx.ppm_dir,
                ctx.env,
            );
            match classify_bash_command(command, &pctx) {
                ShellVerdict::Readonly(reason) => Some(format!("the command only reads ({reason})")),
                ShellVerdict::Ask(_) => None,
            }
        }
        _ => None,
    }
}

pub(crate) fn smart_facts(call: &SmartCall, ctx: &SmartContext<'_>) -> SmartFacts {
    let hard_limits = hard_limits_of(
        call,
        &HardLimitContext {
            project_root: ctx.project_root,
            cwd: ctx.cwd,
            production: ctx.production,
        },
    );
    let project_edit = match call {
        SmartCall::Edit { paths, .. } => ctx
            .project_root
            .filter(|root| !paths.is_empty() && paths.iter().all(|p| inside_project(p, root)))
            .map(|_| "it edits files inside the project".to_owned()),
        _ => None,
    };
    let agent_rules = match call {
        SmartCall::Edit { paths, .. }
            if paths.iter().any(|p| {
                let base = p.rsplit(['/', '\\']).next().unwrap_or(p);
                AGENT_RULES_FILE.is_match(base)
            }) =>
        {
            Some("it edits a file that tells agents what to do".to_owned())
        }
        _ => None,
    };
    SmartFacts {
        hard_limits,
        read_only: read_only_reason(call, ctx),
        project_edit: if agent_rules.is_some() {
            None
        } else {
            project_edit
        },
        agent_rules,
        pr_discussion: pr_discussion_reason(call).map(str::to_owned),
    }
}

#[cfg(test)]
mod inside_project_tests {
    use super::inside_project_on;

    /// Windows' rule: a path rooted on the current drive (`\Users\...`, `/Users/...`) is outside the project, not a
    /// path under it. Runs on every OS through the `windows` switch.
    #[test]
    fn a_drive_rooted_path_is_outside_the_project_by_windows_rule() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().replace('\\', "/");
        for p in [r"\Users\x\y.ts", "/Users/PC/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/x.bat"] {
            assert!(!inside_project_on(p, &root, true), "{p}");
        }
        assert!(inside_project_on(r"src\a.ts", &root, true));
        for p in [r"C:..\x.ts", "C:x.ts", "c:"] {
            assert!(!inside_project_on(p, &root, true), "{p}");
        }
        assert!(inside_project_on(&format!("{root}/src/a.ts"), &root, true));
    }

    /// POSIX keeps its rule: `\` is an ordinary character there, so `\Users\x` is a relative name.
    #[test]
    fn posix_rule_still_reads_a_backslash_name_as_relative() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().replace('\\', "/");
        assert!(!inside_project_on("/Users/x/y.ts", &root, false));
        assert!(inside_project_on("src/a.ts", &root, false));
    }
}

/// Smart-policy shell read-only check (bash lexer with `policy: "smart"`).
/// PowerShell fails closed here: the Assistant's PowerShell judge is ported, but not its
/// `policy: "smart"` widening.
pub(crate) fn smart_shell_verdict(
    call: &SmartCall,
    project_root: Option<&str>,
    home: Option<&Path>,
    ppm_dir: Option<&Path>,
    env: Option<&HashMap<String, String>>,
) -> SmartShellVerdict {
    let SmartCall::Shell { tool, command, cwd } = call else {
        return SmartShellVerdict {
            read_only: None,
            looks_read_only: false,
        };
    };
    let Some(root) = project_root else {
        return SmartShellVerdict {
            read_only: None,
            looks_read_only: false,
        };
    };
    if crate::basic::appearance::js_trim(command).is_empty() || tool != "Bash" {
        return SmartShellVerdict {
            read_only: None,
            looks_read_only: false,
        };
    }
    let pctx = policy_context_for(root, cwd.as_deref(), home, ppm_dir, env);
    match classify_bash_command_smart(command, &pctx) {
        ShellVerdict::Readonly(reason) => SmartShellVerdict {
            read_only: Some(format!("the command only reads ({reason})")),
            looks_read_only: true,
        },
        ShellVerdict::Ask(_) => SmartShellVerdict {
            read_only: None,
            looks_read_only: false,
        },
    }
}
