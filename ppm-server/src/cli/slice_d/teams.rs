//! Slice (d) Family 5 — `ppm teams` (`teams-cmd.ts`, `b22b8718`): the Claude agent teams the
//! Teams panel shows, through `/api/teams`. `delete` asks the route for the team first, so a name
//! that is no team is an error rather than a silent success (the delete route removes whatever
//! folder it is given and answers ok).

use super::{
    cmdr::{Cmd, Matches},
    encode_uri_component,
    ext::{js_stringify, request},
    js_truthy, js_value_string,
    table::{cell, print_table},
    ReqOpts, C_DIM, C_GREEN, C_RESET,
};
use crate::cli::client::CliClient;
use serde_json::Value;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn family() -> Cmd {
    Cmd::new("teams", "Claude agent teams: list or delete them")
        .sub(Cmd::new("list", "List the agent teams on this machine").opt("--json", "Print JSON"))
        .sub(Cmd::new("delete <name>", "Delete an agent team's folder (its config and inboxes)"))
}

fn team_part(name: &str) -> String {
    format!("/teams/{}", encode_uri_component(name))
}

/// `String(Array.isArray(t.members) ? t.members.length : t.memberCount ?? 0)`.
fn member_count(t: &Value) -> String {
    match &t["members"] {
        Value::Array(items) => items.len().to_string(),
        _ => match t.get("memberCount") {
            None | Some(Value::Null) => "0".to_owned(),
            Some(v) => js_value_string(v),
        },
    }
}

fn rows(teams: &[Value]) -> Vec<Vec<String>> {
    teams
        .iter()
        .map(|t| {
            vec![
                cell(t.get("name")),
                member_count(t),
                if js_truthy(&t["implicit"]) { "implicit" } else { "configured" }.to_owned(),
                cell(t.get("description")),
            ]
        })
        .collect()
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("list") => {
            let answer = request(client, "GET", "/teams", None, TIMEOUT, ReqOpts::default()).await;
            if m.flag("--json") {
                return println!("{}", js_stringify(&answer, Some(2)));
            }
            let teams: &[Value] = answer.as_array().map(Vec::as_slice).unwrap_or_default();
            if teams.is_empty() {
                return println!("{C_DIM}No agent teams.{C_RESET}");
            }
            print_table(&["Name", "Members", "Kind", "Description"], &rows(teams));
        }
        Some("delete") => {
            let name = m.arg(0).unwrap_or_default();
            request(client, "GET", &team_part(name), None, TIMEOUT, ReqOpts::default()).await;
            request(client, "DELETE", &team_part(name), None, TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Team {name} deleted");
        }
        other => unreachable!("not a teams command: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_team_row_counts_members_from_the_list_or_the_count() {
        let teams = [
            json!({"name": "alpha", "members": [1, 2, 3], "description": "Alpha team"}),
            json!({"name": "beta", "implicit": true, "memberCount": 4}),
            json!({"name": "gamma", "members": "x", "memberCount": null}),
            json!({}),
        ];
        assert_eq!(
            rows(&teams),
            [
                ["alpha", "3", "configured", "Alpha team"],
                ["beta", "4", "implicit", ""],
                ["gamma", "0", "configured", ""],
                ["", "0", "configured", ""],
            ]
        );
    }

    #[test]
    fn a_team_name_is_encoded_like_encode_uri_component() {
        assert_eq!(team_part("a b/c"), "/teams/a%20b%2Fc");
    }
}
