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

#[cfg(test)]
mod tests {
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
