//! `open_url` (`open-url-tool.ts` of the pinned reference): a web server running on this machine — a dev server, typically — shown in a
//! web-preview tab on the device the user is chatting from, the tab Port Forwarding opens.
//!
//! Only the host's own servers: a device cannot reach `localhost` on the host, and the tool is not there to put arbitrary sites inside PPM.
//! The device reaches the server through a forward the user already runs for that port, else a private Tailscale forward PPM starts (the
//! tailnet's own devices only), else directly, which works only from a browser on the host. PPM never opens a public Cloudflare link for the
//! AI. A chat may have PPM start forwards for [`MAX_FORWARDS_PER_CHAT`] ports only.
use super::turn_grants;
use crate::{
    api::{self, Failure},
    assistant::device_broker::{tab_open_broker, Outcome},
    basic::{appearance::{js_trim, utf16_len}, settings_store},
    mcp_http::text_result,
    network::forward_hop::listening_loopback,
    Server,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::Duration,
};
use url::Url;

pub(super) const TOOLS: [&str; 1] = ["open_url"];

/// How long a device has to say the tab is open.
const OPEN_URL_WAIT: Duration = Duration::from_millis(8_000);
/// Ports one chat may have PPM forward privately; an agent cannot expose every port it finds.
const MAX_FORWARDS_PER_CHAT: usize = 4;

/// Chat session id → the ports PPM has forwarded for it, a forward still starting included.
static FORWARDED: Mutex<Option<HashMap<String, HashSet<u16>>>> = Mutex::new(None);

#[derive(Debug, PartialEq)]
pub(super) struct LocalUrl {
    https: bool,
    port: u16,
    /// Path, query and fragment as asked for: never joined as a string, which `//host` would escape.
    pathname: String,
    search: String,
    hash: String,
}

