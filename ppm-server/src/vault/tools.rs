//! The AI's three vault MCP tools on `ppm-sessions`: `vault_list`, `vault_read`, `vault_propose`.
use super::broker::{CardOutcome, VaultRequestContext};
use super::crypto::{zero_bytes, LockedTier};
use super::service::{
    is_vault_item_kind, is_vault_tier, list_items_json, read_locked, read_public, status_json,
    VaultError,
};
use crate::api::Failure;
use crate::mcp_http::text_result;
use crate::{storage, Server};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};

pub const VAULT_LIST_TOOL: &str = "vault_list";
pub const VAULT_READ_TOOL: &str = "vault_read";
pub const VAULT_PROPOSE_TOOL: &str = "vault_propose";
pub const VAULT_TOOLS: [&str; 3] = [VAULT_LIST_TOOL, VAULT_READ_TOOL, VAULT_PROPOSE_TOOL];

const MAX_PURPOSE: usize = 300;
const MAX_ITEMS_PER_READ: usize = 20;
const ADVICE: &str = "These came from the user's vault. Use them only for the purpose you gave; do not repeat them back unless the user needs to see them; never write them to the notebook, a file, a report or another chat.";

pub fn is_vault_tool(name: &str) -> bool {
    VAULT_TOOLS.contains(&name)
}

/// Whether a vault tool is enabled for a given chat:
/// - PPM Assistant (`__assistant__`) always has the vault tools.
/// - Extension-bound chats never get them.
/// - Ordinary chats get them only when explicitly turned on (`ai.ppm_tools[tool] === true`).
pub fn tool_enabled(ai: &Value, tool: &str, is_assistant: bool, bound_to_extension: bool) -> bool {
    if !is_vault_tool(tool) {
        return false;
    }
    if is_assistant {
        return true;
    }
    if bound_to_extension {
        return false;
    }
    ai["ppm_tools"][tool].as_bool() == Some(true)
}

pub fn any_enabled(ai: &Value, is_assistant: bool, bound_to_extension: bool) -> bool {
    VAULT_TOOLS
        .iter()
        .any(|t| tool_enabled(ai, t, is_assistant, bound_to_extension))
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "ni_number" => "NI number",
        "address" => "Address",
        "passport" => "Passport",
        _ => "Other",
    }
}

pub fn value_block(text: &str) -> String {
    if !text.contains(['\r', '\n']) {
        return text.to_string();
    }
    let mut longest = 0usize;
    let mut run = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            run += 1;
            if run > longest {
                longest = run;
            }
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    let lines = text.replace("\r\n", "\n").replace('\r', "\n").split('\n').count();
    format!("({lines} lines, exactly as between the fences)\n{fence}\n{text}\n{fence}")
}

fn values_text(tier: &str, items: &[Value]) -> String {
    let lines: Vec<String> = items
        .iter()
        .map(|i| {
            let name = i["name"].as_str().unwrap_or("");
            let kind = kind_label(i["kind"].as_str().unwrap_or("other"));
            let val = value_block(i["value"].as_str().unwrap_or(""));
            if let Some(note) = i.get("note").and_then(|n| n.as_str()).filter(|s| !s.is_empty()) {
                format!("- {name} ({kind}): {val}\n  note: {}", value_block(note))
            } else {
                format!("- {name} ({kind}): {val}")
            }
        })
        .collect();
    let header = if tier == "public" {
        "Public vault items:".to_string()
    } else {
        format!("Vault items ({tier} tier). {ADVICE}")
    };
    format!("{header}\n{}", lines.join("\n"))
}

fn open_db(s: &Server) -> Result<storage::Db, VaultError> {
    storage::open_known(&s.home, Some(s.db_id)).map_err(|_| {
        VaultError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The vault could not complete this.",
        )
    })
}

fn truncate_utf16(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let u = ch.len_utf16();
        if units + u > max_units {
            break;
        }
        units += u;
        out.push(ch);
    }
    out
}

