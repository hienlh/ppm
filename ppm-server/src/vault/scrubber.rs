//! Locked-tier vault secret scrubber (`turn-secret-scrubber.ts`) and trace filter (`vault-trace-filter.ts`).
//!
//! Remembers secure/sealed values handed to an AI for 24 h so what PPM itself writes elsewhere
//! (traces, follow-up cards, journals, notifications, Telegram, messages to other chats) can
//! scrub them to `[vault:<name>]` or refuse the call. Public values are never held.
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

pub const HOLD_MS: i64 = 24 * 60 * 60 * 1000;
const MIN_VALUE_CHARS: usize = 4;
pub const MAX_LINE_FRAGMENTS: usize = 24;

fn vault_tag(name: &str) -> String {
    let clean: String = name.chars().filter(|c| *c != '[' && *c != ']').collect();
    format!("[vault:{clean}]")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn armor_line(line: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^-{3,}\s*(?:BEGIN|END)\b.*-{3,}$").unwrap())
        .is_match(line)
}

fn strip_list_marker(line: &str) -> &str {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(?:[-*•+]|\d{1,3}[.)])\s+").unwrap());
    if let Some(m) = re.find(line) {
        &line[m.end()..]
    } else {
        line
    }
}

pub(crate) fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Whole value, then each distinctive line of a multi-line secret (longest first by UTF-16 code units,
/// matching JS `.length`, capped at MAX_LINE_FRAGMENTS).
pub fn secret_fragments(value: &str) -> Vec<String> {
    if !value.contains(['\r', '\n']) {
        return vec![value.to_owned()];
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    for raw in value.split('\n').flat_map(|s| s.split('\r')) {
        let line = strip_list_marker(raw.trim());
        if line.is_empty() || armor_line(line) {
            continue;
        }
        let loose: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        let len = js_len(&loose);
        let has_digit = loose.chars().any(|c| c.is_ascii_digit());
        if (len >= 12 || (len >= 8 && has_digit)) && seen.insert(line.to_owned()) {
            lines.push(line.to_owned());
        }
    }
    lines.sort_by(|a, b| js_len(b).cmp(&js_len(a)));
    lines.truncate(MAX_LINE_FRAGMENTS);
    let mut out = Vec::with_capacity(1 + lines.len());
    out.push(value.to_owned());
    out.extend(lines);
    out
}

fn loosen(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn forms_of(value: &str) -> Vec<String> {
    let html = html_escape(value);
    if html == value {
        vec![value.to_owned()]
    } else {
        vec![value.to_owned(), html]
    }
}

pub fn loose_pattern(value: &str) -> Option<Regex> {
    let parts: Vec<String> = value
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| regex::escape(&c.to_string()))
        .collect();
    if parts.is_empty() {
        return None;
    }
    Regex::new(&format!("(?i){}", parts.join(r"\s*"))).ok()
}

#[derive(Clone)]
struct Held {
    name: String,
    pattern: Regex,
    loose: String,
}

#[derive(Clone)]
struct Entry {
    items: Vec<Held>,
    until: i64,
}

#[derive(Default)]
struct ScrubberState {
    held: HashMap<String, Entry>,
    aliases: HashMap<String, String>,
}

impl ScrubberState {
    fn canonical(&self, id: &str) -> String {
        let mut cur = id;
        for _ in 0..16 {
            match self.aliases.get(cur) {
                Some(next) if next != cur => cur = next.as_str(),
                _ => break,
            }
        }
        cur.to_owned()
    }

    fn prune(&mut self, now: i64) {
        self.held.retain(|_, e| e.until > now);
    }
}

#[derive(Clone, Default)]
pub struct TurnSecretScrubber {
    state: Arc<Mutex<ScrubberState>>,
}

impl TurnSecretScrubber {
    fn entries_for(&self, session_id: Option<&str>) -> Vec<Held> {
        let now = now_ms();
        let mut st = self.state.lock().unwrap();
        st.prune(now);
        match session_id {
            None => st.held.values().flat_map(|e| e.items.iter().cloned()).collect(),
            Some(sid) => {
                let canon = st.canonical(sid);
                st.held
                    .get(&canon)
                    .map(|e| e.items.clone())
                    .unwrap_or_default()
            }
        }
    }

    pub fn hold(&self, session_id: &str, items: &[(String, String)]) {
        let now = now_ms();
        let mut st = self.state.lock().unwrap();
        st.prune(now);
        let canon = st.canonical(session_id);
        let entry = st.held.entry(canon.clone()).or_insert(Entry {
            items: Vec::new(),
            until: 0,
        });
        for (name, value) in items {
            for frag in secret_fragments(value) {
                for form in forms_of(&frag) {
                    let loose = loosen(&form);
                    if js_len(&loose) < MIN_VALUE_CHARS {
                        continue;
                    }
                    if !entry.items.iter().any(|h| h.loose == loose) {
                        if let Some(pattern) = loose_pattern(&form) {
                            entry.items.push(Held {
                                name: name.clone(),
                                pattern,
                                loose,
                            });
                        }
                    }
                }
            }
        }
        entry.until = now + HOLD_MS;
        if entry.items.is_empty() {
            st.held.remove(&canon);
        }
    }

    pub fn any(&self) -> bool {
        let now = now_ms();
        let mut st = self.state.lock().unwrap();
        st.prune(now);
        !st.held.is_empty()
    }

    pub fn scrub(&self, text: &str, session_id: Option<&str>) -> String {
        if text.is_empty() {
            return String::new();
        }
        let items = self.entries_for(session_id);
        if items.is_empty() {
            return text.to_owned();
        }
        let mut out = text.to_owned();
        for item in &items {
            if item.pattern.is_match(&out) {
                let tag = vault_tag(&item.name);
                out = item
                    .pattern
                    .replace_all(&out, regex::NoExpand(tag.as_str()))
                    .into_owned();
            }
        }
        out
    }

    pub fn scrub_in(&self, value: &Value, session_id: Option<&str>) -> Value {
        let items = self.entries_for(session_id);
        if items.is_empty() {
            return value.clone();
        }
        scrub_walk(value, &items, 0)
    }

    pub fn find(&self, text: &str, session_id: Option<&str>) -> Option<String> {
        if text.is_empty() {
            return None;
        }
        let items = self.entries_for(session_id);
        for item in &items {
            if item.pattern.is_match(text) {
                return Some(item.name.clone());
            }
        }
        None
    }

    pub fn find_in(&self, value: &Value, session_id: Option<&str>) -> Option<String> {
        let items = self.entries_for(session_id);
        if items.is_empty() {
            return None;
        }
        find_walk(value, &items, 0)
    }

    pub fn release(&self, session_id: &str) {
        let mut st = self.state.lock().unwrap();
        let canon = st.canonical(session_id);
        st.held.remove(session_id);
        st.held.remove(&canon);
        st.aliases
            .retain(|k, v| k != session_id && k != &canon && v != session_id && v != &canon);
    }

    pub fn rekey(&self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        let mut st = self.state.lock().unwrap();
        let old_canon = st.canonical(old_id);
        if old_canon == new_id {
            return;
        }
        for target in st.aliases.values_mut() {
            if *target == old_id || *target == old_canon {
                *target = new_id.to_owned();
            }
        }
        st.aliases.insert(old_id.to_owned(), new_id.to_owned());
        if old_canon != old_id {
            st.aliases.insert(old_canon.clone(), new_id.to_owned());
        }
        let Some(old) = st.held.remove(&old_canon).or_else(|| st.held.remove(old_id)) else {
            return;
        };
        let entry = st.held.entry(new_id.to_owned()).or_insert(Entry {
            items: Vec::new(),
            until: 0,
        });
        for item in old.items {
            if !entry
                .items
                .iter()
                .any(|e| e.name == item.name && e.loose == item.loose)
            {
                entry.items.push(item);
            }
        }
        entry.until = entry.until.max(old.until);
    }

    /// Scrubs held locked vault values in Telegram HTML and strips `<>&` inside `[vault:...]` tags.
    pub fn scrub_telegram_html(&self, html: &str) -> String {
        if !self.any() {
            return html.to_owned();
        }
        static TAG_RE: OnceLock<Regex> = OnceLock::new();
        let scrubbed = self.scrub(html, None);
        TAG_RE
            .get_or_init(|| Regex::new(r"\[vault:([^\]]*)\]").unwrap())
            .replace_all(&scrubbed, |caps: &regex::Captures| {
                let clean: String = caps[1]
                    .chars()
                    .filter(|c| !matches!(c, '<' | '>' | '&'))
                    .collect();
                format!("[vault:{clean}]")
            })
            .into_owned()
    }

    #[cfg(test)]
    pub fn clear(&self) {
        let mut st = self.state.lock().unwrap();
        st.held.clear();
        st.aliases.clear();
    }
}

fn scrub_walk(v: &Value, items: &[Held], depth: usize) -> Value {
    match v {
        Value::String(s) => {
            let mut out = s.clone();
            for item in items {
                if item.pattern.is_match(&out) {
                    let tag = vault_tag(&item.name);
                    out = item
                        .pattern
                        .replace_all(&out, regex::NoExpand(tag.as_str()))
                        .into_owned();
                }
            }
            Value::String(out)
        }
        _ if depth > 20 => v.clone(),
        Value::Array(arr) => Value::Array(arr.iter().map(|c| scrub_walk(c, items, depth + 1)).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, c) in map {
                out.insert(k.clone(), scrub_walk(c, items, depth + 1));
            }
            Value::Object(out)
        }
        _ => v.clone(),
    }
}

fn find_walk(v: &Value, items: &[Held], depth: usize) -> Option<String> {
    match v {
        Value::String(s) => {
            for item in items {
                if item.pattern.is_match(s) {
                    return Some(item.name.clone());
                }
            }
            None
        }
        _ if depth > 20 => None,
        Value::Array(arr) => {
            for c in arr {
                if let Some(hit) = find_walk(c, items, depth + 1) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Object(map) => {
            for c in map.values() {
                if let Some(hit) = find_walk(c, items, depth + 1) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

/// Filters a trace payload before storing it (`vault-trace-filter.ts`).
pub fn filter_vault_trace_record(
    session_id: Option<&str>,
    payload: &Value,
    scrubber: &TurnSecretScrubber,
    known_names: &[String],
) -> Value {
    let Some(obj) = payload.as_object() else {
        return payload.clone();
    };
    if obj.get("type").and_then(Value::as_str) == Some("tool_result") {
        if let Some(output) = obj.get("output").and_then(Value::as_str) {
            if let Some((tier, items)) = parse_locked_result(output, known_names) {
                let mut rest = obj.clone();
                rest.remove("output");
                rest.insert("withheld".into(), json!(true));
                rest.insert("tier".into(), json!(tier));
                rest.insert("items".into(), json!(items));
                return Value::Object(rest);
            }
        }
    }
    if obj.get("type").and_then(Value::as_str) == Some("tool_use")
        && obj
            .get("tool")
            .and_then(Value::as_str)
            .is_some_and(|t| t.ends_with("vault_propose"))
    {
        if let Some(input) = obj.get("input").and_then(Value::as_object) {
            let mut next_input = input.clone();
            if next_input.contains_key("value") {
                next_input.insert("value".into(), json!("[withheld]"));
            }
            let mut next = obj.clone();
            next.insert("input".into(), Value::Object(next_input));
            return Value::Object(next);
        }
    }
    if !scrubber.any() {
        return payload.clone();
    }
    scrubber.scrub_in(payload, session_id)
}

fn parse_locked_result(output: &str, known_names: &[String]) -> Option<(String, Vec<String>)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let cap = RE
        .get_or_init(|| Regex::new(r"Vault items \((secure|sealed) tier\)").unwrap())
        .captures(output)?;
    let tier = cap.get(1)?.as_str().to_owned();
    let known: HashSet<&str> = known_names.iter().map(String::as_str).collect();
    let mut items = Vec::new();
    let expanded = output.replace("\\n", "\n");
    static KIND_SUFFIX: OnceLock<Regex> = OnceLock::new();
    let suffix_re = KIND_SUFFIX.get_or_init(|| Regex::new(r" \([^)]*\):.*$").unwrap());
    for line in expanded.lines() {
        let Some(after) = line.strip_prefix("- ") else {
            continue;
        };
        let name = suffix_re.replace(after, "").into_owned();
        if known.contains(name.as_str()) && !items.contains(&name) {
            items.push(name);
        }
    }
    Some((tier, items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_exact_loose_and_multiline_fragments_and_skips_short_pins() {
        let sc = TurnSecretScrubber::default();
        sc.hold(
            "s1",
            &[
                ("NI number".into(), "QQ 12 34 56 C".into()),
                ("Short PIN".into(), "123".into()),
                (
                    "Recovery".into(),
                    "-----BEGIN KEY-----\n- A9WD-1234-XYZZ\nEdinburgh\n-----END KEY-----".into(),
                ),
            ],
        );
        assert_eq!(sc.scrub("my id is qq123456c ok", Some("s1")), "my id is [vault:NI number] ok");
        assert_eq!(sc.scrub("pin 123 stays", Some("s1")), "pin 123 stays");
        assert_eq!(sc.scrub("code A9WD-1234-XYZZ in Edinburgh", Some("s1")), "code [vault:Recovery] in Edinburgh");
        assert_eq!(sc.find_in(&json!({"msg":"hi QQ12 3456C"}), None).as_deref(), Some("NI number"));
        sc.release("s1");
        assert!(!sc.any());
        sc.clear();
    }

    #[test]
    fn filters_vault_trace_records() {
        let sc = TurnSecretScrubber::default();
        sc.hold("s1", &[("Passport".into(), "P99887766".into())]);
        let known = vec!["Passport".to_owned()];

        let res = filter_vault_trace_record(
            Some("s1"),
            &json!({"type":"tool_result","output":"Vault items (secure tier). Advice\n- Passport (Passport): P99887766\n- FakeLine: secret"}),
            &sc,
            &known,
        );
        assert_eq!(res["withheld"], json!(true));
        assert_eq!(res["tier"], json!("secure"));
        assert_eq!(res["items"], json!(["Passport"]));
        assert!(res.get("output").is_none());

        let prop = filter_vault_trace_record(
            Some("s1"),
            &json!({"type":"tool_use","tool":"mcp__ppm-sessions__vault_propose","input":{"name":"Key","value":"supersecret"}}),
            &sc,
            &known,
        );
        assert_eq!(prop["input"]["value"], json!("[withheld]"));

        let text = filter_vault_trace_record(
            Some("s1"),
            &json!({"type":"text","content":"Your passport is P99887766"}),
            &sc,
            &known,
        );
        assert_eq!(text["content"], json!("Your passport is [vault:Passport]"));
    }

    #[test]
    fn depth_20_and_21_string_leaves_are_found_and_scrubbed_and_depth_22_stops() {
        let sc = TurnSecretScrubber::default();
        sc.hold("s1", &[("NI".into(), "QQ 12 34 56 C".into())]);
        let nest = |depth: usize| {
            let mut v = json!("id QQ 12 34 56 C");
            for _ in 0..depth {
                v = json!({ "n": v });
            }
            v
        };
        for depth in [20usize, 21usize] {
            let v = nest(depth);
            assert_eq!(sc.find_in(&v, Some("s1")).as_deref(), Some("NI"), "depth {depth}");
            let scrubbed = sc.scrub_in(&v, Some("s1")).to_string();
            assert!(scrubbed.contains("[vault:NI]") && !scrubbed.contains("QQ 12 34 56 C"), "depth {depth}");
        }
        let v22 = nest(22);
        assert_eq!(sc.find_in(&v22, Some("s1")), None);
        assert!(sc.scrub_in(&v22, Some("s1")).to_string().contains("QQ 12 34 56 C"));
    }

    #[test]
    fn non_bmp_utf16_fragment_length_and_sort_order() {
        // 3 non-BMP emojis (6 UTF-16 units) + "ab7" (3 UTF-16 units) = 9 UTF-16 units (>= 8 with digit),
        // even though scalar chars().count() is only 6 (< 8).
        // 6 non-BMP emojis = 12 UTF-16 units (>= 12 without digit), scalar count is only 6.
        let multiline = "short\n🔑🔐🔒ab7\n🔑🔐🔒🔓🗝🧲\n1234567890";
        let frags = secret_fragments(multiline);
        assert!(frags.contains(&"🔑🔐🔒ab7".to_owned()), "9 UTF-16 units + digit must be kept: {frags:?}");
        assert!(frags.contains(&"🔑🔐🔒🔓🗝🧲".to_owned()), "12 UTF-16 units must be kept: {frags:?}");
        assert!(!frags.contains(&"short".to_owned()));
        // Sort order after full value must be descending by UTF-16 length:
        // "🔑🔐🔒🔓🗝🧲" (12) > "1234567890" (10) > "🔑🔐🔒ab7" (9)
        assert_eq!(frags[1], "🔑🔐🔒🔓🗝🧲");
        assert_eq!(frags[2], "1234567890");
        assert_eq!(frags[3], "🔑🔐🔒ab7");

        // 2 non-BMP emojis = 4 UTF-16 units (>= MIN_VALUE_CHARS=4) must be held & scrubbed.
        let sc = TurnSecretScrubber::default();
        sc.hold(
            "s-emoji",
            &[
                ("Emoji Pair".into(), "🎲🎯".into()),
                ("Multi Emoji".into(), multiline.to_owned()),
            ],
        );
        assert_eq!(sc.scrub("pair 🎲🎯 ok", None), "pair [vault:Emoji Pair] ok");
        assert_eq!(sc.scrub("code 🔑🔐🔒ab7 ok", None), "code [vault:Multi Emoji] ok");
        assert_eq!(sc.scrub("six 🔑🔐🔒🔓🗝🧲 ok", None), "six [vault:Multi Emoji] ok");
    }

    #[test]
    fn release_clears_migrated_session_by_old_or_new_id_without_affecting_other_sessions() {
        let sc = TurnSecretScrubber::default();
        sc.hold("old-1", &[("Secret A".into(), "SYNTH-AAA-1111".into())]);
        sc.rekey("old-1", "migrated-1");
        sc.hold("active-2", &[("Secret B".into(), "SYNTH-BBB-2222".into())]);

        // Releasing by pre-migration id clears the migrated hold while active-2 stays scrubbed.
        sc.release("old-1");
        assert_eq!(sc.find("SYNTH-AAA-1111", None), None);
        assert_eq!(sc.find("SYNTH-BBB-2222", None).as_deref(), Some("Secret B"));

        // Releasing by migrated id also clears a chained migration (old-3 -> mid-3 -> new-3).
        sc.hold("old-3", &[("Secret C".into(), "SYNTH-CCC-3333".into())]);
        sc.rekey("old-3", "mid-3");
        sc.rekey("mid-3", "new-3");
        assert_eq!(sc.find("SYNTH-CCC-3333", Some("old-3")).as_deref(), Some("Secret C"));
        sc.release("new-3");
        assert_eq!(sc.find("SYNTH-CCC-3333", None), None);
        assert_eq!(sc.find("SYNTH-BBB-2222", None).as_deref(), Some("Secret B"));
    }
}
