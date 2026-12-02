//! ntfy: one JSON publish per notification. JSON rather than ntfy's header form, because a header
//! value has to be ASCII and titles here carry session and device names in any language.
use super::{format, http, Payload};
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::LazyLock;

const TIMEOUT_S: u64 = 10;
const URGENT_PRIORITY: u8 = 4;

#[derive(Clone, Default)]
pub struct Config {
    pub server: String,
    pub topic: String,
    pub token: String,
}

/// 400 = fix the settings, 502 = the server or the network.
pub struct Error {
    pub message: String,
    pub status: u16,
}
fn fail(message: String, status: u16) -> Error {
    Error { message, status }
}

pub fn stored(db: &Connection) -> Config {
    let v = super::read(db, "ntfy").unwrap_or(Value::Null);
    let text = |k: &str| v[k].as_str().unwrap_or("").to_owned();
    Config { server: text("server"), topic: text("topic"), token: text("token") }
}

/// The saved server and topic, or `None` while ntfy is not set up.
pub fn saved(db: &Connection) -> Option<Config> {
    Some(stored(db)).filter(|c| !c.server.is_empty() && !c.topic.is_empty())
}

pub fn save(db: &Connection, config: &Config) -> rusqlite::Result<()> {
    super::write(db, "ntfy", &json!({"server":config.server,"topic":config.topic,"token":config.token}))
}

/// The status the Settings pane sees. The access token never leaves the server.
pub fn status(config: &Config) -> Value {
    json!({"configured":!config.server.is_empty() && !config.topic.is_empty(),"server":config.server,"topic":config.topic,"tokenSet":!config.token.is_empty()})
}

pub fn topic_valid(topic: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-_A-Za-z0-9]{1,64}$").unwrap());
    RE.is_match(topic)
}

/// `ntfy.example.com` or `https://ntfy.sh/` reduced to `https://host[:port][/path]`. `None` for anything that
/// is not an http(s) address, carries credentials, or names a host outside ASCII (JavaScript would punycode it).
pub fn normalize_server(value: &str) -> Option<String> {
    let typed = value.trim();
    if typed.is_empty() {
        return None;
    }
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").unwrap());
    let full = if SCHEME.is_match(typed) { typed.to_owned() } else { format!("https://{typed}") };
    let (scheme, rest) = full.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return None;
    }
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let (host, port) = match authority.strip_prefix('[') {
        Some(inner) => {
            let (ip, after) = inner.split_once(']')?;
            if ip.is_empty() || !ip.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
                return None;
            }
            (format!("[{}]", ip.to_ascii_lowercase()), after.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p)),
            None => (authority.to_ascii_lowercase(), None),
        },
    };
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || "-._[]:".contains(c)) {
        return None;
    }
    let port = match port {
        None | Some("") => None,
        Some(p) => {
            let n: u32 = p.parse().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit()))?;
            if n > 65535 {
                return None;
            }
            Some(n).filter(|n| !((scheme == "http" && *n == 80) || (scheme == "https" && *n == 443)))
        }
    };
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/').skip(1) {
        match seg {
            "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    let path: String = segments
        .iter()
        .map(|s| {
            let mut out = String::from("/");
            for c in s.chars() {
                if c.is_ascii() && !matches!(c, ' ' | '"' | '<' | '>' | '`' | '{' | '}') && !c.is_ascii_control() {
                    out.push(c);
                } else {
                    let mut buf = [0; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        out.push_str(&format!("%{b:02X}"));
                    }
                }
            }
            out
        })
        .collect();
    let path = path.trim_end_matches('/');
    Some(match port {
        Some(p) => format!("{scheme}://{host}:{p}{path}"),
        None => format!("{scheme}://{host}{path}"),
    })
}

fn host_of(server: &str) -> &str {
    server.split_once("://").map_or(server, |(_, r)| r).split('/').next().unwrap_or(server)
}