fn request_context(s: &Server, db: &Connection, project: &str, session: &str) -> VaultRequestContext {
    let origin = s
        .chats
        .turn_origin(project, session)
        .map(|o| match o {
            crate::assistant::full_mode::TurnOrigin::Ws => "ws",
            crate::assistant::full_mode::TurnOrigin::Telegram => "telegram",
            crate::assistant::full_mode::TurnOrigin::PpmUi | crate::assistant::full_mode::TurnOrigin::Unattended => "ppm_ui",
            crate::assistant::full_mode::TurnOrigin::Watch => "watch",
            crate::assistant::full_mode::TurnOrigin::Session => "session",
            crate::assistant::full_mode::TurnOrigin::Extension => "extension",
            // A group, schedule or proxy turn: PPM's own, as a scheduler message was before it had an origin of its own.
            crate::assistant::full_mode::TurnOrigin::Internal => "ppm_ui",
        })
        .map(str::to_string);
    let title: Option<String> = db
        .query_row(
            "SELECT coalesce(t.title, s.title) FROM chat_sessions s LEFT JOIN session_titles t ON t.session_id = s.id WHERE s.id = ?1",
            [session],
            |r| r.get(0),
        )
        .ok();
    VaultRequestContext {
        origin,
        session_title: title,
        assistant: project == "__assistant__",
    }
}

pub async fn call(
    s: Server,
    project: String,
    session: String,
    tool: &str,
    raw_args: Value,
) -> Result<Value, Failure> {
    let args = raw_args
        .as_object()
        .cloned()
        .unwrap_or_default();

    match tool {
        VAULT_LIST_TOOL => {
            let s2 = s.clone();
            let out = tokio::task::spawn_blocking(move || -> Result<String, VaultError> {
                let db = open_db(&s2)?;
                let st = status_json(&db, |_| 0, vec![])?;
                let raw_items = list_items_json(&db, None)?;
                let items: Vec<Value> = raw_items
                    .into_iter()
                    .map(|i| {
                        let ts = i["updatedAt"].as_i64().unwrap_or(0);
                        let iso = DateTime::<Utc>::from_timestamp_millis(ts)
                            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                            .unwrap_or_default();
                        let mut obj = json!({
                            "id": i["id"],
                            "tier": i["tier"],
                            "name": i["name"],
                            "kind": i["kind"],
                            "updatedAt": iso,
                        });
                        if let Some(atts) = i.get("attachments").and_then(|a| a.as_array()) {
                            if !atts.is_empty() {
                                let files: Vec<Value> = atts
                                    .iter()
                                    .map(|f| {
                                        json!({
                                            "label": f["label"],
                                            "type": f["type"],
                                            "size": f["size"],
                                        })
                                    })
                                    .collect();
                                obj["files"] = json!(files);
                            }
                        }
                        obj
                    })
                    .collect();
                let payload = json!({
                    "tiers": {
                        "public": true,
                        "secure": st["tiers"]["secure"]["enabled"],
                        "sealed": st["tiers"]["sealed"]["enabled"],
                    },
                    "items": items,
                });
                Ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
            })
            .await
            .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            match out {
                Ok(text) => Ok(text_result(&text, false)),
                Err(e) => Ok(text_result(&format!("The vault could not do that: {}", e.message), true)),
            }
        }
        VAULT_READ_TOOL => call_read(s, project, session, args).await,
        VAULT_PROPOSE_TOOL => call_propose(s, project, session, args).await,
        _ => Ok(text_result(&format!("Unknown tool: {tool}"), true)),
    }
}

