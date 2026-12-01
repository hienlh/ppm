//! Outbound HTTP through `curl`, the way the memory embedding test does it. Everything that is
//! private (the URL of a Telegram call holds the bot token, an ntfy header holds an access token,
//! a body holds the notification) goes through a curl config on stdin, never the argument list,
//! which any local account can read from /proc.
use std::process::Stdio;
use tokio::{io::AsyncWriteExt, process::Command};

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

fn quote(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0b}' => out.push_str("\\v"),
            '\0' => return Err("Request text contains a NUL byte".into()),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

pub async fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout_seconds: u64,
) -> Result<Reply, String> {
    let mut config = format!("request = {}\nurl = {}\n", quote(method)?, quote(url)?);
    for (name, value) in headers {
        if value.contains(['\r', '\n', '\0']) || name.contains(['\r', '\n', '\0', ':']) {
            return Err("Invalid header".into());
        }
        config.push_str(&format!("header = {}\n", quote(&format!("{name}: {value}"))?));
    }
    if let Some(body) = body {
        config.push_str(&format!("data-raw = {}\n", quote(body)?));
    }
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--proto",
            "=http,https",
            "--location",
            "--max-redirs",
            "5",
            "--max-time",
            &timeout_seconds.to_string(),
            "--max-filesize",
            "4194304",
            "--write-out",
            "\n%{http_code}",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("curl is not available: {e}"))?;
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(config.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    drop(stdin);
    let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.trim().trim_start_matches("curl: ");
        return Err(if said.is_empty() { "request failed".into() } else { said.to_owned() });
    }
    let split = out
        .stdout
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or("Malformed answer")?;
    let status = std::str::from_utf8(&out.stdout[split + 1..])
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .ok_or("Malformed answer")?;
    Ok(Reply {
        status,
        body: out.stdout[..split].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoting_keeps_a_body_on_one_config_line() {
        assert_eq!(quote("a\"b\\c\nd").unwrap(), "\"a\\\"b\\\\c\\nd\"");
        assert!(quote("a\0").is_err());
    }
}
