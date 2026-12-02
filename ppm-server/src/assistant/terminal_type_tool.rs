//! `terminal_type` (`assistant-terminal-type-tool.ts`): the PPM Assistant types one shell command
//! into a new terminal for the user to run, through the same machinery as an ordinary chat's
//! `run_in_terminal`. Nothing runs before the user presses Enter, the line is one visible line of
//! at most [`TERMINAL_TYPE_MAX_CHARS`] characters, and the terminal keeps the AI-chat mark.
use super::{
    full_mode::{TurnOrigin, UNATTENDED_REFUSAL},
    project_scope::{resolve_in, Listed},
    provenance::{AssistantProvenance, StartedBy},
    ASSISTANT_PROJECT,
};
use crate::{
    api,
    mcp_http::text_result,
    tab_tools::{
        self,
        terminal::{expand_user_path, inside_dir, resolve_path, run_with_options, ReadHint, RunOptions},
    },
    Server,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub(crate) const TOOL: &str = "terminal_type";
/// About two lines of a terminal: long enough for a real command, short enough to read whole.
pub(crate) const TERMINAL_TYPE_MAX_CHARS: usize = 400;
const INSTEAD: &str = "Give the user the command to run instead.";

/// Why this turn may not type into a terminal; None when it may.
fn turn_refusal(p: Option<&AssistantProvenance>) -> Option<String> {
    let Some(p) = p else {
        return Some(format!(
            "Refused: PPM cannot tell who started this turn, so nothing is typed into a terminal. {INSTEAD}"
        ));
    };
    if p.untrusted {
        let why = p
            .reason
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        return Some(format!(
            "Refused: text the user did not write reached this turn{why}, and a line typed into their terminal is one Enter away from running. {INSTEAD}"
        ));
    }
    if p.started_by == StartedBy::UserTelegram {
        return Some(format!(
            "Refused: this turn came from Telegram, so PPM cannot tell which device the user is looking at, and the terminal would open on every device showing this chat. {INSTEAD}"
        ));
    }
    if p.started_by == StartedBy::UserPpm {
        None
    } else {
        Some(UNATTENDED_REFUSAL.into())
    }
}

/// The folder the shell starts in: the project's own, or one inside it.
fn start_folder(cwd: &Value, project: &Listed) -> Result<PathBuf, String> {
    if cwd.is_null() || cwd == "" {
        return Ok(PathBuf::from(&project.path));
    }
    let Some(raw) = cwd
        .as_str()
        .filter(|c| c.encode_utf16().count() <= 4096 && !c.contains('\0'))
    else {
        return Err("`cwd` is not a valid folder path.".into());
    };
    let raw = raw.trim();
    let dir = if Path::new(raw).has_root() || raw.starts_with('~') {
        expand_user_path(raw)
    } else {
        resolve_path(Path::new(&project.path), Path::new(raw))
    };
    let resolved_dir = resolve_path(&dir, Path::new(""));
    let resolved_root = resolve_path(Path::new(&project.path), Path::new(""));
    if !inside_dir(&resolved_dir, &resolved_root) {
        return Err(format!(
            "`cwd` must be a folder inside project \"{}\" ({}); {} is not.",
            project.name,
            project.path,
            dir.display()
        ));
    }
    Ok(dir)
}

fn validate_call(
    enabled: bool,
    unattended: bool,
    provenance: Option<&AssistantProvenance>,
    projects: &[Listed],
    args: &Value,
) -> Result<(Listed, PathBuf), String> {
    if !enabled {
        return Err(format!(
            "{TOOL} follows the run_in_terminal switch, which the user turned off in PPM's settings (Settings → Tools), so nothing was typed. {INSTEAD}"
        ));
    }
    if unattended {
        return Err(UNATTENDED_REFUSAL.into());
    }
    if let Some(refused) = turn_refusal(provenance) {
        return Err(refused);
    }
    let project = resolve_in(&args["project"], projects)?.clone();
    let dir = start_folder(&args["cwd"], &project)?;
    Ok((project, dir))
}

pub(crate) async fn call(
    s: &Server,
    session: &str,
    provenance_at_call: Option<&AssistantProvenance>,
    args: &Value,
) -> Value {
    let loaded = api::db(s.clone(), |db| {
        let raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .optional()?;
        let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
        let mut st = db.prepare(
            "SELECT name, path FROM projects WHERE name != '__assistant__' ORDER BY sort_order, rowid",
        )?;
        let projects = st
            .query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((ai, projects))
    })
    .await;
    let Ok((ai, projects)) = loaded else {
        return text_result("Could not read PPM's settings or projects.", true);
    };
    let enabled = tab_tools::tool_on(&ai, "run_in_terminal");
    let unattended = s.chats.turn_origin(ASSISTANT_PROJECT, session) == Some(TurnOrigin::Watch);
    let (project, dir) = match validate_call(enabled, unattended, provenance_at_call, &projects, args) {
        Ok(valid) => valid,
        Err(error) => return text_result(&error, true),
    };
    let run_args = json!({
        "command": args["command"],
        "cwd": dir.to_string_lossy(),
    });
    run_with_options(
        s,
        session,
        &ai,
        Some(&project),
        &run_args,
        RunOptions {
            max_chars: TERMINAL_TYPE_MAX_CHARS,
            dock_current: true,
            read_hint: ReadHint::AssistantUi,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tab_tools::terminal::command_error_max;

    fn clean_ppm() -> AssistantProvenance {
        AssistantProvenance {
            started_by: StartedBy::UserPpm,
            opening: Some("run the command".into()),
            untrusted: false,
            reason: None,
            restart_chats: vec![],
        }
    }

    fn projects(root: &Path) -> Vec<Listed> {
        vec![Listed {
            name: "api".into(),
            path: root.to_string_lossy().into_owned(),
        }]
    }

    #[test]
    fn refuses_when_run_in_terminal_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let err = validate_call(
            false,
            false,
            Some(&clean_ppm()),
            &projects(dir.path()),
            &json!({"project": "api", "command": "ls"}),
        )
        .unwrap_err();
        assert!(err.contains("turned off in PPM's settings (Settings → Tools)"), "{err}");
        assert!(err.contains("run_in_terminal"), "{err}");
    }

    #[test]
    fn refuses_unattended_untrusted_telegram_ppm_and_unknown_turns() {
        let dir = tempfile::tempdir().unwrap();
        let list = projects(dir.path());
        let args = json!({"project": "api", "command": "ls"});

        assert_eq!(
            validate_call(true, true, Some(&clean_ppm()), &list, &args).unwrap_err(),
            UNATTENDED_REFUSAL
        );

        let cases: Vec<(Option<AssistantProvenance>, &str)> = vec![
            (
                Some(AssistantProvenance {
                    started_by: StartedBy::UserPpm,
                    opening: None,
                    untrusted: true,
                    reason: Some("read".into()),
                    restart_chats: vec![],
                }),
                "text the user did not write reached this turn (read)",
            ),
            (
                Some(AssistantProvenance {
                    started_by: StartedBy::UserPpm,
                    opening: None,
                    untrusted: true,
                    reason: Some("forwarded".into()),
                    restart_chats: vec![],
                }),
                "(forwarded)",
            ),
            (
                Some(AssistantProvenance {
                    started_by: StartedBy::UserTelegram,
                    opening: None,
                    untrusted: false,
                    reason: None,
                    restart_chats: vec![],
                }),
                "this turn came from Telegram",
            ),
            (
                Some(AssistantProvenance {
                    started_by: StartedBy::Ppm,
                    opening: None,
                    untrusted: false,
                    reason: None,
                    restart_chats: vec![],
                }),
                UNATTENDED_REFUSAL,
            ),
            (None, "cannot tell who started this turn"),
        ];
        for (prov, expected) in cases {
            let err = validate_call(true, false, prov.as_ref(), &list, &args).unwrap_err();
            assert!(err.contains(expected), "expected `{expected}` in `{err}`");
            if expected != UNATTENDED_REFUSAL {
                assert!(err.contains(INSTEAD), "{err}");
            }
        }
    }

    #[test]
    fn validates_project_and_confines_cwd_inside_project() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("api");
        let sub = app.join("sub");
        let outside = dir.path().join("elsewhere");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let list = projects(&app);

        let (p, default_dir) = validate_call(
            true,
            false,
            Some(&clean_ppm()),
            &list,
            &json!({"project": "api", "command": "ls"}),
        )
        .unwrap();
        assert_eq!(p.name, "api");
        assert_eq!(default_dir, app);

        let (_, sub_dir) = validate_call(
            true,
            false,
            Some(&clean_ppm()),
            &list,
            &json!({"project": "api", "command": "ls", "cwd": "sub"}),
        )
        .unwrap();
        assert_eq!(sub_dir, sub);

        for (args, expected) in [
            (json!({"project": ASSISTANT_PROJECT, "command": "ls"}), "The Assistant's own chats are not a project"),
            (json!({"project": "nope", "command": "ls"}), "No registered project is named \"nope\""),
            (json!({"project": "api", "command": "ls", "cwd": outside.to_string_lossy()}), "must be a folder inside project \"api\""),
            (json!({"project": "api", "command": "ls", "cwd": "../elsewhere"}), "must be a folder inside project \"api\""),
        ] {
            let err = validate_call(true, false, Some(&clean_ppm()), &list, &args).unwrap_err();
            assert!(err.contains(expected), "expected `{expected}` in `{err}`");
        }
    }

    #[test]
    fn enforces_400_char_cap_and_definition_metadata() {
        assert!(command_error_max(&json!("x".repeat(TERMINAL_TYPE_MAX_CHARS)), TERMINAL_TYPE_MAX_CHARS).is_none());
        let too_long = command_error_max(&json!("y".repeat(TERMINAL_TYPE_MAX_CHARS + 1)), TERMINAL_TYPE_MAX_CHARS).unwrap();
        assert!(too_long.contains("longer than 400 characters; write it to a script file"), "{too_long}");
        for bad in ["echo a\nrm -rf ~", "echo \u{202e}hi", ""] {
            assert!(command_error_max(&json!(bad), TERMINAL_TYPE_MAX_CHARS).is_some(), "{bad:?}");
        }
        let def: Value = serde_json::from_str(include_str!("terminal-type-tool.json")).unwrap();
        assert_eq!(def["name"], TOOL);
        assert_eq!(def["annotations"], json!({"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false}));
        assert_eq!(def["inputSchema"]["properties"]["command"]["maxLength"], 400);
        assert!(def["description"].as_str().unwrap().contains("run_in_terminal switch"));
    }
}
