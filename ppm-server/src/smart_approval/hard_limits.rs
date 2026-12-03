//! Hard-limit checks across shell, edit, and MCP/built-in tools plus project production markers.
//! Exact port of `src/services/smart-approval/hard-limits.ts` (TS `76b70b9d1`).

use super::{
    hard_limit_shell::{
        shell_hard_limits, MESSAGE_HOSTS, PPM_PERMISSION_ROUTES, SQL_DESTRUCTIVE,
    },
    pr_discussion::is_pr_discussion_tool,
    smart_call::{call_text, is_ppm_server, mcp_parts, SmartCall},
    types::{is_secret_path, HardLimitCategory, HardLimitHit},
};
use regex::Regex;
use serde_json::{Map, Value};
use std::{collections::HashSet, sync::LazyLock};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProductionMarkers {
    pub keywords: Vec<String>,
    pub hosts: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct HardLimitContext<'a> {
    pub project_root: Option<&'a str>,
    pub cwd: Option<&'a str>,
    pub production: Option<&'a ProductionMarkers>,
}

static MESSAGE_SERVICE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)slack|telegram|discord|gmail|mail|outlook|email|whatsapp|teams|twilio|sms|zalo|messenger|intercom|zendesk|linear|jira|github|gitlab|notion|confluence|calendar").unwrap()
});
static MESSAGE_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)send|post|reply|comment|message|chat_post|forward|invite|notify|publish|share|create_issue|add_comment").unwrap()
});
static DESTRUCTIVE_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)delete|drop|destroy|purge|truncate|wipe|remove_branch|delete_branch|delete_repo").unwrap()
});
static MONEY_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)pay|purchase|buy|checkout|charge|invoice|refund|payout|transfer_funds|subscribe|place_order|create_order").unwrap()
});
static SECRET_VERB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)secret|password|credential|api_key|token").unwrap());
static READ_VERB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)get|read|reveal|show|list|fetch").unwrap());

/// Whether `text` names one of the project's production hosts (substring, case-insensitive)
/// or keywords (bounded by non-`[A-Za-z0-9]`, case-insensitive).
pub(crate) fn names_production(text: &str, markers: Option<&ProductionMarkers>) -> Option<String> {
    let markers = markers?;
    let lower_text = text.to_lowercase();
    for host in &markers.hosts {
        let h = crate::basic::appearance::js_trim(host);
        if !h.is_empty() && lower_text.contains(&h.to_lowercase()) {
            return Some(h.to_owned());
        }
    }
    for word in &markers.keywords {
        let w = crate::basic::appearance::js_trim(word);
        if w.is_empty() {
            continue;
        }
        if names_keyword(text, w) {
            return Some(w.to_owned());
        }
    }
    None
}

/// TS `new RegExp("(^|[^A-Za-z0-9])" + escapeRe(w) + "($|[^A-Za-z0-9])", "i")`, which has no
/// `u` flag: it compares UTF-16 units by ECMAScript's non-Unicode `Canonicalize`, so the Kelvin
/// sign never equals `k` and only ASCII letters and digits are inside `[A-Za-z0-9]`.
fn names_keyword(text: &str, word: &str) -> bool {
    let t: Vec<u16> = text.encode_utf16().collect();
    let w: Vec<u16> = word.encode_utf16().map(js_canonicalize).collect();
    let bounded = |u: Option<&u16>| u.is_none_or(|&u| !(u < 128 && (u as u8).is_ascii_alphanumeric()));
    if w.len() > t.len() {
        return false;
    }
    (0..=t.len() - w.len()).any(|i| {
        bounded(i.checked_sub(1).and_then(|j| t.get(j)))
            && bounded(t.get(i + w.len()))
            && t[i..i + w.len()].iter().zip(&w).all(|(&u, &c)| js_canonicalize(u) == c)
    })
}