fn hold_locked_items(s: &Server, session: &str, items: &[Value]) {
    let pairs: Vec<(String, String)> = items
        .iter()
        .filter_map(|i| {
            let name = i["name"].as_str()?;
            let value = i["value"].as_str()?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect();
    if !pairs.is_empty() {
        s.vault.scrubber.hold(session, &pairs);
        s.vault.redactor.note(session, &pairs);
    }
}

async fn call_read(
    s: Server,
    project: String,
    session: String,
    args: serde_json::Map<String, Value>,
) -> Result<Value, Failure> {
    let purpose = args
        .get("purpose")
        .and_then(|v| v.as_str())
        .map(|s| truncate_utf16(s.trim(), MAX_PURPOSE))
        .unwrap_or_default();
    if purpose.is_empty() {
        return Ok(text_result(
            "Say why you need these items in `purpose`; the user sees it.",
            true,
        ));
    }
    let Some(refs) = args.get("items").and_then(|v| v.as_array()) else {
        return Ok(text_result(
            "`items` must list at least one item id from vault_list.",
            true,
        ));
    };
    if refs.is_empty() {
        return Ok(text_result(
            "`items` must list at least one item id from vault_list.",
            true,
        ));
    }
    if refs.len() > MAX_ITEMS_PER_READ {
        return Ok(text_result(
            &format!("At most {MAX_ITEMS_PER_READ} items per call."),
            true,
        ));
    }
    let mut ref_strs = Vec::with_capacity(refs.len());
    for r in refs {
        let Some(sr) = r.as_str() else {
            return Ok(text_result("Every item must be an id or a name.", true));
        };
        ref_strs.push(sr.to_string());
    }

    let s2 = s.clone();
    let proj2 = project.clone();
    let sess2 = session.clone();
    let prep = tokio::task::spawn_blocking(move || -> Result<Result<(String, Vec<String>, VaultRequestContext), String>, VaultError> {
        let db = open_db(&s2)?;
        let all = list_items_json(&db, None)?;
        let mut resolved: Vec<Value> = Vec::new();
        for r in &ref_strs {
            let by_id = all.iter().find(|i| i["id"].as_str() == Some(r.as_str()));
            let item = if let Some(found) = by_id {
                found
            } else {
                let needle = r.trim().to_lowercase();
                let matches: Vec<&Value> = all
                    .iter()
                    .filter(|i| i["name"].as_str().unwrap_or("").to_lowercase() == needle)
                    .collect();
                if matches.len() > 1 {
                    return Ok(Err(format!(
                        "More than one item is named \"{r}\"; use its id from vault_list."
                    )));
                }
                match matches.first() {
                    Some(m) => *m,
                    None => {
                        return Ok(Err(format!(
                            "No vault item \"{r}\". Call vault_list to see what exists."
                        )));
                    }
                }
            };
            let id = item["id"].as_str().unwrap_or("");
            if !resolved.iter().any(|x| x["id"].as_str() == Some(id)) {
                resolved.push(item.clone());
            }
        }
        let first_tier = resolved[0]["tier"].as_str().unwrap_or("public").to_string();
        if resolved
            .iter()
            .any(|i| i["tier"].as_str() != Some(first_tier.as_str()))
        {
            return Ok(Err(
                "Read one tier per call: split public, secure and sealed items into separate calls."
                    .into(),
            ));
        }
        let ids: Vec<String> = resolved
            .iter()
            .filter_map(|i| i["id"].as_str().map(str::to_string))
            .collect();
        let ctx = request_context(&s2, &db, &proj2, &sess2);
        Ok(Ok((first_tier, ids, ctx)))
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let (tier, ids, ctx) = match prep {
        Ok(Ok(v)) => v,
        Ok(Err(msg)) => return Ok(text_result(&msg, true)),
        Err(e) => {
            return Ok(text_result(
                &format!("The vault could not do that: {}", e.message),
                true,
            ))
        }
    };

    if tier == "public" {
        let s3 = s.clone();
        let out = tokio::task::spawn_blocking(move || -> Result<String, VaultError> {
            let db = open_db(&s3)?;
            let mut items = Vec::with_capacity(ids.len());
            for id in &ids {
                items.push(read_public(&db, id)?);
            }
            Ok(values_text("public", &items))
        })
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return match out {
            Ok(text) => Ok(text_result(&text, false)),
            Err(e) => Ok(text_result(
                &format!("The vault could not do that: {}", e.message),
                true,
            )),
        };
    }

    if tier == "secure" {
        if ctx.origin.as_deref() == Some("ws") {
            if let Some(mut key) = s.vault.grants.key_for(LockedTier::Secure, &session, Some(&ids)) {
                let s3 = s.clone();
                let ids2 = ids.clone();
                let out = tokio::task::spawn_blocking(move || -> Result<(String, Vec<Value>), VaultError> {
                    let db = open_db(&s3)?;
                    let mut items = Vec::with_capacity(ids2.len());
                    for id in &ids2 {
                        items.push(read_locked(&db, LockedTier::Secure, id, &key)?);
                    }
                    zero_bytes(&mut key);
                    let text = values_text("secure", &items);
                    Ok((text, items))
                })
                .await
                .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                return match out {
                    Ok((text, items)) => {
                        hold_locked_items(&s, &session, &items);
                        Ok(text_result(&text, false))
                    }
                    Err(e) => Ok(text_result(
                        &format!("The vault could not do that: {}", e.message),
                        true,
                    )),
                };
            }
        }
        let outcome = s
            .vault
            .broker
            .request_secure(&s, &project, &session, ids, purpose, ctx)
            .await;
        return Ok(render_read_outcome(&s, &session, outcome));
    }

    if ids.len() != 1 {
        return Ok(text_result(
            "A sealed item is read one at a time: call vault_read with exactly one sealed item.",
            true,
        ));
    }
    let outcome = s
        .vault
        .broker
        .request_sealed(&s, &project, &session, ids[0].clone(), purpose, ctx)
        .await;
    Ok(render_read_outcome(&s, &session, outcome))
}

fn render_read_outcome(s: &Server, session: &str, outcome: CardOutcome) -> Value {
    match outcome {
        CardOutcome::ReadItems { tier, items } => {
            hold_locked_items(s, session, &items);
            text_result(&values_text(tier.as_str(), &items), false)
        }
        CardOutcome::ShownToUser { name, .. } => text_result(
            &format!(
                "The user unlocked \"{name}\" and it was shown to them only, not to you. Ask them to type what you need, if anything."
            ),
            false,
        ),
        CardOutcome::Saved(_) => text_result("Unexpected vault card outcome.", true),
        CardOutcome::Declined(msg)
        | CardOutcome::Cancelled(msg)
        | CardOutcome::Withdrawn(msg)
        | CardOutcome::Refused(msg)
        | CardOutcome::TimedOut(msg) => text_result(&msg, true),
    }
}

async fn call_propose(
    s: Server,
    project: String,
    session: String,
    args: serde_json::Map<String, Value>,
) -> Result<Value, Failure> {
    let name = args
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .unwrap_or("");
    if name.is_empty() {
        return Ok(text_result("`name` is required.", true));
    }
    let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    if !is_vault_item_kind(kind) {
        return Ok(text_result(
            "`kind` must be ni_number, address, passport or other.",
            true,
        ));
    }
    let tier = match args.get("tier") {
        None => "secure",
        Some(v) => v.as_str().unwrap_or(""),
    };
    if !is_vault_tier(tier) {
        return Ok(text_result(
            "`tier` must be public, secure or sealed.",
            true,
        ));
    }
    let value = args
        .get("value")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(|s| s.to_string());

    let s2 = s.clone();
    let proj2 = project.clone();
    let sess2 = session.clone();
    let ctx = tokio::task::spawn_blocking(move || -> Result<VaultRequestContext, VaultError> {
        let db = open_db(&s2)?;
        Ok(request_context(&s2, &db, &proj2, &sess2))
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| Failure(e.status, e.message))?;

    let outcome = s
        .vault
        .broker
        .request_propose(
            &s,
            &project,
            &session,
            truncate_utf16(name, 120),
            kind.to_string(),
            tier.to_string(),
            value,
            ctx,
        )
        .await;

    match outcome {
        CardOutcome::Saved(saved) => Ok(text_result(
            &format!(
                "The user saved \"{}\" to the {} tier of the vault (id {}).",
                saved["name"].as_str().unwrap_or(""),
                saved["tier"].as_str().unwrap_or(""),
                saved["id"].as_str().unwrap_or("")
            ),
            false,
        )),
        CardOutcome::Declined(msg)
        | CardOutcome::Cancelled(msg)
        | CardOutcome::Withdrawn(msg)
        | CardOutcome::Refused(msg)
        | CardOutcome::TimedOut(msg) => Ok(text_result(&msg, true)),
        _ => Ok(text_result("Unexpected vault card outcome.", true)),
    }
}
