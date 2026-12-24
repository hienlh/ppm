//! The Claude model list: what the CLI itself reports at `initialize` leads, the hard-coded table
//! (`basic/claude-models.json`: labels, efforts, what the prices and the init prompt know) is the fallback (ppm/235, 237).
//!
//! * The CLI's list is **remembered** in `<home>/cli-models.json`: `models` holds the ones the table lacks and only ever
//!   grows (a model the CLI stops naming stays: Settings still holds it and `PATCH /api/settings/ai` validates against
//!   this list), up to `MAX_REMEMBERED` entries, the oldest dropped first; `order` is the ids of the CLI's latest answer
//!   in its own order (aliases resolved), replaced by each answer, so the order follows the CLI and no row ever goes.
//! * Order of the picker: the families are fixed (`FAMILIES`: Fable, Opus, Sonnet, Haiku), whatever the CLI's order (it
//!   differs per account) and before it has answered at all; a family not listed there comes after, the ones the CLI
//!   names first. In a family: the CLI's models in its order, then the rest in table order. `order` is stored as the CLI
//!   gave it. The first row is not the default model: a chat with none saved runs on the server's own default.
//! * Only models the hard table does not carry are stored in `models`; for the others the hard entry (label, efforts) wins.
//! * A missing or unreadable file is the hard table alone. Nothing here is awaited while the lock is held.
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicU64, atomic::Ordering, LazyLock, Mutex},
};

const FILE: &str = "cli-models.json";
const MAX_REMEMBERED: usize = 50;
/// The most ids of the CLI's order that are kept; the CLI names a handful.
const MAX_ORDER: usize = 100;
const MAX_LABEL_CHARS: usize = 80;
/// The order of the families in the picker (ppm/242).
const FAMILIES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// A model the CLI reported that the hard table lacks.
#[derive(Clone, Debug, PartialEq)]
struct Extra {
    value: String,
    label: String,
    efforts: Vec<String>,
}

impl Extra {
    fn json(&self) -> Value {
        json!({"value": self.value, "label": self.label, "supportedEfforts": self.efforts})
    }
    fn from_stored(v: &Value) -> Option<Extra> {
        let value = clean_id(v["value"].as_str()?)?;
        let label = clean_label(v["label"].as_str().unwrap_or(""), &value);
        let efforts = efforts_of(&v["supportedEfforts"]);
        Some(Extra { value, label, efforts })
    }
}

static HARD: LazyLock<Vec<Value>> = LazyLock::new(|| serde_json::from_str(include_str!("../basic/claude-models.json")).expect("claude-models.json parses"));
/// What a data folder remembers: the models the table lacks, and the CLI's latest order.
#[derive(Default)]
struct Mem {
    extras: Vec<Extra>,
    order: Vec<String>,
}

/// One entry per data folder, so two servers in one process (the tests) never share what they remember.
static STATE: LazyLock<Mutex<HashMap<PathBuf, Mem>>> = LazyLock::new(Default::default);
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn hard_has(id: &str) -> bool {
    HARD.iter().any(|m| m["value"] == id)
}

/// `claude-<letters/digits/dots/dashes>` of at most 64 characters, after the `[1m]` suffix is dropped; the id a model is
/// picked and sent by. Anything else (an alias such as `default` or `opus`, odd characters) is refused.
fn clean_id(raw: &str) -> Option<String> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^claude-[a-z0-9.-]{1,64}$").unwrap());
    static DATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-\d{8}$").unwrap());
    let lower = raw.trim().to_ascii_lowercase();
    let id = lower.strip_suffix("[1m]").unwrap_or(&lower);
    if !RE.is_match(id) {
        return None;
    }
    // A dated snapshot of a model the table already has is that model, not a new one.
    let undated = DATED.replace(id, "");
    if undated != id && hard_has(&undated) {
        return None;
    }
    Some(id.to_owned())
}

