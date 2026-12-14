//! Rules a parameter table cannot express: which CIM classes and event logs may be read, what a
//! cmdlet may be handed through the pipeline, and when serializing objects to JSON is safe.
//! Port of `powershell-cmdlet-rules.ts`.

use super::{
    ast::{is_node, list, literal_texts, node_type, sole_expression, str_prop},
    cmdlet_specs::{CmdletSpec, CIM_CLASSES, EVENT_LOGS},
    command::{BoundArgs, BoundValue},
    scope::Refusal,
};
use serde_json::Value;

/// Commands whose output is text, so a `Select-String` after them searches text, not files.
const TEXT_PRODUCERS: &[&str] = &["get-content", "out-string", "select-string", "convertto-json"];
/// What may stand between `ConvertFrom-Json` and `ConvertTo-Json`: filters that keep the parsed data.
const JSON_KEEPERS: &[&str] = &["select-object", "where-object", "sort-object"];
const EVENT_FILTER_KEYS: &[&str] = &["logname", "providername", "id", "level", "starttime", "endtime", "keywords"];

/// Event ids whose message carries a service's full command line, and with it any token the
/// service was installed with: 7045 (System, "a service was installed") and 4697 (its Security
/// twin, in case a log is ever added).
const DENIED_EVENT_IDS: &[&str] = &["7045", "4697"];

fn only<'a>(bound: &BoundArgs<'a>, param: &str) -> Option<&'a Value> {
    match bound.get(param) {
        Some([BoundValue::Node(v)]) => Some(*v),
        _ => None,
    }
}

/// A literal string, or `None` for anything computed.
fn literal(n: Option<&Value>) -> Option<&str> {
    n.filter(|n| is_node(n) && node_type(n) == "StringConstantExpressionAst").and_then(|n| str_prop(n, "Value"))
}

fn is_text_producer(label: &str) -> bool {
    TEXT_PRODUCERS.contains(&label) || label.starts_with("native:")
}

fn judge_cim_class(bound: &BoundArgs<'_>, param: &str) -> Refusal {
    let Some(name) = literal(only(bound, param)).filter(|n| !n.is_empty()) else {
        return Some("a CIM class that is not written out".into());
    };
    if CIM_CLASSES.contains(&name.to_lowercase().as_str()) {
        None
    } else {
        Some(format!("the CIM class {name} is not one PPM knows to hold no secrets"))
    }
}

/// `String(Number(t))` for a string of digits: the digits without leading zeros.
fn canonical_digits(t: &str) -> &str {
    let trimmed = t.trim_start_matches('0');
    if trimmed.is_empty() {
        "0"
    } else {
        trimmed
    }
}

fn all_digits(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

/// Get-WinEvent reads only named events of the System or Application log: the filter must be a
/// literal hashtable with a literal LogName and a literal Id (or list of them). A filter by log
/// alone would hand over every message in it, service command lines included.
fn judge_event_filter(bound: &BoundArgs<'_>) -> Refusal {
    let Some(table) = only(bound, "filterhashtable").filter(|t| node_type(t) == "HashtableAst") else {
        return Some("Get-WinEvent without a literal -FilterHashtable".into());
    };
    let mut log_named = false;
    let mut ids_named = false;
    static NULL: Value = Value::Null;
    for pair in list(table, "KeyValuePairs").unwrap_or(std::slice::from_ref(&NULL)) {
        let pair = pair.as_array();
        let key = pair.and_then(|p| literal(p.first())).map(str::to_lowercase).filter(|k| !k.is_empty());
        let Some(key) = key.filter(|k| EVENT_FILTER_KEYS.contains(&k.as_str())) else {
            return Some("a -FilterHashtable key PPM does not know".into());
        };
        if key != "logname" && key != "id" {
            continue;
        }
        let value = sole_expression(pair.and_then(|p| p.get(1)));
        let texts = value.and_then(literal_texts).filter(|t| !t.is_empty());
        let Some(texts) = texts else {
            return Some(format!("a -FilterHashtable {key} that is not written out"));
        };
        if key == "logname" {
            if !texts.iter().all(|t| EVENT_LOGS.contains(&t.to_lowercase().as_str())) {
                return Some("an event log other than System or Application".into());
            }
            log_named = true;
        } else {
            if !texts.iter().all(|t| all_digits(t)) {
                return Some("an event id that is not a number".into());
            }
            if texts.iter().any(|t| DENIED_EVENT_IDS.contains(&canonical_digits(t))) {
                return Some("an event whose message holds a service's command line".into());
            }
            ids_named = true;
        }
    }
    if !log_named {
        return Some("Get-WinEvent without LogName System or Application".into());
    }
    if ids_named {
        None
    } else {
        Some("Get-WinEvent without a literal event Id".into())
    }
}

pub(crate) fn judge_cmdlet_rules(spec: &CmdletSpec, bound: &BoundArgs<'_>, previous: &[String]) -> Refusal {
    match spec.name {
        "Get-CimInstance" => judge_cim_class(bound, "classname"),
        "Get-WmiObject" => judge_cim_class(bound, "class"),
        "Get-Counter" => {
            // A counter path can name another computer (`\\server\Memory\...`), which is the network.
            let counters: Vec<String> = bound
                .get("counter")
                .unwrap_or(&[])
                .iter()
                .flat_map(|v| match v {
                    BoundValue::Node(n) => literal_texts(n).unwrap_or_else(|| vec!["//".into()]),
                    BoundValue::Switch(_) => Vec::new(),
                })
                .collect();
            let remote = counters.iter().any(|c| {
                let b = c.as_bytes();
                b.len() >= 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/')
            });
            remote.then(|| "a counter on another computer".into())
        }
        "Get-WinEvent" => judge_event_filter(bound),
        "Get-PSDrive" => {
            let provider = literal(only(bound, "psprovider"));
            let name = literal(only(bound, "name")).unwrap_or("");
            let ok = if bound.has("psprovider") {
                provider.is_some_and(|p| p.to_lowercase() == "filesystem")
            } else {
                name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic()
            };
            if ok {
                None
            } else {
                Some("Get-PSDrive outside the FileSystem provider".into())
            }
        }
        "Select-String" => {
            let path_given = bound.has("path") || bound.has("literalpath");
            let Some(last) = previous.last() else { return None };
            if path_given {
                return Some("Select-String given both pipeline input and a path".into());
            }
            if is_text_producer(last) {
                None
            } else {
                Some("Select-String after a command that may hand it files to read".into())
            }
        }
        "ConvertFrom-Json" => {
            // What it parses must be text, so that what it hands on is data and never a live object.
            match previous.last() {
                None => None,
                Some(last) if last == "expression" || is_text_producer(last) => None,
                Some(_) => Some("ConvertFrom-Json given objects rather than text".into()),
            }
        }
        "ConvertTo-Json" => {
            // Serializing a live object walks its properties several levels deep, which reaches a
            // process's command line (PowerShell 7) or the environment Windows PowerShell copies
            // into `StartInfo`. Data parsed from JSON text holds nothing of the kind.
            let from = previous.iter().rposition(|l| l == "convertfrom-json");
            match from {
                Some(i) if previous[i + 1..].iter().all(|l| JSON_KEEPERS.contains(&l.as_str())) => None,
                _ => Some("ConvertTo-Json of objects that were not parsed from JSON".into()),
            }
        }
        _ => None,
    }
}
