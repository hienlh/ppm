use crate::api::{self, Failure};
use axum::{body::Bytes, http::StatusCode};
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use url::{Host, Url};

fn pasted(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| {
            !c.is_whitespace() && !matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}')
        })
        .collect();
    let mut s = cleaned.as_str();
    let loose = "\"'`‘’“”«».,;:!?…";
    let pairs = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')];
    while let (Some(first), Some(last)) = (s.chars().next(), s.chars().last()) {
        if pairs.contains(&(first, last))
            && !(first == '['
                && s[1..s.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.'))
        {
            s = &s[1..s.len() - 1];
        } else if loose.contains(first)
            || pairs
                .iter()
                .any(|&(a, b)| a == first && s.matches(a).count() > s.matches(b).count())
        {
            s = &s[first.len_utf8()..];
        } else if loose.contains(last)
            || pairs
                .iter()
                .any(|&(a, b)| b == last && s.matches(b).count() > s.matches(a).count())
        {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s.into()
}

fn target(raw: &str) -> Result<Url, Failure> {
    let cleaned = pasted(raw);
    if cleaned.is_empty() {
        return Err(api::bad("Paste the address the sign-in page sent you to"));
    }
    let lower = cleaned.to_ascii_lowercase();
    let address = if cleaned.split_once("://").is_some_and(|(s, _)| {
        !s.is_empty()
            && s.bytes().next().unwrap().is_ascii_alphabetic()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(&c))
    }) {
        cleaned
    } else if let Some(scheme) = ["https", "http"].into_iter().find(|s| {
        lower
            .strip_prefix(s)
            .is_some_and(|r| r.starts_with(':') || r.starts_with("//"))
    }) {
        format!(
            "{scheme}://{}",
            cleaned[scheme.len()..]
                .trim_start_matches(':')
                .trim_start_matches('/')
        )
    } else {
        format!("http://{}", cleaned.strip_prefix("//").unwrap_or(&cleaned))
    };
    let mut url = Url::parse(&address).map_err(|_| api::bad("Not a valid address"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(api::bad(format!(
            "Only http addresses can be delivered, not {}:",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(api::bad("The address has a user name in front of the host"));
    }
    let local = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        None => false,
    };
    if !local {
        return Err(api::bad(format!("Only this machine's own addresses (localhost, 127.0.0.1, [::1]) are allowed, not \"{}\"",url.host_str().unwrap_or(""))));
    }
    if url.port() == Some(0) {
        return Err(api::bad("Port 0 is not a port a login listens on"));
    }
    url.set_fragment(None);
    Ok(url)
}

async fn get(url: &Url) -> std::io::Result<(u16, String)> {
    // Pass the login code through a pipe. Ignore user curl configuration and proxies, and never follow a redirect.
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--noproxy",
            "*",
            "--globoff",
            "--proto",
            "=http,https",
            "--include",
            "--config",
            "-",
        ])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(
            format!(
                "url = \"{}\"\n",
                url.as_str().replace('\\', "\\\\").replace('"', "\\\"")
            )
            .as_bytes(),
        )
        .await?;
    drop(input);
    let mut reader = BufReader::new(child.stdout.take().unwrap()).take(65536);
    let status = loop {
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let status: u16 = line
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| std::io::Error::other("Missing status"))?;
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Err(std::io::Error::other("Incomplete headers"));
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        if !(100..200).contains(&status) {
            break status;
        }
    };
    let mut body = Vec::new();
    reader
        .into_inner()
        .take(8000)
        .read_to_end(&mut body)
        .await?;
    let units: Vec<_> = String::from_utf8_lossy(&body)
        .encode_utf16()
        .take(2000)
        .collect();
    Ok((status, String::from_utf16_lossy(&units)))
}

pub(crate) async fn callback(raw: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&raw).map_err(|_| api::bad("Not a valid URL"))?;
    let text = body["url"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| api::bad("Missing required field: url"))?;
    if text.encode_utf16().count() > 8192 {
        return Err(api::bad("That address is too long to be a login callback"));
    }
    let url = target(text)?;
    match tokio::time::timeout(Duration::from_secs(10), get(&url)).await {
        Ok(Ok((status, body))) => Ok(api::ok(json!({"status":status,"body":body}))),
        Ok(Err(_)) => Err(Failure(
            StatusCode::BAD_GATEWAY,
            format!(
                "Could not reach {} — the login may have already timed out",
                &url[url::Position::BeforeHost..url::Position::AfterPort]
            ),
        )),
        Err(_) => Err(Failure(
            StatusCode::BAD_GATEWAY,
            format!(
                "Nothing answered on port {} within 10s",
                url.port_or_known_default().unwrap()
            ),
        )),
    }
}
