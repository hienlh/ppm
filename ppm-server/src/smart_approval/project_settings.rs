//! Per-project approval settings (`approvalStrictness`, `productionKeywords`, `productionHosts`)
//! and chat permission mode setting keys/validation.
//! Exact port of `src/shared/project-approval-settings.ts` and validation helpers from
//! `src/shared/chat-permission-mode.ts` (TS `76b70b9d1`).

use serde_json::Value;

pub(crate) const APPROVAL_STRICTNESS_LEVELS: &[&str] = &["strict", "balanced", "relaxed"];
pub(crate) const PROJECT_STRICTNESS_KEY: &str = "approvalStrictness";
pub(crate) const PROJECT_PROD_KEYWORDS_KEY: &str = "productionKeywords";
pub(crate) const PROJECT_PROD_HOSTS_KEY: &str = "productionHosts";

pub(crate) const MAX_PRODUCTION_MARKERS: usize = 30;
pub(crate) const MAX_PRODUCTION_MARKER_LENGTH: usize = 100;

pub(crate) const CHAT_PERMISSION_MODES: &[&str] = &[
    "plan",
    "default",
    "acceptEdits",
    "bypassPermissions",
];
pub(crate) const PROJECT_DEFAULT_MODE_KEY: &str = "defaultPermissionMode";
pub(crate) const PROJECT_BYPASS_APPROVAL_KEY: &str = "bypassApproval";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalStrictness {
    Strict,
    Balanced,
    Relaxed,
}

impl ApprovalStrictness {
    pub(crate) fn parse(v: &str) -> Option<Self> {
        match v {
            "strict" => Some(Self::Strict),
            "balanced" => Some(Self::Balanced),
            "relaxed" => Some(Self::Relaxed),
            _ => None,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Balanced => "balanced",
            Self::Relaxed => "relaxed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectApprovalSettings {
    pub strictness: ApprovalStrictness,
    pub production_keywords: Vec<String>,
    pub production_hosts: Vec<String>,
}

pub(crate) fn is_approval_strictness(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| APPROVAL_STRICTNESS_LEVELS.contains(&s))
}

pub(crate) fn is_chat_permission_mode(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| CHAT_PERMISSION_MODES.contains(&s))
}

/// A list of short words as stored: strings only, trimmed, truncated at 100 UTF-16/char units,
/// no empties, case-insensitive dedup, capped at 30.
pub(crate) fn clean_markers(raw: Option<&Value>) -> Vec<String> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for v in arr {
        let Some(s) = v.as_str() else { continue };
        let trimmed = s.trim();
        let mut units = 0usize;
        let truncated: String = trimmed
            .chars()
            .take_while(|c| {
                let next = units + c.len_utf16();
                if next <= MAX_PRODUCTION_MARKER_LENGTH {
                    units = next;
                    true
                } else {
                    false
                }
            })
            .collect();
        if !truncated.is_empty()
            && !out
                .iter()
                .any(|o| o.to_lowercase() == truncated.to_lowercase())
        {
            out.push(truncated);
        }
        if out.len() >= MAX_PRODUCTION_MARKERS {
            break;
        }
    }
    out
}

pub(crate) fn project_approval_settings_of(settings: &Value) -> ProjectApprovalSettings {
    let strictness = settings
        .get(PROJECT_STRICTNESS_KEY)
        .and_then(Value::as_str)
        .and_then(ApprovalStrictness::parse)
        .unwrap_or(ApprovalStrictness::Balanced);
    ProjectApprovalSettings {
        strictness,
        production_keywords: clean_markers(settings.get(PROJECT_PROD_KEYWORDS_KEY)),
        production_hosts: clean_markers(settings.get(PROJECT_PROD_HOSTS_KEY)),
    }
}

/// Why a settings patch's approval or chat-mode keys are refused, or `None`.
/// Matches `src/server/routes/projects.ts` lines 260-283 (TS `76b70b9d1`).
pub(crate) fn project_settings_patch_error(
    body: &serde_json::Map<String, Value>,
) -> Option<String> {
    if let Some(mode) = body.get(PROJECT_DEFAULT_MODE_KEY) {
        if !mode.is_null() && !is_chat_permission_mode(mode) {
            return Some(format!(
                "{PROJECT_DEFAULT_MODE_KEY} must be one of {}, or null",
                CHAT_PERMISSION_MODES.join(", ")
            ));
        }
    }
    if let Some(strictness) = body.get(PROJECT_STRICTNESS_KEY) {
        if !strictness.is_null() && !is_approval_strictness(strictness) {
            return Some(format!(
                "{PROJECT_STRICTNESS_KEY} must be one of {}, or null",
                APPROVAL_STRICTNESS_LEVELS.join(", ")
            ));
        }
    }
    for key in [PROJECT_PROD_KEYWORDS_KEY, PROJECT_PROD_HOSTS_KEY] {
        if let Some(v) = body.get(key) {
            if !v.is_null() && !v.is_array() {
                return Some(format!("{key} must be a list of words, or null"));
            }
        }
    }
    if let Some(bypass) = body.get(PROJECT_BYPASS_APPROVAL_KEY) {
        if !bypass.is_null() {
            return Some(format!(
                "{PROJECT_BYPASS_APPROVAL_KEY} can only be set to null (revoked); allowing Bypass happens on a mode card"
            ));
        }
    }
    None
}