/// The id a CLI entry takes in the picker's order: like [`clean_id`], except that a dated snapshot of a table model is
/// that model (it leads its family), where `clean_id` refuses it as a new one.
fn order_id(raw: &str) -> Option<String> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^claude-[a-z0-9.-]{1,64}$").unwrap());
    static DATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-\d{8}$").unwrap());
    let lower = raw.trim().to_ascii_lowercase();
    let id = lower.strip_suffix("[1m]").unwrap_or(&lower);
    if !RE.is_match(id) {
        return None;
    }
    let undated = DATED.replace(id, "");
    Some(if undated != id && hard_has(&undated) { undated.into_owned() } else { id.to_owned() })
}

/// `Claude Opus 5.6` for `claude-opus-5-6`: the fallback label, shaped as `src/web/lib/model-display-name.ts` does.
fn label_from_id(id: &str) -> String {
    let mut parts = id.trim_start_matches("claude-").split('-');
    let family = parts.next().unwrap_or("");
    let version: Vec<&str> = parts.take_while(|p| p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit())).collect();
    let mut name = String::from("Claude");
    let mut chars = family.chars();
    if let Some(first) = chars.next() {
        name.push(' ');
        name.extend(first.to_uppercase());
        name.push_str(chars.as_str());
    }
    if !version.is_empty() {
        name.push(' ');
        name.push_str(&version.join("."));
    }
    name
}

fn clean_label(raw: &str, id: &str) -> String {
    let label: String = raw.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_LABEL_CHARS).collect();
    if label.is_empty() {
        label_from_id(id)
    } else {
        label
    }
}

/// The effort levels PPM knows, in the order the CLI gave them. A model that names none (no `supportedEffortLevels`, or
/// not an array) takes no effort, the way the table's Haiku 4.5 does.
fn efforts_of(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for level in v.as_array().into_iter().flatten().filter_map(Value::as_str) {
        if EFFORTS.contains(&level) && !out.iter().any(|l| l == level) {
            out.push(level.to_owned());
        }
    }
    out
}

/// The models of the CLI's `initialize` answer that this table could add: concrete `claude-…` ids the hard table lacks,
/// once each (`claude-opus-5-6[1m]` and `claude-opus-5-6` are one model).
fn extras_of(init_models: &Value) -> Vec<Extra> {
    let mut out: Vec<Extra> = Vec::new();
    for m in init_models.as_array().into_iter().flatten() {
        // `resolvedModel` is what an alias such as `opus` stands for; a concrete `value` has none.
        let raw = m["resolvedModel"].as_str().filter(|s| !s.is_empty()).or(m["value"].as_str());
        let Some(id) = raw.and_then(clean_id) else { continue };
        if hard_has(&id) || out.iter().any(|e| e.value == id) {
            continue;
        }
        let label = clean_label(m["displayName"].as_str().or(m["label"].as_str()).unwrap_or(""), &id);
        out.push(Extra { value: id, label, efforts: efforts_of(&m["supportedEffortLevels"]) });
    }
    out
}

/// The ids of the CLI's answer in its own order, an alias by what it resolves to, once each (the first place wins).
/// `default` is an entry like any other: the model the CLI calls its default leads.
fn order_of(init_models: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in init_models.as_array().into_iter().flatten() {
        let raw = m["resolvedModel"].as_str().filter(|s| !s.is_empty()).or(m["value"].as_str());
        if let Some(id) = raw.and_then(order_id) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out.truncate(MAX_ORDER);
    out
}

fn family(id: &str) -> &str {
    id.trim_start_matches("claude-").split('-').next().unwrap_or("")
}

fn read_file(home: &Path) -> Mem {
    let Ok(text) = std::fs::read_to_string(home.join(FILE)) else { return Mem::default() };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return Mem::default() };
    let mut extras: Vec<Extra> = Vec::new();
    for m in v["models"].as_array().into_iter().flatten() {
        if let Some(e) = Extra::from_stored(m) {
            if !hard_has(&e.value) && !extras.iter().any(|o| o.value == e.value) {
                extras.push(e);
            }
        }
    }
    extras.truncate(MAX_REMEMBERED);
    // The order is checked as an answer is: each id cleaned, once, and only models this list holds.
    let mut order: Vec<String> = Vec::new();
    for raw in v["order"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if let Some(id) = order_id(raw) {
            if (hard_has(&id) || extras.iter().any(|e| e.value == id)) && !order.contains(&id) {
                order.push(id);
            }
        }
    }
    order.truncate(MAX_ORDER);
    Mem { extras, order }
}

