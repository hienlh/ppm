//! The only HTTP routes a chat token (`chat_cli_token`) reaches: what an AI chat's shell still has to do through the `ppm`
//! command line. Everything else, every socket included, needs the user's own token, so a chat cannot answer an
//! approval card, change a setting or read another project through its shell.
//!
//! Each pattern is written exactly as the router registers it (the test compares the two), with `{name}` naming the
//! project: a chat token reaches such a route only for its own project.

use crate::{api::Failure, chat_cli_token::Caller};
use axum::http::{Method, StatusCode};

/// `(method, route pattern)` a chat token may call. Extensions (`ppm ext`), worktrees, a stopped rebase and local tags
/// (`ppm git worktree/continue/abort/tag`) and designs (`ppm design create`) are not here: a chat does them with its
/// session tools (`collab::cli_tools`), which ask the user where the command never did.
pub(crate) const ROUTES: &[(&str, &str)] = &[
    // `ppm logs issues` (read only)
    ("GET", "/api/logs/issues"),
    // `ppm chat changes list`: the turns of a chat of the same project
    ("GET", "/api/project/{name}/chat/sessions/{id}/file-changes/turns"),
    // `ppm chat changes list`: the changed files (read only, though posted)
    ("POST", "/api/project/{name}/chat/sessions/{id}/file-changes"),
    // `ppm chat changes diff`
    ("GET", "/api/project/{name}/chat/sessions/{id}/file-changes/diff"),
];

/// Path parameters that name a project.
const PROJECT_PARAMS: [&str; 2] = ["name", "project"];

/// Whether `path` is `pattern` with every parameter filled, and every project parameter naming `project`.
/// `None`: the shape differs. `Some(false)`: the shape matches but a project parameter names another project.
fn fills(pattern: &str, path: &str, project: &str) -> Option<bool> {
    let (want, got): (Vec<&str>, Vec<&str>) = (pattern.split('/').collect(), path.split('/').collect());
    if want.len() != got.len() {
        return None;
    }
    let mut own_project = true;
    for (w, g) in want.iter().zip(&got) {
        match w.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            Some(param) => {
                if g.is_empty() {
                    return None;
                }
                if PROJECT_PARAMS.contains(&param) && percent_encoding::percent_decode_str(g).decode_utf8_lossy() != project {
                    own_project = false;
                }
            }
            None if w == g => {}
            None => return None,
        }
    }
    Some(own_project)
}

/// The 403 a chat token gets for a route it does not reach. It names the tools that took over what a chat's `ppm` used
/// to do, since a chat that ran the command does not otherwise know they exist.
pub(crate) const ROUTE_REFUSAL: &str = "This needs the user, or a PPM tool: send_to_session / create_session for chats, \
     ext_list / ext_run / ext_install, git_worktree, design_create, session_stop / session_delete. A chat's PPM token \
     cannot do it from the shell.";

/// Lets a chat-token request through to one of `ROUTES` for the chat's own project; refuses everything else with a 403
/// that tells the chat which PPM tool to use or to ask the user.
pub(crate) fn admit(method: &Method, path: &str, caller: &Caller) -> Result<(), Failure> {
    let Caller::Chat { session, project } = caller;
    let mut other_project = false;
    for (m, pattern) in ROUTES {
        if *m != method.as_str() {
            continue;
        }
        match fills(pattern, path, project) {
            Some(true) => return Ok(()),
            Some(false) => other_project = true,
            None => {}
        }
    }
    // What a chat tried and was refused, so a `ppm` command a chat still needs shows up in the log.
    log_info!("auth", "chat token of session={session} (project {project}) refused {method} {path}");
    let error = if other_project {
        "A chat's PPM token reaches only its own project. Ask the user to do this in the other project."
    } else {
        ROUTE_REFUSAL
    };
    Err(Failure(StatusCode::FORBIDDEN, error.into()))
}

