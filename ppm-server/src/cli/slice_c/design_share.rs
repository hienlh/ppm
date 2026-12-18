//! `ppm design share create|list|revoke`: a design's review links, through the routes the Share
//! dialog calls (`/api/project/<p>/designs/<slug>/shares`, `/api/design-shares/address`). A link
//! opens one pinned snapshot of the design; `create` pins the design as it is now unless told a
//! snapshot id. The address is read from the server so the printed URL is the one reviewers open.

use super::project_ctx::{
    api_request, encode_uri_component, fail, print_table, project_api_path, C_DIM, C_GREEN, C_RESET,
    C_YELLOW, DEFAULT_TIMEOUT,
};
use crate::cli::{
    client::{in_ai_chat, CliClient},
    slice_d::{cmdr::{Cmd, Matches}, js_field, pretty_json},
};
use serde_json::{json, Map, Value};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn share_leaf(spec: &str, desc: &str) -> Cmd {
    Cmd::new(spec, desc)
        .opt("-p, --project <name>", "Project name or path (default: the project the current folder is in)")
        .opt("--json", "Print the route's answer as JSON")
}

pub(super) fn command() -> Cmd {
    Cmd::new("share", "Review links of a design: create, list, revoke")
        .sub(
            share_leaf(
                "create <slug>",
                "Create a review link to a design (gives out a link anyone holding it can open until it expires)",
            )
            .opt_default("--days <n>", "How long it opens: 1, 7 or 30 days", "7")
            .opt_default("--snapshot <id>", "The snapshot reviewers see: \"current\" takes one now, or a snapshot id from `design history`", "\"current\"")
            .opt("--label <text>", "A name for the link, at most 60 characters")
            .opt_default(
                "--mode <mode>",
                "public: open at whichever address PPM has; review: only when the review-only address is on, so the rest of PPM stays private",
                "\"public\"",
            ),
        )
        .sub(
            share_leaf("list [slug]", "List the links that still open, with their expiry (every design when no slug)")
                .opt("--all", "Also list expired and revoked links"),
        )
        .sub(
            share_leaf("revoke <id>", "Stop a link from opening (it cannot be turned back on; create a new one)")
                .opt("--design <slug>", "The design it belongs to (default: looked for in every design of the project)"),
        )
}

/// `--days`: only the presets the Share dialog offers.
pub(super) fn parse_days(raw: Option<&str>) -> Result<i64, String> {
    match raw.unwrap_or("7").trim() {
        "1" => Ok(1),
        "7" => Ok(7),
        "30" => Ok(30),
        other => Err(format!("--days must be 1, 7 or 30, not \"{other}\"")),
    }
}

pub(super) fn expires_at(days: i64, now_ms: i64) -> i64 {
    now_ms + days * DAY_MS
}

/// `--mode review` only goes ahead when links open on the review-only address (`via: share-host`).
pub(super) fn check_mode(mode: &str, address: &Value) -> Result<(), String> {
    match mode {
        "public" => Ok(()),
        "review" if address["via"] == "share-host" && address["url"].is_string() => Ok(()),
        "review" => Err("--mode review needs the review-only address, and it is off or not connected. Turn it on in the design's Share dialog (Review-only address), or use --mode public to open the link at PPM's own public address.".into()),
        other => Err(format!("--mode must be public or review, not \"{other}\"")),
    }
}

/// The full URL of a link: the address of the moment plus its `/s/<code>` path.
pub(super) fn link_url(address: &Value, link: &Value) -> Option<String> {
    let base = address["url"].as_str()?.trim_end_matches('/');
    Some(format!("{base}{}", link["path"].as_str()?))
}

fn when(ms: &Value) -> String {
    match ms.as_i64().and_then(|m| jiff::Timestamp::from_millisecond(m).ok()) {
        Some(t) => t.strftime("%Y-%m-%d %H:%M UTC").to_string(),
        None => "never".into(),
    }
}