/// ECMAScript `Canonicalize(rer, ch)` for a pattern without the `u` flag (ECMA-262 §22.2.2.7.3).
fn js_canonicalize(unit: u16) -> u16 {
    let Some(ch) = char::from_u32(u32::from(unit)) else { return unit };
    let mut upper = ch.to_uppercase();
    let (Some(first), None) = (upper.next(), upper.next()) else { return unit };
    let mut buf = [0u16; 2];
    let encoded = first.encode_utf16(&mut buf);
    if encoded.len() != 1 || (unit >= 128 && encoded[0] < 128) {
        return unit;
    }
    encoded[0]
}

fn tool_hard_limits(tool: &str, input: &Map<String, Value>) -> Vec<HardLimitHit> {
    let mut hits = Vec::new();
    let mcp = mcp_parts(tool);
    if let Some((ref server, ref name)) = mcp {
        if !is_ppm_server(Some(server)) {
            if (MESSAGE_SERVICE.is_match(server) || MESSAGE_SERVICE.is_match(name))
                && MESSAGE_VERB.is_match(name)
                && !name.to_ascii_lowercase().contains("draft")
                && !is_pr_discussion_tool(tool)
            {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Message,
                    reason: format!("{server} {name} sends to other people"),
                });
            }
            if DESTRUCTIVE_VERB.is_match(name) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Destructive,
                    reason: format!("{name} deletes data"),
                });
            }
            if MONEY_VERB.is_match(name) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Money,
                    reason: format!("{name} spends money"),
                });
            }
            if SECRET_VERB.is_match(name) && READ_VERB.is_match(name) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Secrets,
                    reason: format!("{name} reads secrets"),
                });
            }
            let text = Value::Object(input.clone()).to_string();
            if SQL_DESTRUCTIVE.is_match(&text) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Destructive,
                    reason: "it runs SQL that drops or deletes".into(),
                });
            }
            if MESSAGE_HOSTS.is_match(&text) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Message,
                    reason: "it calls a messaging service".into(),
                });
            }
            if PPM_PERMISSION_ROUTES.is_match(&text) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Permissions,
                    reason: "it calls PPM's own approval or permission settings".into(),
                });
            }
        }
    }
    // Read, Grep, Glob and friends pointed at a credential file.
    if !is_ppm_server(mcp.as_ref().map(|(s, _)| s.as_str())) {
        let paths_hit = ["file_path", "path", "pattern", "glob", "notebook_path"]
            .iter()
            .filter_map(|k| input.get(*k).and_then(Value::as_str))
            .any(|p| is_secret_path(&format!(" {p} ")));
        if paths_hit {
            hits.push(HardLimitHit {
                category: HardLimitCategory::Secrets,
                reason: "it reads a file that holds secrets".into(),
            });
        }
    }
    hits
}

/// Every hard limit the call hits, one per category, in a stable order.
pub(crate) fn hard_limits_of(call: &SmartCall, ctx: &HardLimitContext<'_>) -> Vec<HardLimitHit> {
    let mut hits = match call {
        SmartCall::Shell { tool, command, cwd } => shell_hard_limits(
            command,
            ctx.project_root,
            cwd.as_deref().or(ctx.cwd),
            tool == "PowerShell",
        ),
        SmartCall::Tool { tool, input } => tool_hard_limits(tool, input),
        SmartCall::Edit { .. } => Vec::new(),
    };
    let is_ppm_tool = match call {
        SmartCall::Tool { tool, .. } => is_ppm_server(mcp_parts(tool).as_ref().map(|(s, _)| s.as_str())),
        _ => false,
    };
    if !is_ppm_tool {
        if let Some(prod) = names_production(&call_text(call), ctx.production) {
            if !hits.iter().any(|h| h.category == HardLimitCategory::Production) {
                hits.push(HardLimitHit {
                    category: HardLimitCategory::Production,
                    reason: format!("it names production ({prod})"),
                });
            }
        }
    }
    let mut seen: HashSet<HardLimitCategory> = HashSet::new();
    hits.retain(|h| seen.insert(h.category));
    hits.sort_by_key(|h| h.category.report_order());
    hits
}
