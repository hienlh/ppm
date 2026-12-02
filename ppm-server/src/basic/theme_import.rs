//! SSRF-hardened HTTPS fetch and bounded VSIX zip extraction for theme import
//! (port of TypeScript `src/services/theme-import/{fetch-url,unzip-vsix,import-service}.ts`).
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    net::IpAddr,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::Instant,
};
use url::{Host, Url};

pub(crate) const MAX_JSON_BYTES: usize = 5 * 1024 * 1024;
pub(crate) const MAX_VSIX_BYTES: usize = 20 * 1024 * 1024;

const MAX_REDIRECTS: usize = 3;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 8 * 1024;

const MAX_TOTAL_UNCOMPRESSED: u64 = 50 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;
const MAX_ENTRY_BYTES: usize = 5 * 1024 * 1024;

pub(crate) struct FetchResult {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub final_url: String,
}

#[derive(Debug)]
pub(crate) struct ExtractedTheme {
    pub label: String,
    pub json: Value,
}

/// True if `url` or `content_type` indicates a `.vsix`/zip payload rather than raw theme JSON.
pub(crate) fn looks_like_vsix(url: &str, content_type: &str) -> bool {
    let lower_url = url.to_ascii_lowercase();
    let before_query = lower_url.split('?').next().unwrap_or(&lower_url);
    if before_query.ends_with(".vsix") || lower_url.contains("vspackage") {
        return true;
    }
    let ct = content_type.to_ascii_lowercase();
    ct.contains("zip") || ct.contains("vsix") || ct.contains("octet-stream")
}

/// True if an IPv4/IPv6 address is in a private, loopback, link-local, CGNAT, multicast, or
/// reserved range (matching TS `isBlockedIp`, plus full IPv6 `fe80::/10`, `fc00::/7`, `ff00::/8`,
/// and IPv4-mapped `::ffff:a.b.c.d`).
pub(crate) fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, ..] = v.octets();
            a == 10
                || a == 127
                || a == 0
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
                || a >= 224
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            let first = v.segments()[0];
            v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || (first & 0xffc0) == 0xfe80
                || (first & 0xfe00) == 0xfc00
        }
    }
}

fn assert_https(raw: &str) -> Result<Url, String> {
    if raw.contains(['\r', '\n', '\0']) {
        return Err("Invalid URL".into());
    }
    let parsed = Url::parse(raw).map_err(|_| "Invalid URL".to_string())?;
    if parsed.scheme() != "https" {
        return Err("Only https:// URLs are allowed".into());
    }
    if parsed.host().is_none() || parsed.as_str().contains(['\r', '\n', '\0']) {
        return Err("Invalid URL".into());
    }
    Ok(parsed)
}

enum ResolvedHost {
    Literal,
    Domain {
        host: String,
        port: u16,
        ips: Vec<IpAddr>,
    },
}

