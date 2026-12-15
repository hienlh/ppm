use serde_json::{json, Value};
#[path = "codex_quota_snapshot.rs"]
mod quota_snapshot;

fn iso(ms: i64) -> Option<String> {
    let stamp = jiff::Timestamp::from_millisecond(ms).ok()?;
    Some(format!("{stamp:.3}"))
}

pub fn quota(params: &Value) -> Value {
    let mut out = json!({});
    if let Some(snapshot) = quota_snapshot::read(params) { out["codexRateLimits"] = snapshot; }
    let snap = &params["rateLimits"];
    let now = jiff::Timestamp::now().as_millisecond();
    for (slot, fallback_long) in [("primary", false), ("secondary", true)] {
        let window = &snap[slot];
        let Some(percent) = window["usedPercent"].as_f64() else {
            continue;
        };
        let duration = window["windowDurationMins"].as_f64();
        let long = duration.map_or(fallback_long, |n| n >= 1440.0);
        let reset = window["resetsAt"].as_i64().and_then(|n| {
            if n < 1_000_000_000_000 {
                n.checked_mul(1000)
            } else {
                Some(n)
            }
        });
        let stamp = reset.and_then(iso);
        let minutes = reset.map(|n| ((n.saturating_sub(now).max(0) as f64) / 60000.0).round());
        let (key, bucket) = if long {
            ("sevenDay", "weekly")
        } else {
            ("fiveHour", "session")
        };
        out[key] = json!(percent / 100.0);
        out[bucket] = json!({"utilization":percent/100.0,"windowHours":duration.unwrap_or(0.0)/60.0,
            "resetsAt":stamp.as_deref().unwrap_or(""),"resetsInMinutes":minutes,
            "resetsInHours":minutes.map(|m|(m/6.0).round()/10.0)});
        if let Some(stamp) = stamp {
            out[format!("{key}ResetsAt")] = json!(stamp);
        }
    }
    if let Some(plan) = snap["planType"].as_str().filter(|v| !v.trim().is_empty()) {
        let label = match plan.trim().to_ascii_lowercase().as_str() {
            "free" => "ChatGPT Free",
            "go" => "ChatGPT Go",
            "plus" => "ChatGPT Plus",
            "pro" => "ChatGPT Pro",
            "team" => "ChatGPT Team",
            "business" | "self_serve_business_prolite" => "ChatGPT Business",
            "enterprise" => "ChatGPT Enterprise",
            "edu" => "ChatGPT Edu",
            _ => plan,
        };
        out["activeAccountLabel"] = json!(label);
    }
    if let Some(credits)=params.pointer("/rateLimitResetCredits/credits").and_then(Value::as_array) {
        let mut available: Vec<_>=credits.iter().filter(|c|c["status"]=="available" && c["expiresAt"].as_i64().is_none_or(|sec|sec>now/1000)).collect();
        available.sort_by_key(|c|c["expiresAt"].as_i64().unwrap_or(i64::MAX));
        let mut reset=json!({"available":available.len()});
        if let Some(next)=available.first(){
            if let Some(id)=next["id"].as_str(){reset["nextCreditId"]=json!(id)}
            if let Some(t)=next["title"].as_str(){reset["title"]=json!(t)}
            if let Some(t)=next["expiresAt"].as_i64().and_then(|s|s.checked_mul(1000)).and_then(iso){reset["nextExpiresAt"]=json!(t)}
        }
        let mut listed=Vec::new();
        for c in available {
            if let Some(id)=c["id"].as_str(){
                let mut entry=json!({"id":id});
                if let Some(t)=c["title"].as_str(){entry["title"]=json!(t)}
                if let Some(t)=c["expiresAt"].as_i64().and_then(|s|s.checked_mul(1000)).and_then(iso){entry["expiresAt"]=json!(t)}
                listed.push(entry);
            }
        }
        if !listed.is_empty(){reset["credits"]=json!(listed)}
        out["resetCredits"]=reset;
    }
    out
}

pub fn turn(params: &Value, model: &str) -> Option<Value> {
    let usage = &params["tokenUsage"];
    let last = &usage["last"];
    let prefix = last["inputTokens"].as_u64()?;
    let cached = last["cachedInputTokens"].as_u64().unwrap_or(0);
    let writes = last["cacheWriteInputTokens"].as_u64().unwrap_or(0);
    Some(
        json!({"model":model,"inputTokens":prefix.saturating_sub(cached).saturating_sub(writes),
        "outputTokens":last["outputTokens"].as_u64().unwrap_or(0),"cacheReadTokens":cached,"cacheWriteTokens":writes,
        "contextWindow":usage["modelContextWindow"].as_u64().unwrap_or(0),"costUsd":0,
        "cacheHitRate":if prefix>0 {cached as f64 / prefix as f64} else {0.0},"coldStart":false}),
    )
}
