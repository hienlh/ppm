//! The only HTTP routes a chat token (`chat_cli_token`) reaches: what an AI chat's shell still has to do through the `ppm`
//! command line. Everything else, every socket included, needs the user's own token, so a chat cannot answer an
//! approval card, change a setting or read another project through its shell.
//!
//! Each pattern is written exactly as the router registers it (the test compares the two), with `{name}` naming the
//! project: a chat token reaches such a route only for its own project.

use crate::{api::Failure, chat_cli_token::Caller};
use axum::http::{Method, StatusCode};

/// `(method, route pattern)` a chat token may call.
pub(crate) const ROUTES: &[(&str, &str)] = &[
    // `ppm ext list`
    ("GET", "/api/extensions"),
    // `ppm ext run` and an extension's own command alias
    ("POST", "/api/extensions/commands/execute"),
    // `ppm git worktree list`
    ("GET", "/api/project/{name}/git/worktrees"),
    // `ppm git worktree add`
    ("POST", "/api/project/{name}/git/worktree/add"),
    // `ppm git worktree remove`
    ("POST", "/api/project/{name}/git/worktree/remove"),
    // `ppm git worktree prune`
    ("POST", "/api/project/{name}/git/worktree/prune"),
    // `ppm git tag`
    ("POST", "/api/project/{name}/git/tag"),
    // `ppm git continue`: finishing a rebase (or merge) that stopped on a conflict
    ("POST", "/api/project/{name}/git/operation/continue"),
    // `ppm git abort`: abandoning that rebase
    ("POST", "/api/project/{name}/git/operation/abort"),
    // `ppm design list`
    ("GET", "/api/project/{name}/designs"),
    // `ppm design create`
    ("POST", "/api/project/{name}/designs"),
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

/// Lets a chat-token request through to one of `ROUTES` for the chat's own project; refuses everything else with a 403
/// that tells the chat to use a PPM tool or ask the user.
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
        "This needs the user: a chat's PPM token cannot do it. Use the PPM tool for it instead, or ask the user."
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
        assert!(admit(&Method::GET, "/api/project/my%20proj/git/worktrees", &own).is_ok());
        assert!(admit(&Method::POST, "/api/project/my%20proj/designs", &own).is_ok());
        assert!(admit(&Method::GET, "/api/extensions", &own).is_ok());
        let other = admit(&Method::GET, "/api/project/other/git/worktrees", &own).unwrap_err();
        assert_eq!(other.0, StatusCode::FORBIDDEN);
        assert!(other.1.contains("own project"), "{}", other.1);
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