async fn assert_host_allowed(url: &Url, deadline: Instant) -> Result<ResolvedHost, String> {
    match url.host() {
        Some(Host::Ipv4(ip)) => {
            if is_blocked_ip(IpAddr::V4(ip)) {
                return Err("Blocked IP address".into());
            }
            Ok(ResolvedHost::Literal)
        }
        Some(Host::Ipv6(ip)) => {
            if is_blocked_ip(IpAddr::V6(ip)) {
                return Err("Blocked IP address".into());
            }
            Ok(ResolvedHost::Literal)
        }
        Some(Host::Domain(domain)) => {
            let port = url.port_or_known_default().unwrap_or(443);
            let addrs = tokio::time::timeout_at(deadline, tokio::net::lookup_host((domain, port)))
                .await
                .map_err(|_| "Fetch timed out".to_string())?
                .map_err(|_| "getaddrinfo ENOTFOUND".to_string())?;
            let mut ips: Vec<IpAddr> = Vec::new();
            for addr in addrs {
                let ip = addr.ip();
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            if ips.is_empty() {
                return Err("DNS resolution failed".into());
            }
            for ip in &ips {
                if is_blocked_ip(*ip) {
                    return Err("Host resolves to a blocked IP".into());
                }
            }
            Ok(ResolvedHost::Domain {
                host: domain.to_owned(),
                port,
                ips,
            })
        }
        None => Err("Invalid URL".into()),
    }
}

fn quote_curl_config(text: &str) -> Result<String, String> {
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
            '\0' => return Err("Invalid URL".into()),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

fn has_https_proxy_env() -> bool {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

struct ParsedHeaders {
    status: u16,
    location: Option<String>,
    content_type: String,
    content_length: Option<u64>,
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((pos, pos + 4));
    }
    if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        return Some((pos, pos + 2));
    }
    None
}

fn parse_header_block(raw: &[u8]) -> Option<ParsedHeaders> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut lines = text.split('\n').map(|l| l.trim_end_matches('\r'));
    let status_line = lines.next()?;
    let mut parts = status_line.split_ascii_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/") {
        return None;
    }
    let status: u16 = parts.next()?.parse().ok()?;
    let mut location = None;
    let mut content_type = String::new();
    let mut content_length = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("location") {
                location = Some(val.to_owned());
            } else if name.eq_ignore_ascii_case("content-type") {
                content_type = val.to_owned();
            } else if name.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = val.parse::<u64>() {
                    content_length = Some(content_length.unwrap_or(0).max(len));
                }
            }
        }
    }
    Some(ParsedHeaders {
        status,
        location,
        content_type,
        content_length,
    })
}