/// A temp file of its own name (pid and a counter), then a rename, so a reader never sees half a file.
fn write_file(home: &Path, mem: &Mem) -> std::io::Result<()> {
    let body = json!({"models": mem.extras.iter().map(Extra::json).collect::<Vec<_>>(), "order": mem.order}).to_string();
    let tmp = home.join(format!("{FILE}.{}.{}.tmp", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, home.join(FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

fn with_state<R>(home: &Path, f: impl FnOnce(&mut Mem) -> R) -> R {
    let mut all = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let mem = all.entry(home.to_path_buf()).or_insert_with(|| read_file(home));
    f(mem)
}

/// Remembers what the CLI's `initialize` answer lists: the models the table lacks, and the order it gave. Returns
/// whether anything changed. An answer that is not a non-empty array, or names no usable id, changes nothing and writes
/// nothing; so does one that repeats what is remembered. Called from the chat on every CLI start, warm spares included.
pub(crate) fn remember(home: &Path, init_models: &Value) -> bool {
    if !init_models.as_array().is_some_and(|a| !a.is_empty()) {
        return false;
    }
    let found = extras_of(init_models);
    let order = order_of(init_models);
    if found.is_empty() && order.is_empty() {
        return false;
    }
    with_state(home, |mem| {
        let mut changed = false;
        for e in found {
            match mem.extras.iter_mut().find(|k| k.value == e.value) {
                Some(k) if *k == e => {}
                Some(k) => {
                    *k = e;
                    changed = true;
                }
                None => {
                    plog!(Warn, "sdk", "[WARN] ", "the Claude CLI offers {}, which PPM has no price for: it is charged at the default rate", e.value);
                    mem.extras.push(e);
                    changed = true;
                }
            }
        }
        if mem.extras.len() > MAX_REMEMBERED {
            let drop = mem.extras.len() - MAX_REMEMBERED;
            mem.extras.drain(..drop);
        }
        if !order.is_empty() && mem.order != order {
            mem.order = order;
            changed = true;
        }
        if changed {
            if let Err(e) = write_file(home, mem) {
                plog!(Warn, "sdk", "[WARN] ", "could not save the Claude CLI's model list: {e}");
            }
        }
        changed
    })
}

/// The list the model pickers show: the fixed family order, then the CLI's order inside it (see the module doc). The table and every
/// remembered model each appear once, whatever the order holds.
pub(crate) fn list(home: &Path) -> Vec<Value> {
    let Mem { extras, order } = with_state(home, |m| Mem { extras: m.extras.clone(), order: m.order.clone() });
    // The table, each remembered model after the first table entry of its family (or at the end for a family the table lacks).
    let mut base: Vec<Value> = HARD.clone();
    let mut placed: HashMap<String, usize> = HashMap::new();
    for e in extras {
        let fam = family(&e.value).to_owned();
        let at = match base.iter().position(|m| m["value"].as_str().is_some_and(|v| family(v) == fam)) {
            Some(first) => first + 1 + placed.get(&fam).copied().unwrap_or(0),
            None => base.len(),
        };
        *placed.entry(fam).or_default() += 1;
        base.insert(at.min(base.len()), e.json());
    }
    let id_of = |m: &Value| m["value"].as_str().unwrap_or("").to_owned();
    let known: Vec<String> = base.iter().map(id_of).collect();
    let order: Vec<&String> = order.iter().filter(|id| known.contains(id)).collect();
    let mut families: Vec<&str> = FAMILIES.to_vec();
    for id in &order {
        if !families.contains(&family(id)) {
            families.push(family(id));
        }
    }
    let mut out: Vec<Value> = Vec::with_capacity(base.len());
    let mut taken = vec![false; base.len()];
    for fam in families {
        // The CLI's models of the family, in its order, then what the table holds of it.
        for id in order.iter().filter(|id| family(id) == fam) {
            if let Some(i) = known.iter().position(|k| k == *id) {
                taken[i] = true;
                out.push(base[i].clone());
            }
        }
        for (i, m) in base.iter().enumerate() {
            if !taken[i] && family(&known[i]) == fam {
                taken[i] = true;
                out.push(m.clone());
            }
        }
    }
    out.extend(base.iter().enumerate().filter(|(i, _)| !taken[*i]).map(|(_, m)| m.clone()));
    out
}

/// The ids `list` offers: what a saved model, an extension's `ai.listModels` and the suggestions' fallback accept.
pub(crate) fn ids(home: &Path) -> Vec<String> {
    list(home).iter().filter_map(|m| m["value"].as_str().map(str::to_owned)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }
    fn values(home: &Path) -> Vec<String> {
        ids(home)
    }

    #[test]
    fn the_hard_table_carries_both_5_6_models_and_agrees_with_its_ids() {
        let h = home();
        let all = values(h.path());
        for id in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-5", "claude-haiku-4-5"] {
            assert!(all.iter().any(|v| v == id), "{id}");
        }
        assert_eq!(all.len(), HARD.len(), "nothing remembered yet: the table's rows");
        assert_eq!(list(h.path())[0]["value"], "claude-fable-5-2", "Fable's family leads");
        let opus = list(h.path()).into_iter().find(|m| m["value"] == "claude-opus-5-6").unwrap();
        assert_eq!((opus["label"].as_str(), opus["supportedEfforts"].as_array().map(Vec::len)), (Some("Claude Opus 5.6"), Some(5)));
    }

    #[test]
    fn a_model_the_cli_names_and_the_table_lacks_is_offered_with_the_cli_name_and_efforts() {
        let h = home();
        assert!(remember(h.path(), &json!([
            {"value": "claude-opus-5-7", "displayName": "Opus 5.7 (new)", "supportedEffortLevels": ["low", "high", "extra", "high"]},
        ])));
        let row = list(h.path()).into_iter().find(|m| m["value"] == "claude-opus-5-7").unwrap();
        assert_eq!(row, json!({"value": "claude-opus-5-7", "label": "Opus 5.7 (new)", "supportedEfforts": ["low", "high"]}));
        assert!(values(h.path()).contains(&"claude-opus-5-7".to_owned()), "validation takes it too");
    }

    /// The `models` of a real CLI 2.1.354 `initialize` answer (API-key login, scratch HOME): one model per family.
    fn cli_354() -> Value {
        let efforts = json!(["low", "medium", "high", "xhigh", "max"]);
        json!([
            {"value": "default", "resolvedModel": "claude-opus-5-6", "displayName": "Default (recommended)", "supportedEffortLevels": efforts},
            {"value": "opus", "resolvedModel": "claude-opus-5-6", "displayName": "Opus", "supportedEffortLevels": efforts},
            {"value": "fable", "resolvedModel": "claude-fable-5-2", "displayName": "Fable", "supportedEffortLevels": efforts},
            {"value": "sonnet", "resolvedModel": "claude-sonnet-5-6", "displayName": "Sonnet", "supportedEffortLevels": efforts},
            {"value": "haiku", "resolvedModel": "claude-haiku-5-5", "displayName": "Haiku", "supportedEffortLevels": efforts},
        ])
    }

    fn each_row_once(h: &Path) {
        let all = values(h);
        let mut want: Vec<String> = HARD.iter().map(|m| m["value"].as_str().unwrap().to_owned()).collect();
        want.extend(with_state(h, |m| m.extras.iter().map(|e| e.value.clone()).collect::<Vec<_>>()));
        let (mut a, mut b) = (all.clone(), want);
        a.sort();
        b.sort();
        assert_eq!(a, b, "every table row and every remembered model, once each");
    }

    /// The table's rows by family, each family in the table's own order: what the picker shows before any CLI answer.
    /// (This branch's table already leads each family with its newest model, so it matches the answered order.)
    const BY_FAMILY: [&str; 15] = [
        "claude-fable-5-2", "claude-fable-5-1", "claude-fable-5",
        "claude-opus-5-6", "claude-opus-5-5", "claude-opus-5", "claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6",
        "claude-sonnet-5-6", "claude-sonnet-5-5", "claude-sonnet-5", "claude-sonnet-4-6",
        "claude-haiku-5-5", "claude-haiku-4-5",
    ];

    /// The same rows once the CLI names the current model of each family: Opus 5.6 leads Opus.
    const ANSWERED: [&str; 15] = [
        "claude-fable-5-2", "claude-fable-5-1", "claude-fable-5",
        "claude-opus-5-6", "claude-opus-5-5", "claude-opus-5", "claude-opus-4-8", "claude-opus-4-7", "claude-opus-4-6",
        "claude-sonnet-5-6", "claude-sonnet-5-5", "claude-sonnet-5", "claude-sonnet-4-6",
        "claude-haiku-5-5", "claude-haiku-4-5",
    ];

    #[test]
    fn with_nothing_usable_from_the_cli_the_table_is_shown_by_family() {
        let h = home();
        assert_eq!(values(h.path()), BY_FAMILY, "nothing remembered yet");
        for bad in [Value::Null, json!([]), json!([{"value": "default"}, {"value": "opus"}]), json!([{"value": "claude-Bad Id!"}])] {
            assert!(!remember(h.path(), &bad), "{bad}");
        }
        assert_eq!(values(h.path()), BY_FAMILY, "an answer with no usable id changes nothing");
        assert!(!h.path().join(FILE).exists(), "and writes nothing");
        // An old file (models only, no order).
        let h = home();
        std::fs::write(h.path().join(FILE), r#"{"models":[]}"#).unwrap();
        assert_eq!(values(h.path()), BY_FAMILY);
        each_row_once(h.path());
    }

    #[test]
    fn the_real_cli_answer_puts_its_models_first_in_their_families_and_stores_only_the_order() {
        let h = home();
        assert!(remember(h.path(), &cli_354()), "every id is in the table, yet the order is news");
        assert_eq!(values(h.path()), ANSWERED);
        each_row_once(h.path());
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(h.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(stored["models"], json!([]));
        assert_eq!(stored["order"], json!(["claude-opus-5-6", "claude-fable-5-2", "claude-sonnet-5-6", "claude-haiku-5-5"]));
        // A restart: the order is read back from the file.
        STATE.lock().unwrap().remove(h.path());
        assert_eq!(values(h.path()), ANSWERED);
        assert!(!remember(h.path(), &cli_354()), "the same answer again writes nothing");
    }

    #[test]
    fn the_families_stay_fixed_whatever_order_the_cli_answers_in() {
        let h = home();
        // Live, 22/12/2026: a subscription login's answer starts with Sonnet.
        assert!(remember(h.path(), &json!([
            {"value": "default", "resolvedModel": "claude-sonnet-5-6"},
            {"value": "fable", "resolvedModel": "claude-fable-5-2"},
            {"value": "opus", "resolvedModel": "claude-opus-5-6"},
            {"value": "haiku", "resolvedModel": "claude-haiku-5-5"},
        ])));
        assert_eq!(values(h.path()), ANSWERED);
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(h.path().join(FILE)).unwrap()).unwrap();
        assert_eq!(stored["order"], json!(["claude-sonnet-5-6", "claude-fable-5-2", "claude-opus-5-6", "claude-haiku-5-5"]), "the file keeps the CLI's order");
        each_row_once(h.path());
    }

    #[test]
    fn unknown_families_come_after_the_four_the_ones_the_cli_names_first() {
        let h = home();
        remember(h.path(), &json!([{"value": "claude-old-1"}]));
        remember(h.path(), &json!([{"value": "claude-zeta-1"}, {"value": "claude-alpha-1"}, {"value": "claude-haiku-5-5"}]));
        let all = values(h.path());
        assert_eq!(all[..15], BY_FAMILY);
        assert_eq!(all[15..], ["claude-zeta-1", "claude-alpha-1", "claude-old-1"]);
        each_row_once(h.path());
    }

    #[test]
    fn the_default_entry_leads_its_own_family_only_and_the_first_place_of_an_id_wins() {
        let h = home();
        let mut answer = cli_354();
        answer[0]["resolvedModel"] = json!("claude-sonnet-5-5");
        assert!(remember(h.path(), &answer));
        let all = values(h.path());
        assert_eq!(all[0], "claude-fable-5-2", "the CLI's default moves no family");
        assert_eq!((all[9].as_str(), all[10].as_str()), ("claude-sonnet-5-5", "claude-sonnet-5-6"));
        each_row_once(h.path());
    }

    #[test]
    fn a_dated_snapshot_of_a_table_model_leads_its_family_instead_of_vanishing() {
        let h = home();
        assert!(remember(h.path(), &json!([{"value": "haiku", "resolvedModel": "claude-haiku-4-5-20251001"}, {"value": "opus", "resolvedModel": "claude-opus-5-6"}])));
        let all = values(h.path());
        assert_eq!((all[3].as_str(), all[13].as_str(), all[14].as_str()), ("claude-opus-5-6", "claude-haiku-4-5", "claude-haiku-5-5"), "haiku 4.5 leads its family and its family-mate follows");
        assert_eq!(all.len(), HARD.len(), "the snapshot is not a new row");
        each_row_once(h.path());
    }

    #[test]
    fn a_new_family_and_a_new_model_lead_in_the_cli_order_and_the_table_fills_in() {
        let h = home();
        remember(h.path(), &json!([{"value": "claude-opus-5-7"}, {"value": "claude-opus-5-8"}, {"value": "claude-mystery-1"}]));
        let all = values(h.path());
        let at = |id: &str| all.iter().position(|v| v == id).unwrap();
        assert_eq!((at("claude-opus-5-7"), at("claude-opus-5-8"), at("claude-opus-5-6"), at("claude-opus-5-5")), (3, 4, 5, 6), "CLI order first, then the table's opus rows");
        assert_eq!(at("claude-mystery-1"), all.len() - 1, "a family PPM does not know goes last");
        each_row_once(h.path());
    }

    #[test]
    fn a_new_answer_reorders_and_removes_nothing_and_ids_the_list_lacks_are_ignored() {
        let h = home();
        remember(h.path(), &json!([{"value": "claude-opus-5-7"}, {"value": "claude-haiku-5-5"}]));
        remember(h.path(), &cli_354());
        let all = values(h.path());
        assert_eq!(all[3], "claude-opus-5-6");
        assert!(all.contains(&"claude-opus-5-7".to_owned()), "remembered models stay");
        // A hand-edited file: junk, repeats and an id nothing holds change nothing but the order that counts.
        let h = home();
        std::fs::write(h.path().join(FILE), r#"{"models":[],"order":["claude-ghost-9","bad id","claude-sonnet-5-6","claude-sonnet-5-6",7,"claude-haiku-4-5"]}"#).unwrap();
        let all = values(h.path());
        assert_eq!((all[3].as_str(), all[9].as_str(), all[13].as_str()), ("claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-4-5"));
        each_row_once(h.path());
    }

    #[test]
    fn a_file_from_before_the_order_is_the_table_until_the_next_answer() {
        let h = home();
        std::fs::write(h.path().join(FILE), r#"{"models":[{"value":"claude-opus-5-7","label":"Opus 5.7","supportedEfforts":["low"]}]}"#).unwrap();
        let all = values(h.path());
        assert_eq!((all[3].as_str(), all[4].as_str()), ("claude-opus-5-6", "claude-opus-5-7"), "after the family's first table row");
        assert!(remember(h.path(), &cli_354()));
        assert_eq!(values(h.path())[3], "claude-opus-5-6");
        each_row_once(h.path());
    }

    #[test]
    fn the_order_is_capped() {
        let h = home();
        let many: Vec<Value> = (0..MAX_ORDER + 20).map(|i| json!({"value": format!("claude-n-{i}")})).collect();
        remember(h.path(), &json!(many));
        assert_eq!(with_state(h.path(), |m| m.order.len()), MAX_ORDER);
        each_row_once(h.path());
    }

    #[test]
    fn aliases_one_m_suffix_resolved_models_and_duplicates_collapse() {
        let h = home();
        remember(h.path(), &json!([
            {"value": "default", "resolvedModel": "claude-opus-5-7[1m]", "displayName": "Opus 5.7"},
            {"value": "opus"}, {"value": "sonnet[1m]"}, {"value": "claude-opus-5-7"},
            {"value": "claude-opus-5-7[1m]"}, {"value": "claude-opus-5-6[1m]"}, {"value": "claude-opus-5-6"},
        ]));
        let all = values(h.path());
        assert_eq!(all.iter().filter(|v| *v == "claude-opus-5-7").count(), 1);
        assert_eq!(all.iter().filter(|v| *v == "claude-opus-5-6").count(), 1, "[1m] of a table model is that row");
        assert!(!all.iter().any(|v| ["default", "opus", "sonnet"].iter().any(|a| v.starts_with(a))));
        assert_eq!(all.len(), HARD.len() + 1);
    }

    #[test]
    fn a_dated_snapshot_of_a_table_model_is_not_a_new_model() {
        let h = home();
        // Its order is news (sonnet 5.5 leads its family), so it is written; the models stored are still none.
        assert!(remember(h.path(), &json!([{"value": "claude-sonnet-5-5-20260101"}])));
        assert_eq!(values(h.path()).len(), HARD.len());
        assert_eq!(with_state(h.path(), |m| m.extras.len()), 0);
        assert_eq!(values(h.path())[9], "claude-sonnet-5-5", "first of its family");
    }

    #[test]
    fn an_entry_without_effort_levels_takes_none_and_a_missing_name_is_derived_from_the_id() {
        let h = home();
        remember(h.path(), &json!([{"value": "claude-opus-5-9"}, {"value": "claude-sonnet-6", "displayName": "   "}]));
        let rows = list(h.path());
        let a = rows.iter().find(|m| m["value"] == "claude-opus-5-9").unwrap();
        let b = rows.iter().find(|m| m["value"] == "claude-sonnet-6").unwrap();
        assert_eq!((a["label"].as_str(), a["supportedEfforts"].clone()), (Some("Claude Opus 5.9"), json!([])));
        assert_eq!(b["label"], "Claude Sonnet 6");
    }

    #[test]
    fn a_table_model_keeps_its_own_label_and_efforts_whatever_the_cli_says() {
        let h = home();
        // Only the order is news: haiku 4.5 now leads its family; no model is stored.
        assert!(remember(h.path(), &json!([{"value": "claude-haiku-4-5", "displayName": "Other", "supportedEffortLevels": ["low", "max"]}])));
        assert_eq!(with_state(h.path(), |m| m.extras.len()), 0);
        let row = list(h.path()).into_iter().find(|m| m["value"] == "claude-haiku-4-5").unwrap();
        assert_eq!((row["label"].as_str(), row["supportedEfforts"].clone()), (Some("Claude Haiku 4.5"), json!([])));
    }

    #[test]
    fn bad_answers_change_nothing_and_write_nothing() {
        let h = home();
        for bad in [Value::Null, json!({}), json!("x"), json!([]), json!([null, 3, "claude-x", {"value": 5}]),
                    json!([{"value": "claude-Bad Id!"}, {"value": "claude-"}, {"value": format!("claude-{}", "a".repeat(65))}])] {
            assert!(!remember(h.path(), &bad), "{bad}");
        }
        assert!(!h.path().join(FILE).exists());
        assert_eq!(values(h.path()).len(), HARD.len());
    }

    #[test]
    fn an_id_of_exactly_64_characters_is_taken_and_a_long_label_is_cut() {
        let h = home();
        let id = format!("claude-{}", "a".repeat(64));
        assert!(remember(h.path(), &json!([{"value": id, "displayName": "é".repeat(200)}])));
        let row = list(h.path()).into_iter().find(|m| m["value"] == id.as_str()).unwrap();
        assert_eq!(row["label"].as_str().unwrap().chars().count(), MAX_LABEL_CHARS);
    }

    #[test]
    fn what_was_remembered_survives_a_later_answer_without_it_and_a_restart() {
        let h = home();
        remember(h.path(), &json!([{"value": "claude-opus-5-7"}]));
        remember(h.path(), &json!([{"value": "claude-opus-5-6"}])); // reorders; a list that lacks it removes nothing
        assert!(values(h.path()).contains(&"claude-opus-5-7".to_owned()));
        // A restart: nothing in memory, the file is read.
        STATE.lock().unwrap().remove(h.path());
        assert!(values(h.path()).contains(&"claude-opus-5-7".to_owned()));
        remember(h.path(), &json!([{"value": "claude-opus-5-8"}]));
        STATE.lock().unwrap().remove(h.path());
        let all = values(h.path());
        assert!(all.contains(&"claude-opus-5-7".to_owned()) && all.contains(&"claude-opus-5-8".to_owned()));
    }

    #[test]
    fn a_missing_or_broken_file_is_the_hard_table_and_the_next_answer_repairs_it() {
        for body in [None, Some(""), Some("{not json"), Some("[1,2]"), Some(r#"{"models":[{"value":"nope"},{"value":5},null]}"#)] {
            let h = home();
            if let Some(b) = body {
                std::fs::write(h.path().join(FILE), b).unwrap();
            }
            assert_eq!(values(h.path()).len(), HARD.len(), "{body:?}");
            assert!(remember(h.path(), &json!([{"value": "claude-opus-5-7"}])));
            STATE.lock().unwrap().remove(h.path());
            assert!(values(h.path()).contains(&"claude-opus-5-7".to_owned()), "{body:?}");
        }
    }

    #[test]
    fn the_remembered_list_is_capped_and_drops_the_oldest() {
        let h = home();
        for i in 0..(MAX_REMEMBERED + 5) {
            remember(h.path(), &json!([{"value": format!("claude-x-{i}")}]));
        }
        let all = values(h.path());
        assert_eq!(all.len(), HARD.len() + MAX_REMEMBERED);
        assert!(!all.contains(&"claude-x-0".to_owned()) && all.contains(&format!("claude-x-{}", MAX_REMEMBERED + 4)));
    }

    #[test]
    fn two_servers_in_one_process_do_not_share_what_they_remember() {
        let (a, b) = (home(), home());
        remember(a.path(), &json!([{"value": "claude-opus-5-7"}]));
        assert!(!values(b.path()).contains(&"claude-opus-5-7".to_owned()));
    }

    #[test]
    fn parallel_answers_end_as_the_union_in_memory_and_in_the_file() {
        let h = home();
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let p = h.path().to_path_buf();
                std::thread::spawn(move || remember(&p, &json!([{"value": format!("claude-par-{i}")}, {"value": "claude-par-common"}])))
            })
            .collect();
        for t in handles {
            t.join().unwrap();
        }
        let expect = |all: &[String]| {
            for i in 0..16 {
                assert!(all.contains(&format!("claude-par-{i}")), "claude-par-{i}");
            }
            assert_eq!(all.iter().filter(|v| *v == "claude-par-common").count(), 1);
        };
        expect(&values(h.path()));
        STATE.lock().unwrap().remove(h.path());
        expect(&values(h.path()));
        let leftovers = std::fs::read_dir(h.path()).unwrap().filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(leftovers, 0, "no temp file is left behind");
    }

    #[test]
    fn a_write_that_fails_keeps_the_list_in_memory() {
        let h = home();
        let gone = h.path().join("not-there");
        assert!(remember(&gone, &json!([{"value": "claude-opus-5-7"}])));
        assert!(values(&gone).contains(&"claude-opus-5-7".to_owned()));
    }
}
