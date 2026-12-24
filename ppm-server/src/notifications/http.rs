//! Outbound HTTP through `curl`, the way the memory embedding test does it. Everything that is
//! private (the URL of a Telegram call holds the bot token, an ntfy header holds an access token,
//! a body holds the notification) goes through a curl config on stdin, never the argument list,
//! which any local account can read from /proc.
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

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
    send(method, url, headers, body.map(|b| Body::Text(b)), timeout_seconds, true).await
}

pub enum Body<'a> {
    Text(&'a str),
    /// Raw bytes, which a curl config line cannot hold: they go through a private temporary file.
    Bytes(&'a [u8]),
}

/// A push service answers a push itself, so its redirects are never followed (`follow` false): a redirect would
/// re-send the body to an address nothing ever checked.
pub async fn send(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Body<'_>>,
    timeout_seconds: u64,
    follow: bool,
) -> Result<Reply, String> {
    send_capped(method, url, headers, body, timeout_seconds, follow, 4 * 1024 * 1024).await
}

/// `send` with its own answer-size cap (curl refuses a file over `max_bytes` by its declared length and stops one that
/// outgrows it): a file download is bigger than any API answer.
pub async fn send_capped(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Body<'_>>,
    timeout_seconds: u64,
    follow: bool,
    max_bytes: u64,
) -> Result<Reply, String> {
    Ok(send_inner(method, url, headers, body, timeout_seconds, follow, max_bytes, &[]).await?.0)
}

/// `send` that also reads one response header (empty when absent), for an answer whose header matters (`retry-after`).
pub async fn send_reading_header(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    timeout_seconds: u64,
    header: &str,
) -> Result<(Reply, String), String> {
    let (reply, mut values) = send_inner(method, url, headers, None, timeout_seconds, false, 4 * 1024 * 1024, &[header]).await?;
    Ok((reply, values.pop().unwrap_or_default()))
}

/// `send` that also reads several response headers, in the order named (each empty when absent): an answer whose
/// headers carry the reading itself (Anthropic's `anthropic-ratelimit-unified-*`).
pub async fn send_reading_headers(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Body<'_>>,
    timeout_seconds: u64,
    names: &[&str],
) -> Result<(Reply, Vec<String>), String> {
    send_inner(method, url, headers, body, timeout_seconds, false, 4 * 1024 * 1024, names).await
}

#[allow(clippy::too_many_arguments)]
async fn send_inner(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Body<'_>>,
    timeout_seconds: u64,
    follow: bool,
    max_bytes: u64,
    read_headers: &[&str],
) -> Result<(Reply, Vec<String>), String> {
    if read_headers.iter().any(|h| h.is_empty() || !h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) {
        return Err("Invalid header".into());
    }
    // One line per header asked for, then the status: read back from the end, so a body with new lines in it is fine.
    let mut write_out = String::new();
    for h in read_headers {
        write_out.push_str(&format!("\n%header{{{h}}}"));
    }
    write_out.push_str("\n%{http_code}");
    // `request = "HEAD"` leaves curl waiting for `Content-Length` body bytes (exit 18 / timeout);
    // `head` sets CURLOPT_NOBODY and `no-include` suppresses response headers from stdout.
    let mut config = if method.eq_ignore_ascii_case("HEAD") {
        format!("head\nno-include\nurl = {}\n", quote(url)?)
    } else {
        format!("request = {}\nurl = {}\n", quote(method)?, quote(url)?)
    };
    for (name, value) in headers {
        if value.contains(['\r', '\n', '\0']) || name.contains(['\r', '\n', '\0', ':']) {
            return Err("Invalid header".into());
        }
        config.push_str(&format!("header = {}\n", quote(&format!("{name}: {value}"))?));
    }
    let mut file = None;
    match body {
        Some(Body::Text(text)) => config.push_str(&format!("data-raw = {}\n", quote(text)?)),
        Some(Body::Bytes(bytes)) => {
            use std::io::Write;
            let mut f = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
            f.write_all(bytes).map_err(|e| e.to_string())?;
            config.push_str(&format!("data-binary = {}\n", quote(&format!("@{}", f.path().display()))?));
            file = Some(f);
        }
        None => {}
    }
    let redirects: &[&str] = if follow { &["--location", "--max-redirs", "5"] } else { &[] };
    let mut child = crate::hidden_spawn::tokio_command("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            // A literal URL is exactly one request, as with fetch: without this curl expands `[1-3]` and `{a,b}`.
            "--globoff",
            "--proto",
            "=http,https",
            "--max-time",
            &timeout_seconds.to_string(),
            "--max-filesize",
            &max_bytes.to_string(),
            "--write-out",
            &write_out,
            "--config",
            "-",
        ])
        .args(redirects)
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
    drop(file);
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
    let mut end = split;
    let mut values = Vec::with_capacity(read_headers.len());
    for _ in read_headers {
        let at = out.stdout[..end].iter().rposition(|b| *b == b'\n').ok_or("Malformed answer")?;
        values.push(String::from_utf8_lossy(&out.stdout[at + 1..end]).trim().to_owned());
        end = at;
    }
    values.reverse();
    Ok((
        Reply {
            status,
            body: out.stdout[..end].to_vec(),
        },
        values,
    ))
}