async fn drain_bounded(mut pipe: tokio::process::ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let avail = MAX_STDERR_BYTES.saturating_sub(kept.len());
                if avail > 0 {
                    kept.extend_from_slice(&buf[..n.min(avail)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).trim().to_owned()
}

enum HopOutcome {
    Redirect { location: Option<String> },
    Ok { bytes: Vec<u8>, content_type: String },
}

async fn kill_and_reap(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

async fn fetch_one_hop(
    url: &Url,
    resolved: &ResolvedHost,
    max_bytes: usize,
    deadline: Instant,
) -> Result<HopOutcome, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("Fetch timed out".into());
    }
    let timeout_secs = remaining.as_secs().saturating_add(1).max(1);

    let mut config = format!(
        "request = \"GET\"\nurl = {}\nheader = \"User-Agent: PPM-ThemeImport/1\"\n",
        quote_curl_config(url.as_str())?
    );
    // Pin DNS directly to the validated public IP when connecting without an env HTTPS proxy,
    // preventing DNS-rebinding TOCTOU between our check and curl's connection.
    if !has_https_proxy_env() {
        if let ResolvedHost::Domain { host, port, ips } = resolved {
            if !host.contains([':', '\r', '\n', '\0', ' ']) && !ips.is_empty() {
                let addrs = ips
                    .iter()
                    .map(|ip| match ip {
                        IpAddr::V4(v4) => v4.to_string(),
                        IpAddr::V6(v6) => format!("[{v6}]"),
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                config.push_str(&format!(
                    "resolve = {}\n",
                    quote_curl_config(&format!("{host}:{port}:{addrs}"))?
                ));
            }
        }
    }

    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--globoff",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "0",
            "--suppress-connect-headers",
            "--include",
            "--no-buffer",
            "--max-time",
            &timeout_secs.to_string(),
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Fetch failed: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        match tokio::time::timeout_at(deadline, stdin.write_all(config.as_bytes())).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                kill_and_reap(&mut child).await;
                return Err(format!("Fetch failed: {e}"));
            }
            Err(_) => {
                kill_and_reap(&mut child).await;
                return Err("Fetch timed out".into());
            }
        }
    }

    let mut stdout = child.stdout.take().unwrap();
    let stderr_pipe = child.stderr.take().unwrap();
    let stderr_task = tokio::spawn(drain_bounded(stderr_pipe));

    let mut pending = Vec::new();
    let mut buf = [0u8; 16 * 1024];

    let (headers, initial_body) = loop {
        if let Some((hdr_end, body_start)) = find_header_end(&pending) {
            let parsed = match parse_header_block(&pending[..hdr_end]) {
                Some(p) => p,
                None => {
                    kill_and_reap(&mut child).await;
                    return Err("Fetch failed: malformed HTTP response headers".into());
                }
            };
            pending.drain(..body_start);
            if (100..200).contains(&parsed.status) {
                continue;
            }
            break (parsed, pending);
        }
        if pending.len() > MAX_HEADER_BYTES {
            kill_and_reap(&mut child).await;
            return Err("Fetch failed: response headers too large".into());
        }
        let read_res = tokio::time::timeout_at(deadline, stdout.read(&mut buf)).await;
        let n = match read_res {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                kill_and_reap(&mut child).await;
                return Err(format!("Fetch failed: {e}"));
            }
            Err(_) => {
                kill_and_reap(&mut child).await;
                return Err("Fetch timed out".into());
            }
        };
        if n == 0 {
            let exit = tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .ok()
                .and_then(|r| r.ok());
            if exit.and_then(|s| s.code()) == Some(28) {
                return Err("Fetch timed out".into());
            }
            let stderr_text = stderr_task.await.unwrap_or_default();
            let detail = if !stderr_text.is_empty() {
                stderr_text.trim_start_matches("curl: ").to_owned()
            } else {
                format!("exit {}", exit.and_then(|s| s.code()).unwrap_or(-1))
            };
            return Err(format!("Fetch failed: {detail}"));
        }
        pending.extend_from_slice(&buf[..n]);
    };

    if (300..400).contains(&headers.status) {
        kill_and_reap(&mut child).await;
        return Ok(HopOutcome::Redirect {
            location: headers.location,
        });
    }

    if !(200..300).contains(&headers.status) {
        kill_and_reap(&mut child).await;
        return Err(format!("Fetch failed: HTTP {}", headers.status));
    }

    if headers
        .content_length
        .is_some_and(|len| len > max_bytes as u64)
        || initial_body.len() > max_bytes
    {
        kill_and_reap(&mut child).await;
        return Err("Response exceeds size limit".into());
    }

    let mut body = initial_body;
    loop {
        let read_res = tokio::time::timeout_at(deadline, stdout.read(&mut buf)).await;
        let n = match read_res {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                kill_and_reap(&mut child).await;
                return Err(format!("Fetch failed: {e}"));
            }
            Err(_) => {
                kill_and_reap(&mut child).await;
                return Err("Fetch timed out".into());
            }
        };
        if n == 0 {
            break;
        }
        if body.len().saturating_add(n) > max_bytes {
            kill_and_reap(&mut child).await;
            return Err("Response exceeds size limit".into());
        }
        body.extend_from_slice(&buf[..n]);
    }

    let exit = match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => return Err(format!("Fetch failed: {e}")),
        Err(_) => {
            kill_and_reap(&mut child).await;
            return Err("Fetch timed out".into());
        }
    };
    if !exit.success() {
        if exit.code() == Some(28) {
            return Err("Fetch timed out".into());
        }
        let stderr_text = stderr_task.await.unwrap_or_default();
        let detail = if !stderr_text.is_empty() {
            stderr_text.trim_start_matches("curl: ").to_owned()
        } else {
            format!("exit {}", exit.code().unwrap_or(-1))
        };
        return Err(format!("Fetch failed: {detail}"));
    }

    Ok(HopOutcome::Ok {
        bytes: body,
        content_type: headers.content_type,
    })
}

/// SSRF-hardened HTTPS fetch matching TS `safeFetch`: HTTPS only, blocks private/loopback/
/// link-local/CGNAT/multicast/reserved IPs on every hop, manually follows up to 3 redirects,
/// enforces a 15s total deadline and `max_bytes` body cap.
pub(crate) async fn safe_fetch(url: &str, max_bytes: usize) -> Result<FetchResult, String> {
    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let mut current = assert_https(url)?;

    for hop in 0..=MAX_REDIRECTS {
        let resolved = assert_host_allowed(&current, deadline).await?;
        match fetch_one_hop(&current, &resolved, max_bytes, deadline).await? {
            HopOutcome::Redirect { location } => {
                let Some(loc) = location.filter(|s| !s.is_empty()) else {
                    return Err("Redirect without location".into());
                };
                if hop == MAX_REDIRECTS {
                    return Err("Too many redirects".into());
                }
                let next = current
                    .join(&loc)
                    .map_err(|_| "Invalid URL".to_string())?;
                current = assert_https(next.as_str())?;
            }
            HopOutcome::Ok {
                bytes,
                content_type,
            } => {
                return Ok(FetchResult {
                    bytes,
                    content_type,
                    final_url: current.to_string(),
                });
            }
        }
    }
    Err("Too many redirects".into())
}