impl LocalUrl {
    fn protocol(&self) -> &'static str {
        if self.https { "https" } else { "http" }
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0" | "[::]")
        || host.strip_prefix("127.").is_some_and(|rest| {
            let parts: Vec<&str> = rest.split('.').collect();
            parts.len() == 3 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// The page asked for, when it is one on this machine (`parseLocalUrl`).
pub(super) fn parse_local_url(input: &Value) -> Result<LocalUrl, String> {
    let Some(text) = input.as_str().filter(|t| !js_trim(t).is_empty()) else {
        return Err("`url` is required: the page on this machine, such as http://localhost:5173/.".into());
    };
    if utf16_len(text) > 4096 {
        return Err("`url` is too long.".into());
    }
    let given = js_trim(text);
    let has_scheme = {
        let bytes = given.as_bytes();
        bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && given.find("://").is_some_and(|at| given[1..at].bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')))
    };
    let raw = if (1..=5).contains(&given.len()) && given.bytes().all(|b| b.is_ascii_digit()) {
        format!("http://localhost:{given}/")
    } else if has_scheme {
        given.to_owned()
    } else {
        format!("http://{given}")
    };
    let url = Url::parse(&raw).map_err(|_| format!("{given} is not a URL."))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("Only an http or https page opens in a tab.".into());
    }
    let host = url.host_str().unwrap_or_default();
    if !is_loopback_host(host) {
        let shown = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_owned(),
        };
        return Err(format!("open_url shows servers running on this machine (localhost) only, and {shown} is not one. Give the user that link in your reply instead."));
    }
    if !url.username().is_empty() || url.password().is_some_and(|p| !p.is_empty()) {
        return Err("`url` must not carry a user name or password.".into());
    }
    let https = url.scheme() == "https";
    Ok(LocalUrl {
        https,
        port: url.port_or_known_default().unwrap_or(if https { 443 } else { 80 }),
        pathname: url.path().to_owned(),
        search: url.query().filter(|q| !q.is_empty()).map(|q| format!("?{q}")).unwrap_or_default(),
        hash: url.fragment().filter(|f| !f.is_empty()).map(|f| format!("#{f}")).unwrap_or_default(),
    })
}

/// The page at `origin`. The parts are set one by one: as a string, a path such as `//evil.com/` (from `http://localhost:5173//evil.com/`)
/// is a URL of its own and would leave the forward.
fn page_on(origin: &str, url: &LocalUrl) -> String {
    let mut page = Url::parse(origin).expect("an origin PPM built itself");
    page.set_path(&url.pathname);
    page.set_query(url.search.strip_prefix('?'));
    page.set_fragment(url.hash.strip_prefix('#'));
    page.into()
}

/// The ports PPM itself answers on: the configured one (8080 while none is set), and the one this server is bound to. A configuration
/// that cannot be read is an error, never "no setting": the port that would then go unchecked may be the one PPM answers on.
async fn own_ports(s: &Server) -> Result<Vec<u16>, Failure> {
    let configured = api::db(s.clone(), |db| {
        Ok(settings_store::get(db, "port")?.and_then(|v| v.as_u64()).and_then(|n| u16::try_from(n).ok()))
    })
    .await?;
    Ok(ports_of(configured, s.network.ppm_port))
}

fn ports_of(configured: Option<u16>, bound: u16) -> Vec<u16> {
    [configured.unwrap_or(8080), bound].into_iter().filter(|p| *p > 0).collect()
}

/// The forward the user already runs for a port: a private Tailscale one before a public quick tunnel.
fn existing_forward(s: &Server, port: u16) -> Option<(String, &'static str)> {
    if let Some(f) = s.network.tailscale_forwards.list().into_iter().find(|f| f.port == port) {
        return Some((f.url, "tailscale"));
    }
    s.network.active_tunnels.get_url(port).map(|url| (url, "cloudflare"))
}

/// Takes `port` for `session` before its forward starts, so calls made together cannot pass the limit; `false` when the chat already
/// holds [`MAX_FORWARDS_PER_CHAT`] other ports (under the id it had then or has now).
async fn take_forward_slot(s: &Server, session: &str, port: u16) -> Result<bool, Failure> {
    let session = session.to_owned();
    api::db(s.clone(), move |db| {
        let chat = turn_grants::canonical(db, &session);
        let mut guard = FORWARDED.lock().unwrap_or_else(|p| p.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        let taken: HashSet<u16> = map.iter().filter(|(key, _)| turn_grants::canonical(db, key) == chat).flat_map(|(_, ports)| ports.iter().copied()).collect();
        if !taken.contains(&port) && taken.len() >= MAX_FORWARDS_PER_CHAT {
            return Ok(false);
        }
        map.entry(session).or_default().insert(port);
        Ok(true)
    })
    .await
}

fn release_forward_slot(session: &str, port: u16) {
    let mut guard = FORWARDED.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(ports) = guard.as_mut().and_then(|m| m.get_mut(session)) {
        ports.remove(&port);
    }
}

/// A deleted chat's forwards are no longer counted against anything.
pub(super) fn forget(session: &str) {
    if let Some(map) = FORWARDED.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        map.remove(session);
    }
}

pub(super) async fn call(s: &Server, session: &str, args: &Value) -> Result<Value, Failure> {
    let parsed = match parse_local_url(&args["url"]) {
        Ok(p) => p,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let (protocol, port) = (parsed.protocol(), parsed.port);
    let asked = page_on(&format!("{protocol}://localhost:{port}/"), &parsed);
    if own_ports(s).await?.contains(&port) {
        return Ok(text_result(&format!("Port {port} is PPM itself, which the user already has open."), true));
    }
    if listening_loopback(port).await.is_none() {
        return Ok(text_result(&format!("Nothing is listening on port {port} on this machine. Start the server first, wait until it says it is ready, then call open_url again."), true));
    }

    let mut base = format!("{protocol}://localhost:{port}/");
    let mut via = "local";
    let mut how = "directly, which works because that device is this machine".to_owned();
    let mut forward_failed: Option<String> = None;
    if let Some((url, kind)) = existing_forward(s, port) {
        how = format!(
            "through the {} forward the user already has for port {port} ({url})",
            if kind == "tailscale" { "private Tailscale" } else { "public Cloudflare" }
        );
        (base, via) = (url, kind);
    } else if !take_forward_slot(s, session, port).await? {
        forward_failed = Some(format!("this chat already had {MAX_FORWARDS_PER_CHAT} ports forwarded, the most PPM starts for one chat"));
    } else {
        match s.network.tailscale_forwards.start(port, s.network.frame_ancestors.clone()).await {
            Ok(forward) => {
                how = format!(
                    "through a private Tailscale forward PPM started for port {port} ({}), which only the user's own devices can open; it runs until stopped in Port Forwarding",
                    forward.url
                );
                (base, via) = (forward.url, "tailscale");
            }
            Err(message) => {
                release_forward_slot(session, port);
                forward_failed = Some(message);
            }
        }
    }
    let url = if via == "local" { asked.clone() } else { page_on(&base, &parsed) };

    let request = json!({"tool": "open_url", "url": url, "port": port, "via": via});
    match tab_open_broker().request(session, &request, Some(OPEN_URL_WAIT), None).await {
        Outcome::Failed { message, .. } => Ok(text_result(&format!("{message} The page is {asked}."), true)),
        Outcome::Answered(result) if result["opened"] != true => {
            let fix = forward_failed
                .map(|why| format!(" PPM could not forward the port privately ({why}); the user can forward it in Port Forwarding, or open {asked} on this machine."))
                .unwrap_or_default();
            Ok(text_result(&format!("The user's device could not open {asked}: {}.{fix}", super::open::device_error(result["error"].as_str())), true))
        }
        Outcome::Answered(_) => Ok(text_result(
            &format!("Opened {asked} in a PPM tab on the user's device, {how}. Nothing about the page comes back: check it with your own tools if you need to."),
            false,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(input: &str) -> LocalUrl {
        parse_local_url(&json!(input)).unwrap_or_else(|e| panic!("{input}: {e}"))
    }
    fn err(input: Value) -> String {
        parse_local_url(&input).unwrap_err()
    }

    #[test]
    fn the_configured_port_and_the_bound_port_are_both_ppm() {
        assert_eq!(ports_of(None, 0), vec![8080]);
        assert_eq!(ports_of(None, 8081), vec![8080, 8081]);
        assert_eq!(ports_of(Some(9000), 9100), vec![9000, 9100], "a supervisor port that differs from the bound one: both are PPM");
        assert_eq!(ports_of(Some(9000), 9000), vec![9000, 9000]);
    }

    #[tokio::test]
    async fn a_lookup_that_fails_stops_the_call_before_anything_is_listened_for_forwarded_or_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.execute("DROP TABLE settings", []).unwrap();
        }
        let session = "0b6f5f26-6a0c-4a4e-8d0f-5e6f1f3c2a12";
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = call(&server, session, &json!({ "url": port.to_string() })).await;
        assert!(asked.is_err(), "a port setting that could not be read was taken for none: {asked:?}");
        let held = FORWARDED.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|m| m.contains_key(session));
        assert!(!held, "a forward slot was taken before the lookup failed");
    }

    #[tokio::test]
    async fn the_configured_port_is_refused_when_it_differs_from_the_bound_one() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let configured = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = configured.local_addr().unwrap().port();
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            settings_store::put(&db, "port", &json!(port)).unwrap();
        }
        assert_ne!(server.network.ppm_port, port);
        let answer = call(&server, "0b6f5f26-6a0c-4a4e-8d0f-5e6f1f3c2a13", &json!({ "url": port.to_string() })).await.unwrap();
        assert_eq!(answer["isError"], true);
        assert!(answer["content"][0]["text"].as_str().unwrap().contains("is PPM itself"), "{answer}");
    }

    #[test]
    fn a_port_or_a_loopback_address_is_a_page_on_this_machine() {
        assert_eq!(ok("5173"), LocalUrl { https: false, port: 5173, pathname: "/".into(), search: "".into(), hash: "".into() });
        assert_eq!(ok(" localhost:3000/admin?x=1#top ").pathname, "/admin");
        let u = ok("https://127.0.0.1/a?x=1#top");
        assert_eq!((u.https, u.port, u.search.as_str(), u.hash.as_str()), (true, 443, "?x=1", "#top"));
        for host in ["localhost", "127.0.0.1", "127.9.8.7", "[::1]", "0.0.0.0", "[::]", "LOCALHOST", "0x7f.1", "[0:0:0:0:0:0:0:1]"] {
            assert!(parse_local_url(&json!(format!("http://{host}:8000"))).is_ok(), "{host}");
        }
        assert_eq!(ok("http://localhost:80").port, 80);
        assert_eq!(ok("localhost").port, 80);
    }

    #[test]
    fn anything_else_is_refused_with_the_references_words() {
        assert!(err(json!(null)).starts_with("`url` is required"));
        assert!(err(json!("   ")).starts_with("`url` is required"));
        assert!(err(json!(5173)).starts_with("`url` is required"));
        assert_eq!(err(json!("a".repeat(4097))), "`url` is too long.");
        assert_eq!(err(json!("http://")), "http:// is not a URL.");
        assert_eq!(err(json!("ftp://localhost/")), "Only an http or https page opens in a tab.");
        assert_eq!(err(json!("file:///etc/passwd")), "Only an http or https page opens in a tab.");
        assert!(err(json!("http://example.com:8080/")).contains("and example.com:8080 is not one"));
        assert!(err(json!("http://example.com/")).contains("and example.com is not one"));
        assert!(err(json!("http://localhost.example.com/")).contains("is not one"));
        assert!(err(json!("http://127.0.0.1.example.com/")).contains("is not one"));
        assert!(err(json!("http://user:pw@localhost:3000/")).contains("must not carry a user name or password"));
        assert!(err(json!("http://user@localhost:3000/")).contains("must not carry a user name or password"));
        assert!(parse_local_url(&json!("http://:@localhost:3000/")).is_ok());
    }

    #[test]
    fn a_path_cannot_leave_the_forward() {
        let u = ok("http://localhost:5173//evil.com/x?q=1#h");
        assert_eq!(u.pathname, "//evil.com/x");
        assert_eq!(page_on("https://box.ts.net:8443/", &u), "https://box.ts.net:8443//evil.com/x?q=1#h");
        assert_eq!(page_on("http://localhost:5173/", &ok("5173")), "http://localhost:5173/");
        assert_eq!(page_on("http://localhost:5173/", &ok("http://localhost:5173/?#")), "http://localhost:5173/");
    }
}