#[cfg(test)]
#[path = "chat_cli_token_http_tests.rs"]
mod http_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(project: &str) -> Caller {
        Caller::Chat { session: "s".into(), project: project.into() }
    }

    #[test]
    fn a_listed_route_is_admitted_for_the_chats_own_project_only() {
        let own = chat("my proj");
        assert!(admit(&Method::GET, "/api/project/my%20proj/chat/sessions/s-1/file-changes/turns", &own).is_ok());
        assert!(admit(&Method::GET, "/api/logs/issues", &own).is_ok());
        let other = admit(&Method::GET, "/api/project/other/chat/sessions/s-1/file-changes/diff", &own).unwrap_err();
        assert_eq!(other.0, StatusCode::FORBIDDEN);
        assert!(other.1.contains("own project"), "{}", other.1);
    }

    /// What a chat's session tools do (`ext_list`, `ext_run`, `ext_install`, `git_worktree`, `design_create`) its token no
    /// longer reaches: the tools ask the user where the command did not.
    #[test]
    fn chat_token_allowlist_shrank_to_what_tools_do_not_cover() {
        let own = chat("demo");
        for (method, path) in [
            (Method::GET, "/api/extensions"),
            (Method::POST, "/api/extensions/commands/execute"),
            (Method::POST, "/api/extensions/install"),
            (Method::GET, "/api/project/demo/git/worktrees"),
            (Method::POST, "/api/project/demo/git/worktree/add"),
            (Method::POST, "/api/project/demo/git/worktree/remove"),
            (Method::POST, "/api/project/demo/git/worktree/prune"),
            (Method::POST, "/api/project/demo/git/tag"),
            (Method::POST, "/api/project/demo/git/operation/continue"),
            (Method::POST, "/api/project/demo/git/operation/abort"),
            (Method::GET, "/api/project/demo/designs"),
            (Method::POST, "/api/project/demo/designs"),
            (Method::DELETE, "/api/project/demo/chat/sessions/s-1"),
        ] {
            let refused = admit(&method, path, &own).unwrap_err();
            assert_eq!(refused.0, StatusCode::FORBIDDEN, "{method} {path}");
            assert_eq!(refused.1, ROUTE_REFUSAL, "{method} {path}");
        }
        // The refusal names every tool that took over a command, and the chat tools.
        for tool in crate::collab::cli_tools::TOOLS.iter().copied().chain(["send_to_session", "create_session"]) {
            assert!(ROUTE_REFUSAL.contains(tool), "{tool} is not named: {ROUTE_REFUSAL}");
        }
        let left: Vec<&str> = ROUTES.iter().map(|(_, p)| *p).collect();
        assert_eq!(
            left,
            [
                "/api/logs/issues",
                "/api/project/{name}/chat/sessions/{id}/file-changes/turns",
                "/api/project/{name}/chat/sessions/{id}/file-changes",
                "/api/project/{name}/chat/sessions/{id}/file-changes/diff",
            ]
        );
        for tool in crate::collab::cli_tools::TOOLS {
            assert!(crate::specs::mcp::session_tool_names().iter().any(|t| t == tool), "{tool} serves what the token lost");
        }
    }

    #[test]
    fn another_method_shape_or_empty_parameter_is_refused() {
        let own = chat("demo");
        for (method, path) in [
            (Method::DELETE, "/api/project/demo/designs"),
            (Method::PATCH, "/api/extensions/commands/execute"),
            (Method::GET, "/api/project/demo/git/worktrees/x"),
            (Method::GET, "/api/project//git/worktrees"),
            (Method::GET, "/api/project/demo/../demo/git/worktrees"),
            (Method::GET, "/api/extensions/"),
            (Method::GET, "/api/settings/ai"),
        ] {
            let refused = admit(&method, path, &own).unwrap_err();
            assert_eq!(refused.0, StatusCode::FORBIDDEN, "{method} {path}");
            assert!(refused.1.contains("needs the user"), "{method} {path}: {}", refused.1);
        }
    }

    #[test]
    fn every_entry_names_a_project_only_through_a_project_parameter() {
        for (method, pattern) in ROUTES {
            assert!(matches!(*method, "GET" | "POST"), "{method} {pattern}");
            assert!(pattern.starts_with("/api/"), "{pattern}");
            let project_scoped = pattern.starts_with("/api/project/");
            assert_eq!(project_scoped, pattern.starts_with("/api/project/{name}/"), "{pattern}");
        }
    }
}
