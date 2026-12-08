//! What an Assistant approval card says, built only from input the endpoint has already checked: never from anything the agent
//! wrote about its own request. A `fact` is cut at 200 characters (labels, descriptions); an `exact_fact` is shown whole — a
//! path, a branch, an address, anything where a cut copy could name something else than what will be acted on
//! (`assistant-approval-summary.ts`).
use serde_json::{json, Value};

const MAX_FACT_CHARS: usize = 200;

fn fact_value(label: &str, value: &str, tone: Option<&str>) -> Value {
    let mut f = json!({"label":label,"value":value});
    if let Some(t) = tone {
        f["tone"] = json!(t);
    }
    f
}

/// A card fact, cut at 200 characters (as the reference counts them, in UTF-16 units).
pub(crate) fn fact(label: &str, value: &str, tone: Option<&str>) -> Value {
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() <= MAX_FACT_CHARS {
        return fact_value(label, value, tone);
    }
    let cut = String::from_utf16_lossy(&units[..MAX_FACT_CHARS]);
    fact_value(label, &format!("{cut}…"), tone)
}

/// A card fact shown whole.
pub(crate) fn exact_fact(label: &str, value: &str, tone: Option<&str>) -> Value {
    fact_value(label, value, tone)
}

/// The chat a card acts on: its title (cut like any label) and its whole id (`chatFact`).
pub(crate) fn chat_fact(title: Option<&str>, session_id: &str) -> Value {
    let Some(t) = title.filter(|s| !s.is_empty()) else {
        return exact_fact("Chat", session_id, None);
    };
    let units: Vec<u16> = t.encode_utf16().collect();
    let name = if units.len() > MAX_FACT_CHARS {
        format!("{}…", String::from_utf16_lossy(&units[..MAX_FACT_CHARS]))
    } else {
        t.to_owned()
    };
    exact_fact("Chat", &format!("{name} ({session_id})"), None)
}

pub(crate) fn provider_label(provider_id: &str) -> &'static str {
    // provider-lint: allow(TS assistant-approval-summary.ts:80 providerLabel is `providerId === "codex" ? "Codex" : "Claude"`, the label of every other provider included)
    if provider_id == "codex" { "Codex" } else { "Claude" }
}

pub(crate) fn mode_label(mode: &str) -> &str {
    match mode {
        "default" => "Ask before risky tools (default)",
        "acceptEdits" => "Smart — reads and edits in the project run, a small AI judge decides the rest, hard limits ask",
        "plan" => "Plan — no changes until a plan is approved",
        "bypassPermissions" => "Bypass permissions — every tool runs without asking",
        other => other,
    }
}

pub(crate) fn unnamed_chat(session_id: &str) -> String {
    let prefix: String = session_id.chars().take(8).collect();
    format!("Session {prefix}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn modes_read_like_the_reference() {
        assert_eq!(mode_label("default"), "Ask before risky tools (default)");
        assert_eq!(mode_label("acceptEdits"), "Smart — reads and edits in the project run, a small AI judge decides the rest, hard limits ask");
        assert_eq!(mode_label("plan"), "Plan — no changes until a plan is approved");
        assert_eq!(mode_label("bypassPermissions"), "Bypass permissions — every tool runs without asking");
        assert_eq!(mode_label("other"), "other");
    }

    use super::*;

    #[test]
    fn a_fact_is_cut_and_an_exact_fact_never() {
        let long = "p".repeat(500);
        assert_eq!(fact("Folder", &long, None)["value"], format!("{}…", "p".repeat(200)));
        assert_eq!(exact_fact("Folder", &long, None)["value"], long);
        assert_eq!(fact("Folder", &"p".repeat(200), None)["value"], "p".repeat(200));
        assert_eq!(fact("A", "b", Some("warning")), json!({"label":"A","value":"b","tone":"warning"}));
        assert_eq!(serde_json::to_string(&fact("A", "b", None)).unwrap(), r#"{"label":"A","value":"b"}"#);
    }
}