pub enum FormPart<'a> {
    Text {
        name: &'a str,
        value: &'a str,
    },
    File {
        name: &'a str,
        filename: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    },
}

fn multipart_param(s: &str) -> String {
    s.replace(['\r', '\n'], " ").replace('"', "%22")
}

/// Sends a `multipart/form-data` POST through curl's private temporary file and stdin config (never argv).
pub async fn post_multipart(
    url: &str,
    parts: &[FormPart<'_>],
    timeout_seconds: u64,
) -> Result<Reply, String> {
    let boundary = format!("----ppm{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(b"--");
        body.extend_from_slice(boundary.as_bytes());
        body.extend_from_slice(b"\r\n");
        match part {
            FormPart::Text { name, value } => {
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
                        multipart_param(name)
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(value.as_bytes());
                body.extend_from_slice(b"\r\n");
            }
            FormPart::File {
                name,
                filename,
                mime,
                bytes,
            } => {
                let mime = if mime.is_empty() || mime.contains(['\r', '\n', '\0']) {
                    "application/octet-stream"
                } else {
                    mime
                };
                body.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
                        multipart_param(name),
                        multipart_param(filename)
                    )
                    .as_bytes(),
                );
                body.extend_from_slice(bytes);
                body.extend_from_slice(b"\r\n");
            }
        }
    }
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    let content_type = format!("multipart/form-data; boundary={boundary}");
    send_capped(
        "POST",
        url,
        &[("Content-Type", &content_type)],
        Some(Body::Bytes(&body)),
        timeout_seconds,
        true,
        4 * 1024 * 1024,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoting_keeps_a_body_on_one_config_line() {
        assert_eq!(quote("a\"b\\c\nd").unwrap(), "\"a\\\"b\\\\c\\nd\"");
        assert!(quote("a\0").is_err());
    }

    #[tokio::test]
    async fn head_request_handles_nonzero_content_length_and_respects_max_bytes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 1024];
                let n = sock.read(&mut req).await.unwrap();
                assert!(
                    std::str::from_utf8(&req[..n]).unwrap().starts_with("HEAD "),
                    "expected HEAD request"
                );
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 50000000\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        });
        let url = format!("http://{addr}/ppm-windows-x64.zip");
        // Under the archive cap: HEAD succeeds with status 200 and empty body.
        let ok_reply = send_capped("HEAD", &url, &[], None, 5, true, 256 * 1024 * 1024)
            .await
            .expect("HEAD within max_bytes should succeed");
        assert_eq!(ok_reply.status, 200);
        assert!(ok_reply.body.is_empty());
        // Below declared Content-Length: curl still enforces --max-filesize.
        let over_cap = send_capped("HEAD", &url, &[], None, 5, true, 4 * 1024 * 1024).await;
        assert!(over_cap.is_err(), "HEAD over max_bytes should fail");
        srv.await.unwrap();
    }
}
