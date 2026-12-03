//! Smart's judge for one chat's call: the cached verdict for that call when there is one, else one
//! judge call with the project's strictness and rules. A failed judgement asks the user and is not
//! kept. The project's rules are its own instructions for agents (`CLAUDE.md`, `AGENTS.md`,
//! `.ppm/manager.md`). Exact port of `src/services/smart-approval/smart-judge.service.ts`
//! (TS `76b70b9d1`).

use super::{
    judge::{judge_call, parse_category, JudgeAsk, JudgeInput, JudgeVerdict, JUDGE_TIMEOUT_MS},
    judge_cache::{call_kind, CachedVerdict, JudgeCache},
    project_settings::ApprovalStrictness,
    smart_call::SmartCall,
    types::HardLimitCategory,
};
use crate::{basic::appearance::js_trim, logs::jsutil::js_slice};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const RULES_PER_FILE: usize = 4_000;
const RULES_TTL: Duration = Duration::from_secs(60);

fn rule_files() -> [String; 3] {
    let sep = std::path::MAIN_SEPARATOR;
    ["CLAUDE.md".into(), "AGENTS.md".into(), format!(".ppm{sep}manager.md")]
}

static RULES_CACHE: LazyLock<Mutex<HashMap<String, (Option<String>, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) async fn project_rules(project_path: &str) -> Option<String> {
    if let Some((text, at)) = RULES_CACHE.lock().unwrap().get(project_path) {
        if at.elapsed() < RULES_TTL {
            return text.clone();
        }
    }
    let mut parts = Vec::new();
    for name in rule_files() {
        let Ok(bytes) = std::fs::read(Path::new(project_path).join(&name)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if !js_trim(&text).is_empty() {
            parts.push(format!("## {name}\n{}", js_slice(&text, RULES_PER_FILE)));
        }
    }
    let text = (!parts.is_empty()).then(|| parts.join("\n\n"));
    RULES_CACHE
        .lock()
        .unwrap()
        .insert(project_path.to_owned(), (text.clone(), Instant::now()));
    text
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatJudgement {
    Allow { reason: String, cached: bool },
    Ask { reason: String, hard_limit: Option<HardLimitCategory>, failed: bool, cached: bool },
}

impl ChatJudgement {
    #[allow(dead_code)] // Called by the chat socket from P1 family 3.
    pub(crate) fn cached(&self) -> bool {
        match self {
            Self::Allow { cached, .. } | Self::Ask { cached, .. } => *cached,
        }
    }
}

pub(crate) struct ChatCall<'a> {
    pub call: &'a SmartCall,
    pub project_path: &'a str,
    pub project_name: &'a str,
    pub user_request: Option<&'a str>,
    pub request_from: Option<&'a str>,
    pub strictness: ApprovalStrictness,
}

pub(crate) async fn judge_chat_call(
    input: &ChatCall<'_>,
    ask: &JudgeAsk,
    cache: &JudgeCache,
    now_ms: impl Fn() -> i64,
) -> ChatJudgement {
    let rules = project_rules(input.project_path).await;
    // The rules the verdict was given under are part of what it was about.
    let kind = call_kind(input.call, Some(input.project_path)).map(|call| {
        let digest = format!("{:x}", Sha256::digest(rules.as_deref().unwrap_or("").as_bytes()));
        json!([call, digest]).to_string()
    });
    if let Some(hit) = cache.get(input.project_path, input.strictness, kind.as_deref(), now_ms()) {
        return if hit.allow {
            ChatJudgement::Allow { reason: hit.reason, cached: true }
        } else {
            ChatJudgement::Ask {
                reason: hit.reason,
                hard_limit: hit.hard_limit.as_deref().and_then(parse_category),
                failed: false,
                cached: true,
            }
        };
    }
    let verdict = judge_call(
        &JudgeInput {
            call: input.call,
            project_name: input.project_name,
            user_request: input.user_request,
            request_from: input.request_from,
            project_rules: rules.as_deref(),
            strictness: input.strictness,
        },
        ask,
        JUDGE_TIMEOUT_MS,
    )
    .await;
    let (allow, hard_limit, reason) = match verdict {
        JudgeVerdict::Failed { error } => {
            return ChatJudgement::Ask {
                reason: format!("The judge could not decide ({error}), so you are asked."),
                hard_limit: None,
                failed: true,
                cached: false,
            }
        }
        JudgeVerdict::Ok { allow, hard_limit, reason } => (allow, hard_limit, reason),
    };
    cache.set(
        input.project_path,
        input.strictness,
        kind.as_deref(),
        CachedVerdict { allow, hard_limit: hard_limit.map(|c| c.as_str().to_owned()), reason: reason.clone() },
        now_ms(),
    );
    if allow {
        ChatJudgement::Allow { reason, cached: false }
    } else {
        ChatJudgement::Ask { reason, hard_limit, failed: false, cached: false }
    }
}
