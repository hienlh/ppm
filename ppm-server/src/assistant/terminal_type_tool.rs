//! `terminal_type` (`assistant-terminal-type-tool.ts`): the PPM Assistant types one shell command
//! into a new terminal for the user to run, through the same machinery as an ordinary chat's
//! `run_in_terminal`. Nothing runs before the user presses Enter, the line is one visible line of
//! at most [`TERMINAL_TYPE_MAX_CHARS`] characters, and the terminal keeps the AI-chat mark.
use super::{
    full_mode::{TurnOrigin, UNATTENDED_REFUSAL},
    private_paths::canonical_path,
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

/// Validates that a canonical `PathBuf` is valid UTF-8 before any string conversion or verbatim
/// prefix stripping (so neither Unix non-UTF-8 bytes nor Windows unpaired UTF-16 surrogates can
/// collapse into U+FFFD and alias another directory).
fn validated_utf8_path(path: PathBuf) -> Option<(String, PathBuf)> {
    let text = path.to_str()?;
    #[cfg(windows)]
    let clean = crate::platform::strip_windows_verbatim(text);
    #[cfg(not(windows))]
    let clean = text.to_owned();
    let out_path = PathBuf::from(&clean);
    Some((clean, out_path))
}

/// The folder the shell starts in: the project's own, or one inside it, validated against both
/// lexical spelling and resolved realpath so a symlink inside the project pointing outside cannot
/// open a shell outside the project. Returns the validated canonical project root and target dir.
fn start_folder(cwd: &Value, project: &Listed) -> Result<(Listed, PathBuf), String> {
    let dir = if cwd.is_null() || cwd == "" {
        PathBuf::from(&project.path)
    } else {
        let Some(raw) = cwd
            .as_str()
            .filter(|c| c.encode_utf16().count() <= 4096 && !c.contains('\0'))
        else {
            return Err("`cwd` is not a valid folder path.".into());
        };
        let raw = raw.trim();
        if Path::new(raw).has_root() || raw.starts_with('~') {
            expand_user_path(raw)
        } else {
            resolve_path(Path::new(&project.path), Path::new(raw))
        }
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
    let Some(canon_root) = canonical_path(&resolved_root) else {
        return Err(format!("There is no folder at {}.", project.path));
    };
    let Some((real_root_str, real_root)) = validated_utf8_path(canon_root) else {
        return Err("`cwd` is not a valid folder path.".into());
    };
    let Some(canon_dir) = canonical_path(&resolved_dir) else {
        return Err(format!(
            "`cwd` must be a folder inside project \"{}\" ({}); {} is not.",
            project.name,
            project.path,
            dir.display()
        ));
    };
    let Some((real_dir_str, real_dir)) = validated_utf8_path(canon_dir) else {
        return Err("`cwd` is not a valid folder path.".into());
    };
    if !inside_dir(&real_dir, &real_root) {
        return Err(format!(
            "`cwd` must be a folder inside project \"{}\" ({}); {} is not.",
            project.name,
            project.path,
            real_dir_str
        ));
    }
    Ok((
        Listed {
            name: project.name.clone(),
            path: real_root_str,
        },
        real_dir,
    ))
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
    let project = resolve_in(&args["project"], projects)?;
    start_folder(&args["cwd"], project)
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
    let unattended = s.chats.turn_origin(ASSISTANT_PROJECT, session).is_some_and(TurnOrigin::is_unattended);
    let (project, dir) = match validate_call(enabled, unattended, provenance_at_call, &projects, args) {
        Ok(valid) => valid,
        Err(error) => return text_result(&error, true),
    };
    let run_args = json!({
        "command": args["command"],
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
            cwd_override: Some(dir),
            // The command is the user's to run (a sign-in, say): their terminal speaks for them, not for the Assistant.
            chat_token_project: None,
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
        let (_, real_app) = validated_utf8_path(app.canonicalize().unwrap()).unwrap();
        let (_, real_sub) = validated_utf8_path(sub.canonicalize().unwrap()).unwrap();

        let (p, default_dir) = validate_call(
            true,
            false,
            Some(&clean_ppm()),
            &list,
            &json!({"project": "api", "command": "ls"}),
        )
        .unwrap();
        assert_eq!(p.name, "api");
        assert_eq!(PathBuf::from(&p.path), real_app);
        assert_eq!(default_dir, real_app);

        let (p_sub, sub_dir) = validate_call(
            true,
            false,
            Some(&clean_ppm()),
            &list,
            &json!({"project": "api", "command": "ls", "cwd": "sub"}),
        )
        .unwrap();
        assert_eq!(PathBuf::from(&p_sub.path), real_app);
        assert_eq!(sub_dir, real_sub);

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&sub, app.join("inside-link")).unwrap();
            let (_, linked_dir) = validate_call(
                true,
                false,
                Some(&clean_ppm()),
                &list,
                &json!({"project": "api", "command": "ls", "cwd": "inside-link"}),
            )
            .unwrap();
            assert_eq!(linked_dir, real_sub);

            std::os::unix::fs::symlink(&outside, app.join("escape")).unwrap();
            std::os::unix::fs::symlink(outside.join("dangling"), app.join("dangling")).unwrap();
            for bad_cwd in ["escape", "escape/nested", "dangling"] {
                let err = validate_call(
                    true,
                    false,
                    Some(&clean_ppm()),
                    &list,
                    &json!({"project": "api", "command": "ls", "cwd": bad_cwd}),
                )
                .unwrap_err();
                assert!(
                    err.contains("must be a folder inside project \"api\""),
                    "expected escape refusal for {bad_cwd}, got `{err}`"
                );
            }
        }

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

    #[cfg(unix)]
    #[tokio::test]
    async fn outward_directory_link_is_refused_while_valid_subdirectory_passes_validation() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let app = dir.path().join("api");
        let sub = app.join("sub");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, app.join("escape")).unwrap();

        let server = crate::test_server(home);
        let app_str = app.to_string_lossy().into_owned();
        api::db(server.clone(), move |db| {
            db.execute(
                "INSERT INTO projects(name, path, sort_order) VALUES ('api', ?1, 0)",
                [&app_str],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        server
            .chats
            .set_test_origin(ASSISTANT_PROJECT, "sess-1", Some(TurnOrigin::Ws));

        let refused = call(
            &server,
            "sess-1",
            Some(&clean_ppm()),
            &json!({"project": "api", "command": "pwd", "cwd": "escape"}),
        )
        .await;
        assert_eq!(refused["isError"], true);
        let text = refused["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("must be a folder inside project \"api\""), "{text}");
        assert!(
            server.terminals.list().is_empty(),
            "no terminal may be created when cwd escapes via a symlink"
        );

        // Valid in-project subdirectory passes folder validation and reaches device delivery
        // (here no viewer socket is attached, so device delivery fails and cleans up the terminal).
        let sub_res = call(
            &server,
            "sess-1",
            Some(&clean_ppm()),
            &json!({"project": "api", "command": "pwd", "cwd": "sub"}),
        )
        .await;
        let sub_text = sub_res["content"][0]["text"].as_str().unwrap_or("");
        assert!(
            !sub_text.contains("must be a folder inside project"),
            "valid subdirectory must pass cwd validation, got `{sub_text}`"
        );
        assert!(
            sub_text.contains("Nothing was typed"),
            "expected downstream device-delivery refusal after passing validation, got `{sub_text}`"
        );
        assert!(server.terminals.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn utf8_alias_to_non_utf8_directory_is_rejected_without_redirected_terminal() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        // Pure non-UTF-8 rejection runs on every Unix host (including macOS APFS).
        assert!(
            validated_utf8_path(PathBuf::from(OsString::from_vec(b"/tmp/bad\xffdir".to_vec()))).is_none()
        );

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        let app = dir.path().join("api");
        let raw_target = app.join(OsString::from_vec(b"bad\xffdir".to_vec()));
        let lossy_decoy = app.join("bad\u{fffd}dir");
        std::fs::create_dir_all(&home).unwrap();
        if let Err(err) = std::fs::create_dir_all(&raw_target) {
            // macOS APFS refuses non-UTF-8 filenames with EILSEQ (92); keep Linux strict.
            #[cfg(target_os = "macos")]
            if err.raw_os_error() == Some(92) {
                return;
            }
            panic!("failed to create non-UTF-8 fixture directory: {err}");
        }
        std::fs::create_dir_all(&lossy_decoy).unwrap();
        std::os::unix::fs::symlink(&raw_target, app.join("alias")).unwrap();

        // Direct validation rejects the non-UTF-8 canonical target before comparison/serialization.
        let err = validate_call(
            true,
            false,
            Some(&clean_ppm()),
            &projects(&app),
            &json!({"project": "api", "command": "pwd", "cwd": "alias"}),
        )
        .unwrap_err();
        assert_eq!(err, "`cwd` is not a valid folder path.");

        // End-to-end `call` refuses without creating any terminal (never redirected to `bad\u{fffd}dir`).
        let server = crate::test_server(home);
        let app_str = app.to_string_lossy().into_owned();
        api::db(server.clone(), move |db| {
            db.execute(
                "INSERT INTO projects(name, path, sort_order) VALUES ('api', ?1, 0)",
                [&app_str],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        server
            .chats
            .set_test_origin(ASSISTANT_PROJECT, "sess-utf8", Some(TurnOrigin::Ws));

        let refused = call(
            &server,
            "sess-utf8",
            Some(&clean_ppm()),
            &json!({"project": "api", "command": "pwd", "cwd": "alias"}),
        )
        .await;
        assert_eq!(refused["isError"], true);
        assert_eq!(
            refused["content"][0]["text"].as_str(),
            Some("`cwd` is not a valid folder path.")
        );
        assert!(
            server.terminals.list().is_empty(),
            "non-UTF-8 alias must never create or redirect a terminal"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_unpaired_utf16_surrogate_is_rejected_before_verbatim_strip() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `\\?\C:\work\` followed by an unpaired high surrogate U+D800.
        let mut units: Vec<u16> = r"\\?\C:\work\".encode_utf16().collect();
        units.push(0xD800);
        let invalid = PathBuf::from(OsString::from_wide(&units));
        assert!(validated_utf8_path(invalid).is_none());

        let valid = PathBuf::from(r"\\?\C:\work\app");
        assert_eq!(
            validated_utf8_path(valid),
            Some((r"C:\work\app".to_owned(), PathBuf::from(r"C:\work\app")))
        );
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