// ---- Bounded VSIX zip extraction

/// Reject zip entry names that could escape the archive root (matching TS `isUnsafeEntryName`,
/// plus NUL bytes and Windows drive prefixes).
pub(crate) fn is_unsafe_entry_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') || name.contains("..") {
        return true;
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return true;
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    false
}

/// Normalize a `package.json`-relative theme path to an `extension/`-rooted zip entry name.
fn resolve_theme_entry_name(theme_path: &str) -> Option<String> {
    let normalized = theme_path.replace('\\', "/");
    let stripped = normalized.strip_prefix("./").unwrap_or(&normalized);
    if is_unsafe_entry_name(stripped) {
        return None;
    }
    let full = if stripped.starts_with("extension/") {
        stripped.to_owned()
    } else {
        format!("extension/{stripped}")
    };
    if full.split('/').any(|seg| seg == "..") {
        return None;
    }
    Some(full)
}

enum EntryReadError {
    TotalBudgetExceeded,
    EntryFailed(String),
}

/// Stream-read and JSON-parse one zip entry while enforcing both the single-entry actual
/// decompressed byte cap (`MAX_ENTRY_BYTES`) and the cumulative actual decompressed byte budget
/// (`MAX_TOTAL_UNCOMPRESSED`), never trusting the zip header's self-declared size.
fn read_json_capped(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    idx: usize,
    total_actual_read: &mut u64,
) -> Result<Value, EntryReadError> {
    let mut entry = archive
        .by_index(idx)
        .map_err(|e| EntryReadError::EntryFailed(format!("Failed to read archive entry: {e}")))?;
    if entry.is_dir() || entry.is_symlink() {
        return Err(EntryReadError::EntryFailed("Archive entry is not a regular file".into()));
    }

    let mut out = Vec::new();
    let mut limited = (&mut entry).take(MAX_ENTRY_BYTES as u64 + 1);
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = limited
            .read(&mut chunk)
            .map_err(|e| EntryReadError::EntryFailed(format!("Failed to decompress entry: {e}")))?;
        if n == 0 {
            break;
        }
        *total_actual_read = total_actual_read.saturating_add(n as u64);
        if *total_actual_read > MAX_TOTAL_UNCOMPRESSED {
            return Err(EntryReadError::TotalBudgetExceeded);
        }
        out.extend_from_slice(&chunk[..n]);
        if out.len() > MAX_ENTRY_BYTES {
            return Err(EntryReadError::EntryFailed(
                "Archive entry too large when decompressed".into(),
            ));
        }
    }

    let json_bytes = out.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&out);
    let text = String::from_utf8_lossy(json_bytes);
    serde_json::from_str::<Value>(&text)
        .map_err(|_| EntryReadError::EntryFailed("Invalid JSON".into()))
}

