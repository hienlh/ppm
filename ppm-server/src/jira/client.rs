//! Jira Cloud REST API v3 client over `curl --config -` (Basic auth stays on stdin, never argv).
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub const DEFAULT_FIELDS: &str = "summary,status,priority,assignee,description,updated,created";

#[derive(Clone, Debug)]
pub struct JiraCredentials {
    pub base_url: String,
    pub email: String,
    pub token: String,
}

#[derive(Clone, Debug)]
pub struct JiraApiError {
    pub message: String,
    pub status: u16,
    #[allow(dead_code)]
    pub retry_after: Option<u64>,
}

impl std::fmt::Display for JiraApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Clone, Debug, Default)]
pub struct JiraRateLimitState {
    pub remaining: Option<i64>,
    pub limit: Option<i64>,
    pub backing_off: bool,
    pub paused_until_ms: Option<i64>,
}

#[derive(Clone, Default)]
pub struct RateLimitStore {
    inner: Arc<Mutex<HashMap<String, JiraRateLimitState>>>,
}

impl RateLimitStore {
    pub fn get(&self, base_url: &str) -> JiraRateLimitState {
        self.inner
            .lock()
            .unwrap()
            .get(base_url)
            .cloned()
            .unwrap_or_default()
    }

    pub fn update_from_headers(&self, base_url: &str, headers: &[(String, String)]) {
        let mut map = self.inner.lock().unwrap();
        let st = map.entry(base_url.to_string()).or_default();
        for (k, v) in headers {
            if k == "x-ratelimit-remaining" {
                if let Ok(n) = v.trim().parse::<i64>() {
                    st.remaining = Some(n);
                }
            } else if k == "x-ratelimit-limit" {
                if let Ok(n) = v.trim().parse::<i64>() {
                    st.limit = Some(n);
                }
            }
        }
        if let (Some(rem), Some(lim)) = (st.remaining, st.limit) {
            if lim > 0 {
                st.backing_off = (rem as f64) / (lim as f64) < 0.2;
            }
        }
    }

    pub fn mark_paused(&self, base_url: &str, retry_after_secs: u64) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut map = self.inner.lock().unwrap();
        let st = map.entry(base_url.to_string()).or_default();
        st.paused_until_ms = Some(now_ms + (retry_after_secs as i64) * 1000);
    }
}