async fn call(c: &mut CliClient, method: &str, path: &str, body: Option<Value>) -> Value {
    match api_request(c, method, path, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

fn shares_path(project: &str, slug: &str) -> String {
    project_api_path(project, &format!("designs/{}/shares", encode_uri_component(slug)), &[])
}

async fn design_slugs(c: &mut CliClient, project: &str) -> Vec<String> {
    let data = call(c, "GET", &project_api_path(project, "designs", &[]), None).await;
    data["designs"]
        .as_array()
        .map(|a| a.iter().filter_map(|d| d["slug"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// Every link of the named design, or of all designs, each tagged with its design's slug.
async fn links_of(c: &mut CliClient, project: &str, slug: Option<&str>) -> Vec<(String, Value)> {
    let slugs = match slug {
        Some(s) => vec![s.to_owned()],
        None => design_slugs(c, project).await,
    };
    let mut out = Vec::new();
    for s in slugs {
        let data = call(c, "GET", &shares_path(project, &s), None).await;
        for link in data["links"].as_array().cloned().unwrap_or_default() {
            out.push((s.clone(), link));
        }
    }
    out
}

pub(super) async fn run(mut client: CliClient, m: &Matches, project: &str) {
    let as_json = m.flag("--json");
    let c = &mut client;
    match m.path.get(2).map(String::as_str) {
        Some("create") => create(c, m, project, as_json).await,
        Some("list") => list(c, m, project, as_json).await,
        Some("revoke") => revoke(c, m, project, as_json).await,
        other => unreachable!("cmdr matched a design share path no handler owns: {other:?}"),
    }
}

async fn create(c: &mut CliClient, m: &Matches, project: &str, as_json: bool) {
    // A link gives outside people access: an AI's shell goes through the tool, which asks the user on a card.
    if in_ai_chat() {
        fail("An AI chat makes a review link with the design_share_create tool, which asks the user first on a card. Use it, or ask the user to run this command.");
    }
    let slug = m.arg(0).unwrap_or_default();
    let days = parse_days(m.value("--days")).unwrap_or_else(|e| fail(&e));
    let address = call(c, "GET", "/design-shares/address", None).await;
    check_mode(m.value("--mode").unwrap_or("public"), &address).unwrap_or_else(|e| fail(&e));
    if address["url"].is_null() {
        fail("PPM has no public address to open a link at. Turn on PPM's public link or the review-only address first.");
    }
    let mut body = Map::new();
    body.insert("version".into(), json!(m.value("--snapshot").unwrap_or("current")));
    body.insert("expiresAt".into(), json!(expires_at(days, jiff::Timestamp::now().as_millisecond())));
    if let Some(label) = m.value("--label") {
        body.insert("label".into(), json!(label));
    }
    let made = call(c, "POST", &shares_path(project, slug), Some(Value::Object(body))).await;
    let link = &made["link"];
    let url = link_url(&address, link);
    if as_json {
        let mut out = made.clone();
        out["url"] = json!(url);
        out["address"] = json!({ "kind": address["kind"], "via": address["via"], "url": address["url"] });
        println!("{}", pretty_json(&out));
        return;
    }
    println!(
        "{C_GREEN}✓{C_RESET} Share link {} for design {slug}, open until {}",
        js_field(link, "id"),
        when(&link["expiresAt"])
    );
    println!("{}", url.as_deref().unwrap_or("(no URL)"));
    println!(
        "{C_DIM}Opens at {} ({}). Anyone holding the link can open it until then; revoke it with `ppm design share revoke {}`.{C_RESET}",
        address["url"].as_str().unwrap_or("?"),
        if address["via"] == "share-host" { "review-only address" } else { "PPM's own public address" },
        js_field(link, "id")
    );
    if let Some(w) = address["warning"].as_str() {
        println!("{C_YELLOW}!{C_RESET} {w}");
    }
}

async fn list(c: &mut CliClient, m: &Matches, project: &str, as_json: bool) {
    let all = m.flag("--all");
    let address = call(c, "GET", "/design-shares/address", None).await;
    let links: Vec<(String, Value)> = links_of(c, project, m.arg(0))
        .await
        .into_iter()
        .filter(|(_, l)| all || l["status"] == "active")
        .collect();
    if as_json {
        let rows: Vec<Value> = links
            .iter()
            .map(|(slug, l)| {
                let mut row = l.clone();
                row["design"] = json!(slug);
                row["url"] = json!(link_url(&address, l));
                row
            })
            .collect();
        println!("{}", pretty_json(&json!({ "links": rows })));
        return;
    }
    if links.is_empty() {
        println!("{C_DIM}No {}share links.{C_RESET}", if all { "" } else { "active " });
        return;
    }
    let rows: Vec<Vec<String>> = links
        .iter()
        .map(|(slug, l)| {
            vec![
                slug.clone(),
                js_field(l, "id"),
                l["label"].as_str().unwrap_or("").to_owned(),
                js_field(l, "status"),
                when(&l["expiresAt"]),
                link_url(&address, l).unwrap_or_default(),
            ]
        })
        .collect();
    print_table(&["Design", "Id", "Label", "Status", "Expires", "Link"], &rows);
}

async fn revoke(c: &mut CliClient, m: &Matches, project: &str, as_json: bool) {
    let id = m.arg(0).unwrap_or_default();
    let design = match m.value("--design") {
        Some(slug) => slug.to_owned(),
        None => {
            let found = links_of(c, project, None).await;
            match found.into_iter().find(|(_, l)| l["id"] == id) {
                Some((slug, _)) => slug,
                None => fail(&format!("No share link {id} in this project")),
            }
        }
    };
    let path = format!("{}/{}", shares_path(project, &design), encode_uri_component(id));
    let done = call(c, "PATCH", &path, Some(json!({ "revoke": true }))).await;
    if as_json {
        println!("{}", pretty_json(&done));
        return;
    }
    println!("{C_GREEN}✓{C_RESET} Share link {id} of design {design} no longer opens");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_the_three_presets_of_the_share_dialog() {
        assert_eq!(parse_days(None), Ok(7));
        assert_eq!(parse_days(Some("1")), Ok(1));
        assert_eq!(parse_days(Some("30")), Ok(30));
        assert!(parse_days(Some("14")).is_err());
        assert!(parse_days(Some("0")).is_err());
        assert!(parse_days(Some("never")).is_err());
    }

    #[test]
    fn expiry_is_whole_days_after_now() {
        assert_eq!(expires_at(30, 1_000), 1_000 + 30 * 86_400_000);
    }

    #[test]
    fn review_mode_needs_the_review_only_address() {
        let review = json!({"via": "share-host", "url": "https://review.example.com"});
        let ppm = json!({"via": "ppm", "url": "https://ppm.example.com"});
        let dark = json!({"via": "share-host", "url": null});
        assert!(check_mode("public", &ppm).is_ok());
        assert!(check_mode("review", &review).is_ok());
        assert!(check_mode("review", &ppm).unwrap_err().contains("review-only address"));
        assert!(check_mode("review", &dark).is_err());
        assert!(check_mode("private", &review).unwrap_err().contains("public or review"));
    }

    #[test]
    fn a_link_url_joins_the_address_and_the_code_path() {
        let address = json!({"url": "https://review.example.com/"});
        assert_eq!(
            link_url(&address, &json!({"path": "/s/abc"})).as_deref(),
            Some("https://review.example.com/s/abc")
        );
        assert_eq!(link_url(&address, &json!({"path": null})), None, "a revoked link has no path");
        assert_eq!(link_url(&json!({"url": null}), &json!({"path": "/s/abc"})), None);
    }

    #[test]
    fn a_time_prints_in_utc_and_no_time_means_never() {
        assert_eq!(when(&json!(1_798_000_000_000i64)), "2026-12-23 04:26 UTC");
        assert_eq!(when(&Value::Null), "never");
    }
}