/// Extract theme JSON documents referenced by `extension/package.json`'s `contributes.themes`
/// from a `.vsix` archive, enforcing entry count, path traversal, symlink, declared total size,
/// per-entry actual decompressed size, and cumulative actual decompressed size bounds.
pub(crate) fn extract_vsix_themes(bytes: &[u8]) -> Result<Vec<ExtractedTheme>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("Invalid VSIX archive: {e}"))?;

    if archive.len() > MAX_ENTRIES {
        return Err("Archive has too many entries".into());
    }

    let mut total_declared: u64 = 0;
    let mut index_by_name: HashMap<String, usize> = HashMap::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|e| format!("Invalid VSIX archive: {e}"))?;
        let name = entry
            .name()
            .map_err(|e| format!("Invalid VSIX archive: {e}"))?
            .into_owned();
        if is_unsafe_entry_name(&name) {
            return Err(format!("Unsafe entry path: {name}"));
        }
        if entry.is_symlink() {
            return Err(format!("Unsafe symlink entry: {name}"));
        }
        total_declared = total_declared.saturating_add(entry.size());
        if total_declared > MAX_TOTAL_UNCOMPRESSED {
            return Err("Archive too large when decompressed".into());
        }
        index_by_name.insert(name, i);
    }

    let Some(&pkg_idx) = index_by_name.get("extension/package.json") else {
        return Err("Not a valid extension: missing extension/package.json".into());
    };

    let mut total_actual_read: u64 = 0;
    let pkg = match read_json_capped(&mut archive, pkg_idx, &mut total_actual_read) {
        Ok(v) => v,
        Err(EntryReadError::TotalBudgetExceeded) => {
            return Err("Archive too large when decompressed".into());
        }
        Err(EntryReadError::EntryFailed(msg)) => return Err(msg),
    };

    let contributed = pkg
        .get("contributes")
        .and_then(|c| c.get("themes"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| "Extension contributes no themes".to_string())?;

    let mut out = Vec::new();
    for item in contributed {
        let Some(path) = item.get("path").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(entry_name) = resolve_theme_entry_name(path) else {
            continue;
        };
        let Some(&idx) = index_by_name.get(&entry_name) else {
            continue;
        };
        match read_json_capped(&mut archive, idx, &mut total_actual_read) {
            Ok(json) => {
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("Imported Theme")
                    .to_owned();
                out.push(ExtractedTheme { label, json });
            }
            Err(EntryReadError::TotalBudgetExceeded) => {
                return Err("Archive too large when decompressed".into());
            }
            Err(EntryReadError::EntryFailed(_)) => {
                // Match TS: skip malformed or individually oversized theme files.
            }
        }
    }

    if out.is_empty() {
        return Err("No readable themes found in extension".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in entries {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    /// Forges the declared uncompressed size fields (local file header + central directory header)
    /// of every entry in a zip buffer so we can test real streaming decompression limits against
    /// zip bombs that lie about their declared size.
    fn forge_zip_declared_sizes(mut zip_bytes: Vec<u8>, fake_size: u32) -> Vec<u8> {
        let fake = fake_size.to_le_bytes();
        // Local file headers: signature PK\x03\x04, uncompressed size at offset +22..+26
        let mut i = 0;
        while i + 30 <= zip_bytes.len() {
            if &zip_bytes[i..i + 4] == b"PK\x03\x04" {
                zip_bytes[i + 22..i + 26].copy_from_slice(&fake);
                i += 30;
            } else if &zip_bytes[i..i + 4] == b"PK\x01\x02" && i + 46 <= zip_bytes.len() {
                // Central directory header: uncompressed size at offset +24..+28
                zip_bytes[i + 24..i + 28].copy_from_slice(&fake);
                i += 46;
            } else {
                i += 1;
            }
        }
        zip_bytes
    }

    #[test]
    fn ssrf_ip_classifier_blocks_private_loopback_cgnat_multicast_and_v4_mapped_v6() {
        for blocked in [
            "10.0.0.1",
            "127.0.0.1",
            "127.255.255.254",
            "0.0.0.0",
            "0.1.2.3",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "febf::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:192.168.0.1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_blocked_ip(ip), "expected blocked: {blocked}");
        }

        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "198.51.100.10",
            "2606:2800:220:1:248:1893:25c8:1946",
            "::ffff:198.51.100.10",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(!is_blocked_ip(ip), "expected allowed: {allowed}");
        }
    }

    #[test]
    fn assert_https_and_vsix_detection_and_header_parser() {
        assert_eq!(assert_https("not a url").unwrap_err(), "Invalid URL");
        assert_eq!(
            assert_https("http://example.com/a.json").unwrap_err(),
            "Only https:// URLs are allowed"
        );
        assert_eq!(
            assert_https("ftp://example.com/a.json").unwrap_err(),
            "Only https:// URLs are allowed"
        );
        assert_eq!(
            assert_https("https://example.com/a\r\nInjected: 1").unwrap_err(),
            "Invalid URL"
        );
        assert!(assert_https("https://themes.example.test/a.json").is_ok());

        assert!(looks_like_vsix("https://x.test/pack.vsix", "text/plain"));
        assert!(looks_like_vsix("https://x.test/pack.VSIX?dl=1", ""));
        assert!(looks_like_vsix("https://x.test/vspackage", ""));
        assert!(looks_like_vsix("https://x.test/download", "application/zip"));
        assert!(looks_like_vsix("https://x.test/download", "application/octet-stream"));
        assert!(!looks_like_vsix("https://x.test/theme.json", "application/json; charset=utf-8"));

        let h1 = parse_header_block(
            b"HTTP/1.1 302 Found\r\nLocation: /next.json\r\nContent-Type: text/plain\r\nContent-Length: 12",
        )
        .unwrap();
        assert_eq!(h1.status, 302);
        assert_eq!(h1.location.as_deref(), Some("/next.json"));
        assert_eq!(h1.content_type, "text/plain");
        assert_eq!(h1.content_length, Some(12));

        let h2 = parse_header_block(b"HTTP/2 200 \r\ncontent-type: application/zip").unwrap();
        assert_eq!(h2.status, 200);
        assert_eq!(h2.content_type, "application/zip");
    }

    #[test]
    fn vsix_extracts_multiple_themes_and_handles_bom_and_relative_paths() {
        let pkg = br#"{
            "contributes": {
                "themes": [
                    { "label": "Night", "path": "./themes/night.json" },
                    { "label": "Day", "path": "themes\\day.json" },
                    { "label": "Broken", "path": "./themes/broken.json" }
                ]
            }
        }"#;
        let mut bom_theme = b"\xef\xbb\xbf".to_vec();
        bom_theme.extend_from_slice(br##"{"type":"dark","colors":{"editor.background":"#111111"}}"##);
        let day = br##"{"type":"light","colors":{"editor.background":"#fafafa"}}"##;

        let data = build_zip(&[
            ("extension/package.json", pkg),
            ("extension/themes/night.json", &bom_theme),
            ("extension/themes/day.json", day),
            ("extension/themes/broken.json", b"{not json"),
        ]);
        let extracted = extract_vsix_themes(&data).unwrap();
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0].label, "Night");
        assert_eq!(extracted[0].json["type"], "dark");
        assert_eq!(extracted[1].label, "Day");
        assert_eq!(extracted[1].json["type"], "light");
    }

    #[test]
    fn vsix_refuses_path_traversal_and_symlinks() {
        for bad_name in [
            "../evil.json",
            "extension/../../etc/passwd",
            "/abs/evil.json",
            r"\win\abs.json",
            r"C:\evil.json",
            "C:/evil.json",
            "C:rel.json",
        ] {
            assert!(is_unsafe_entry_name(bad_name), "expected unsafe: {bad_name}");
            let data = build_zip(&[
                ("extension/package.json", br#"{"contributes":{"themes":[]}}"#),
                (bad_name, b"{}"),
            ]);
            let err = extract_vsix_themes(&data).unwrap_err();
            assert!(
                err.starts_with("Unsafe entry path:"),
                "bad_name={bad_name} got err={err}"
            );
        }

        // Contributes path traversal is ignored, yielding no readable themes.
        let pkg_trav = br#"{"contributes":{"themes":[{"label":"Esc","path":"../../outside.json"}]}}"#;
        let data_trav = build_zip(&[("extension/package.json", pkg_trav)]);
        assert_eq!(
            extract_vsix_themes(&data_trav).unwrap_err(),
            "No readable themes found in extension"
        );

        // Unix symlink entry in archive is refused before decompression.
        let mut symlink_cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut symlink_cursor);
            let opts = SimpleFileOptions::default();
            writer.start_file("extension/package.json", opts).unwrap();
            writer
                .write_all(br#"{"contributes":{"themes":[{"label":"A","path":"./t.json"}]}}"#)
                .unwrap();
            writer
                .add_symlink("extension/t.json", "/etc/passwd", opts)
                .unwrap();
            writer.finish().unwrap();
        }
        let err = extract_vsix_themes(&symlink_cursor.into_inner()).unwrap_err();
        assert_eq!(err, "Unsafe symlink entry: extension/t.json");
    }

    #[test]
    fn vsix_refuses_entry_flood_and_declared_forged_and_cumulative_zip_bombs() {
        // 1. Entry count flood (> 500 entries)
        let names: Vec<String> = (0..501).map(|i| format!("extension/f{i}.txt")).collect();
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        let flood = build_zip(&entries);
        assert_eq!(
            extract_vsix_themes(&flood).unwrap_err(),
            "Archive has too many entries"
        );

        // 2. Declared total uncompressed size bomb (> 50 MiB across highly-compressible entries)
        let big_zeros = vec![b' '; 6 * 1024 * 1024]; // compresses to ~6 KiB each
        let mut bomb_entries: Vec<(String, &[u8])> = vec![(
            "extension/package.json".into(),
            br#"{"contributes":{"themes":[{"label":"A","path":"./a.json"}]}}"#.as_slice(),
        )];
        for i in 0..9 {
            bomb_entries.push((format!("extension/pad{i}.txt"), &big_zeros));
        }
        let bomb_refs: Vec<(&str, &[u8])> = bomb_entries
            .iter()
            .map(|(n, d)| (n.as_str(), *d))
            .collect();
        let declared_bomb = build_zip(&bomb_refs);
        assert_eq!(
            extract_vsix_themes(&declared_bomb).unwrap_err(),
            "Archive too large when decompressed"
        );

        // 3. Single-entry > 5 MiB cap on `extension/package.json` (total archive < 50 MiB)
        let mut huge_pkg = Vec::with_capacity(MAX_ENTRY_BYTES + 256);
        huge_pkg.extend_from_slice(br#"{"pad":""#);
        huge_pkg.resize(MAX_ENTRY_BYTES + 128, b'a');
        huge_pkg.extend_from_slice(br#""}"#);
        let honest_huge = build_zip(&[("extension/package.json", &huge_pkg)]);
        assert_eq!(
            extract_vsix_themes(&honest_huge).unwrap_err(),
            "Archive entry too large when decompressed"
        );

        // 4. Forged-header zip bomb (declared 16 bytes, actual > 5 MiB) aborts immediately during streaming.
        let forged_pkg = forge_zip_declared_sizes(honest_huge, 16);
        let forged_err = extract_vsix_themes(&forged_pkg).unwrap_err();
        assert!(
            forged_err.contains("larger than its declared uncompressed size")
                || forged_err == "Archive entry too large when decompressed",
            "unexpected forged-header error: {forged_err}"
        );

        // 5. Cumulative actual-decompressed-bytes bomb via repeated theme references:
        //    single honest 4.85 MiB theme referenced 11 times (> 50 MiB actual read, < 5 MiB declared).
        let mut theme_payload = Vec::with_capacity(4_900_000);
        theme_payload.extend_from_slice(br#"{"type":"dark","pad":""#);
        theme_payload.resize(4_850_000, b'a');
        theme_payload.extend_from_slice(br#""}"#);
        let theme_defs: Vec<Value> = (0..11)
            .map(|i| serde_json::json!({"label": format!("T{i}"), "path": "./shared.json"}))
            .collect();
        let pkg_bytes =
            serde_json::to_vec(&serde_json::json!({"contributes": {"themes": theme_defs}}))
                .unwrap();
        let repeated_bomb = build_zip(&[
            ("extension/package.json", &pkg_bytes),
            ("extension/shared.json", &theme_payload),
        ]);
        assert_eq!(
            extract_vsix_themes(&repeated_bomb).unwrap_err(),
            "Archive too large when decompressed"
        );
    }
}
