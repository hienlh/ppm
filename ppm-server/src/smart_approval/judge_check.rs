//! `ppm-server __smart_judge_check__`: one JSON request per stdin line, one JSON answer per line,
//! for the paired contract against TS `76b70b9d1` (`approval-judge.ts`, `judge-cache.ts`,
//! `smart-approval-decision.ts`, `smart-judge.service.ts`). Runs no command and asks no model: the
//! judge's answers are scripted by the request.

use super::{
    decision::{decide_smart, SmartDecision},
    judge::{judge_prompt, parse_judge_answer, JudgeAsk, JudgeInput, JudgeVerdict},
    judge_cache::{call_kind, JudgeCache, JUDGE_CACHE_MAX, JUDGE_CACHE_TTL_MS},
    judge_service::{judge_chat_call, ChatCall, ChatJudgement},
    project_settings::{project_approval_settings_of, ApprovalStrictness},
    smart_call::claude_smart_call,
    context::smart_facts_for,
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, Write},
    path::Path,
    sync::{Arc, Mutex},
};

fn strictness(v: &Value) -> ApprovalStrictness {
    v.as_str().and_then(ApprovalStrictness::parse).unwrap_or(ApprovalStrictness::Balanced)
}

fn verdict_json(v: &JudgeVerdict) -> Value {
    match v {
        JudgeVerdict::Ok { allow, hard_limit, reason } => json!({
            "ok": true, "allow": allow, "hardLimit": hard_limit.map(|c| c.as_str()), "reason": reason,
        }),
        JudgeVerdict::Failed { error } => json!({"ok": false, "error": error}),
    }
}

fn decision_json(d: &SmartDecision) -> Value {
    match d {
        SmartDecision::Allow { source, reason } => {
            json!({"action": "allow", "source": source.as_str(), "reason": reason})
        }
        SmartDecision::Judge { reason } => json!({"action": "judge", "reason": reason}),
        SmartDecision::Ask { hard_limits, reason } => json!({
            "action": "ask",
            "hardLimits": hard_limits.iter().map(|h| json!({"category": h.category.as_str(), "reason": h.reason})).collect::<Vec<_>>(),
            "reason": reason,
        }),
    }
}

fn judgement_json(j: &ChatJudgement) -> Value {
    match j {
        ChatJudgement::Allow { reason, cached } => json!({"allow": true, "reason": reason, "cached": cached}),
        ChatJudgement::Ask { reason, hard_limit, failed, cached } => json!({
            "allow": false, "reason": reason, "hardLimit": hard_limit.map(|c| c.as_str()),
            "failed": failed, "cached": cached,
        }),
    }
}

pub(crate) fn run_smart_judge_check_cli() -> std::io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let cache = JudgeCache::new(JUDGE_CACHE_TTL_MS, JUDGE_CACHE_MAX);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = serde_json::from_str(&line)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tool = req["tool"].as_str().unwrap_or("");
        let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
        let cwd = req["cwd"].as_str();
        let call = claude_smart_call(tool, &input, cwd);
        let resp = match req["op"].as_str().unwrap_or("") {
            "prompt" => {
                let (system, prompt) = judge_prompt(&JudgeInput {
                    call: &call,
                    project_name: req["projectName"].as_str().unwrap_or(""),
                    user_request: req["userRequest"].as_str(),
                    request_from: req["requestFrom"].as_str(),
                    project_rules: req["projectRules"].as_str(),
                    strictness: strictness(&req["strictness"]),
                });
                json!({"systemPrompt": system, "prompt": prompt})
            }
            "parse" => verdict_json(&parse_judge_answer(req["text"].as_str().unwrap_or(""))),
            "callKind" => json!(call_kind(&call, req["projectRoot"].as_str())),
            "decide" => {
                let settings = project_approval_settings_of(req.get("settings").unwrap_or(&Value::Null));
                let root = req["projectRoot"].as_str();
                let ppm_dir = req["home"].as_str().map(|h| Path::new(h).join(".ppm"));
                let facts = smart_facts_for(&call, &settings, root, cwd, ppm_dir.as_deref());
                decision_json(&decide_smart(&facts, req["mode"].as_str(), req["codex"] == true))
            }
            "chat" => {
                let answers: Vec<Value> = req["answers"].as_array().cloned().unwrap_or_default();
                let asked = Arc::new(Mutex::new(Vec::<Value>::new()));
                let script = Arc::new(Mutex::new(answers.into_iter()));
                let (asked2, script2) = (asked.clone(), script.clone());
                let ask: JudgeAsk = Arc::new(move |r| {
                    asked2.lock().unwrap().push(json!({"systemPrompt": r.system_prompt, "prompt": r.prompt}));
                    let next = script2.lock().unwrap().next();
                    Box::pin(async move {
                        match next {
                            Some(Value::String(text)) => Ok(text),
                            Some(other) => Err(other["error"].as_str().unwrap_or("").to_owned()),
                            None => Err("no scripted answer".into()),
                        }
                    })
                });
                let project_path = req["projectRoot"].as_str().unwrap_or("");
                let j = rt.block_on(judge_chat_call(
                    &ChatCall {
                        call: &call,
                        project_path,
                        project_name: req["projectName"].as_str().unwrap_or(""),
                        user_request: req["userRequest"].as_str(),
                        request_from: req["requestFrom"].as_str(),
                        strictness: strictness(&req["strictness"]),
                    },
                    &ask,
                    &cache,
                    || jiff::Timestamp::now().as_millisecond(),
                ));
                let asked = asked.lock().unwrap().clone();
                json!({"judgement": judgement_json(&j), "asked": asked})
            }
            other => json!({"error": format!("unknown op {other}")}),
        };
        serde_json::to_writer(&mut out, &resp)?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    Ok(())
}