fn curl_quote(s: &str) -> Result<String, JiraApiError> {
    if s.contains('\0') {
        return Err(JiraApiError {
            message: "Invalid null byte in request".into(),
            status: 0,
            retry_after: None,
        });
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

fn build_auth_header(creds: &JiraCredentials) -> String {
    let raw = format!("{}:{}", creds.email, creds.token);
    format!("Basic {}", STANDARD.encode(raw.as_bytes()))
}

async fn jira_fetch(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, JiraApiError> {
    let base = creds.base_url.trim_end_matches('/');
    let url = format!("{base}{path}");
    let auth = build_auth_header(creds);

    let mut cfg = format!(
        "request = {}\nurl = {}\nheader = {}\nheader = \"Content-Type: application/json\"\nheader = \"Accept: application/json\"\n",
        curl_quote(method)?,
        curl_quote(&url)?,
        curl_quote(&format!("Authorization: {auth}"))?,
    );

    let mut body_file = None;
    if let Some(b) = body {
        let serialized = serde_json::to_string(b).map_err(|e| JiraApiError {
            message: e.to_string(),
            status: 0,
            retry_after: None,
        })?;
        use std::io::Write;
        let mut f = tempfile::NamedTempFile::new().map_err(|e| JiraApiError {
            message: e.to_string(),
            status: 0,
            retry_after: None,
        })?;
        f.write_all(serialized.as_bytes()).map_err(|e| JiraApiError {
            message: e.to_string(),
            status: 0,
            retry_after: None,
        })?;
        cfg.push_str(&format!(
            "data-binary = {}\n",
            curl_quote(&format!("@{}", f.path().display()))?
        ));
        body_file = Some(f);
    }

    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--show-error",
            "--globoff",
            "--proto",
            "=http,https",
            "--max-time",
            "15",
            "--include",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| JiraApiError {
            message: format!("curl spawn failed: {e}"),
            status: 0,
            retry_after: None,
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cfg.as_bytes()).await;
    }

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let head = read_http_head(&mut reader).await;
    let (status, headers) = match head {
        Ok(v) => v,
        Err(msg) => {
            let mut err_text = String::new();
            let mut er = BufReader::new(stderr);
            let _ = er.read_to_string(&mut err_text).await;
            let _ = child.wait().await;
            drop(body_file);
            let detail = err_text.trim();
            return Err(JiraApiError {
                message: if detail.is_empty() { msg } else { detail.to_string() },
                status: 0,
                retry_after: None,
            });
        }
    };

    let mut resp_body = Vec::new();
    let _ = reader.read_to_end(&mut resp_body).await;
    let _ = child.wait().await;
    drop(body_file);

    rl.update_from_headers(&creds.base_url, &headers);

    if status == 429 {
        let retry_after = headers
            .iter()
            .find(|(k, _)| k == "retry-after")
            .and_then(|(_, v)| v.trim().parse::<u64>().ok())
            .unwrap_or(300);
        rl.mark_paused(&creds.base_url, retry_after);
        return Err(JiraApiError {
            message: "Rate limited by Jira".into(),
            status: 429,
            retry_after: Some(retry_after),
        });
    }

    if status == 204 {
        return Ok(Value::Null);
    }

    if !(200..300).contains(&status) {
        let text = String::from_utf8_lossy(&resp_body);
        let snippet: String = text.chars().take(200).collect();
        return Err(JiraApiError {
            message: format!("Jira API {status}: {snippet}"),
            status,
            retry_after: None,
        });
    }

    if resp_body.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&resp_body).map_err(|e| JiraApiError {
        message: format!("Invalid JSON from Jira: {e}"),
        status,
        retry_after: None,
    })
}

async fn read_http_head(
    reader: &mut BufReader<tokio::process::ChildStdout>,
) -> Result<(u16, Vec<(String, String)>), String> {
    loop {
        let mut status_line = String::new();
        let n = reader
            .read_line(&mut status_line)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("Empty response from Jira".into());
        }
        let parts: Vec<&str> = status_line.split_whitespace().collect();
        let status: u16 = parts
            .get(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "Malformed HTTP status line".to_string())?;
        let is_connect = status == 200
            && status_line
                .to_ascii_lowercase()
                .contains("connection established");
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            let m = reader
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?;
            if m == 0 {
                return Err("Incomplete HTTP headers".into());
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        if (100..200).contains(&status) || is_connect {
            continue;
        }
        return Ok((status, headers));
    }
}

pub fn escape_jql(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if (ch as u32) <= 0x1f {
            continue;
        }
        if matches!(
            ch,
            '\\' | '\'' | '"' | '{' | '}' | '(' | ')' | '[' | ']' | '+' | '-' | '&' | '|' | '!' | '~' | '*' | '?' | '^'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub async fn search_issues(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    jql: &str,
    fields: &str,
    max_results: u32,
    next_page_token: Option<&str>,
) -> Result<Value, JiraApiError> {
    let field_list: Vec<&str> = fields.split(',').collect();
    let mut body = json!({
        "jql": jql,
        "fields": field_list,
        "maxResults": max_results,
    });
    if let Some(tok) = next_page_token {
        body["nextPageToken"] = json!(tok);
    }
    jira_fetch(rl, creds, "POST", "/rest/api/3/search/jql", Some(&body)).await
}

pub async fn get_issue(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    issue_key: &str,
    fields: &str,
) -> Result<Value, JiraApiError> {
    jira_fetch(
        rl,
        creds,
        "GET",
        &format!("/rest/api/3/issue/{issue_key}?fields={fields}"),
        None,
    )
    .await
}

pub async fn update_issue(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    issue_key: &str,
    fields: &Value,
) -> Result<(), JiraApiError> {
    let body = json!({ "fields": fields });
    jira_fetch(
        rl,
        creds,
        "PUT",
        &format!("/rest/api/3/issue/{issue_key}"),
        Some(&body),
    )
    .await?;
    Ok(())
}

pub async fn get_transitions(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    issue_key: &str,
) -> Result<Value, JiraApiError> {
    let res = jira_fetch(
        rl,
        creds,
        "GET",
        &format!("/rest/api/3/issue/{issue_key}/transitions"),
        None,
    )
    .await?;
    Ok(res.get("transitions").cloned().unwrap_or_else(|| json!([])))
}

pub async fn transition_issue(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    issue_key: &str,
    transition_id: &str,
) -> Result<(), JiraApiError> {
    let body = json!({ "transition": { "id": transition_id } });
    jira_fetch(
        rl,
        creds,
        "POST",
        &format!("/rest/api/3/issue/{issue_key}/transitions"),
        Some(&body),
    )
    .await?;
    Ok(())
}

pub async fn test_connection(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
) -> Result<(), JiraApiError> {
    search_issues(rl, creds, "created >= -30d ORDER BY created DESC", "summary", 1, None).await?;
    Ok(())
}

pub async fn search_text(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    query: &str,
    max_results: u32,
) -> Result<Value, JiraApiError> {
    let jql = format!("text ~ \"{}\" ORDER BY updated DESC", escape_jql(query));
    search_issues(rl, creds, &jql, DEFAULT_FIELDS, max_results, None).await
}

pub async fn get_projects(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
) -> Result<Value, JiraApiError> {
    let res = jira_fetch(rl, creds, "GET", "/rest/api/3/project/search?maxResults=100", None).await?;
    let arr = res
        .get("values")
        .and_then(|v| v.as_array())
        .or_else(|| res.as_array())
        .cloned()
        .unwrap_or_default();
    let mapped: Vec<Value> = arr
        .into_iter()
        .map(|p| {
            json!({
                "key": p.get("key").cloned().unwrap_or(Value::Null),
                "name": p.get("name").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(Value::Array(mapped))
}

pub async fn get_field_options(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
    field_name: &str,
) -> Result<Value, JiraApiError> {
    match field_name {
        "issuetype" => jira_fetch(rl, creds, "GET", "/rest/api/3/issuetype", None).await,
        "priority" => jira_fetch(rl, creds, "GET", "/rest/api/3/priority", None).await,
        _ => {
            let list = jira_fetch(rl, creds, "GET", "/rest/api/3/status", None).await?;
            let mapped: Vec<Value> = list
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|s| {
                    json!({
                        "id": s.get("id").cloned().unwrap_or(Value::Null),
                        "name": s.get("name").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            Ok(Value::Array(mapped))
        }
    }
}

pub async fn get_assignable_users(
    rl: &RateLimitStore,
    creds: &JiraCredentials,
) -> Result<Value, JiraApiError> {
    let list = jira_fetch(rl, creds, "GET", "/rest/api/3/users/search?maxResults=100", None).await?;
    let mapped: Vec<Value> = list
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.get("accountType").and_then(|v| v.as_str()) == Some("atlassian"))
        .map(|u| {
            json!({
                "accountId": u.get("accountId").cloned().unwrap_or(Value::Null),
                "displayName": u.get("displayName").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(Value::Array(mapped))
}