fn reason(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

async fn fetch(config: &Config, method: &str, path: &str, token: bool, body: Option<&str>) -> Result<http::Reply, Error> {
    let bearer = format!("Bearer {}", config.token);
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    if token && !config.token.is_empty() {
        headers.push(("Authorization", &bearer));
    }
    http::request(method, &format!("{}{path}", config.server), &headers, body, TIMEOUT_S)
        .await
        .map_err(|e| {
            let said = if config.token.is_empty() { e } else { e.replace(&config.token, "[REDACTED]") };
            fail(format!("Could not reach {}: {said}", config.server), 502)
        })
}

/// ntfy answers an error as `{"code":40301,"http":403,"error":"forbidden",…}`.
fn refusal(reply: &http::Reply, config: &Config) -> Error {
    let said = serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|b| b["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| match reason(reply.status) {
            "" => "error".into(),
            r => r.into(),
        });
    let host = host_of(&config.server);
    let message = match reply.status {
        401 => format!("{host} did not accept the access token ({said})"),
        403 if !config.token.is_empty() => format!("This access token may not publish to \"{}\" on {host} ({said})", config.topic),
        403 => format!("{host} needs an access token to publish to \"{}\" ({said})", config.topic),
        s => format!("{host} answered {s}: {said}"),
    };
    fail(message, 502)
}

pub async fn publish(config: &Config, message: Value) -> Result<(), Error> {
    let mut body = json!({"topic":config.topic});
    for (k, v) in message.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    let reply = fetch(config, "POST", "/", true, Some(&body.to_string())).await?;
    if !(200..300).contains(&reply.status) {
        return Err(refusal(&reply, config));
    }
    Ok(())
}

/// Before saving: the address must answer as an ntfy server, and a token must be one it accepts.
/// Whether the token may publish to the topic only a publish can tell, which is what Send a test is for.
pub async fn check_server(config: &Config) -> Result<(), Error> {
    let host = host_of(&config.server).to_owned();
    let health = fetch(config, "GET", "/v1/health", false, None).await?;
    let healthy = serde_json::from_slice::<Value>(&health.body).is_ok_and(|b| b["healthy"] == true);
    if !(200..300).contains(&health.status) || !healthy {
        return Err(fail(format!("{host} does not answer like an ntfy server"), 400));
    }
    if config.token.is_empty() {
        return Ok(());
    }
    // A 404 is a server without accounts, where the token is simply unused.
    let account = fetch(config, "GET", "/v1/account", true, None).await?;
    if account.status == 401 {
        return Err(fail(format!("{host} did not accept the access token"), 400));
    }
    Ok(())
}

pub async fn send(config: &Config, payload: &Payload, device: &str, urgent: bool, base_url: Option<&str>) -> Result<(), Error> {
    let (title, message) = format::push(payload, device);
    let mut body = json!({"title":title,"message":message,"click":format::link_with_base(payload, base_url)});
    if urgent {
        body["priority"] = json!(URGENT_PRIORITY);
    }
    publish(config, body).await
}

pub async fn send_test(config: &Config, device: &str, base_url: Option<&str>) -> Result<(), Error> {
    let link = format::link_with_base(&Payload::default(), base_url);
    publish(config, json!({"title":format!("Test · {device}"),"message":"ntfy notifications from PPM are working.","click":link})).await
}

/// An ntfy failure as it may be logged: on a public server the topic is the shared secret, so it is cut out
/// and the server reduced to its host.
pub fn loggable(message: &str, config: &Config) -> String {
    message.replace(&config.server, host_of(&config.server)).replace(&config.topic, "[topic]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_reduce_to_scheme_host_and_path() {
        let n = normalize_server;
        assert_eq!(n("ntfy.example.com").unwrap(), "https://ntfy.example.com");
        assert_eq!(n(" HTTPS://Ntfy.SH:443/ ").unwrap(), "https://ntfy.sh");
        assert_eq!(n("http://127.0.0.1:8080/a//").unwrap(), "http://127.0.0.1:8080/a");
        assert_eq!(n("http://h:80/x/../y/./z?q#f").unwrap(), "http://h/y/z");
        assert_eq!(n("http://[::1]:9/").unwrap(), "http://[::1]:9");
        assert!(n("ftp://h").is_none());
        assert!(n("https://u:p@h").is_none());
        assert!(n("https://").is_none());
        assert!(n("http://h:99999").is_none());
        assert!(n("").is_none());
    }
    #[test]
    fn topics_follow_ntfys_rule() {
        assert!(topic_valid("a-B_9"));
        assert!(!topic_valid("a b"));
        assert!(!topic_valid(&"a".repeat(65)));
    }
    #[test]
    fn logs_never_name_the_topic() {
        let c = Config { server: "https://n.example/x".into(), topic: "secret".into(), token: String::new() };
        assert_eq!(loggable("https://n.example/x forbids secret", &c), "n.example forbids [topic]");
    }
}
