//! What the Assistant's tool families (schedule, git) share around a handler: who is asking, the broker, the registered
//! projects, and the reference's small output helpers (`assistant-tool-output.ts`).
use super::approval_broker::{self as broker, Ask, Verdict};
use super::private_paths::{real_or_self, resolve};
use super::project_scope::Listed;
use super::settings_route::CallRoute;
use super::settings_write::{not_approved_with, Refusal};
use crate::{api, Server};
use serde_json::Value;
use std::path::Path;

pub(crate) struct Ctx<'a> {
    pub s: &'a Server,
    pub session: &'a str,
    pub route: CallRoute,
}
impl Ctx<'_> {
    pub(crate) async fn ask(&self, ask: Ask) -> Verdict {
        broker::request(self.s, super::ASSISTANT_PROJECT, self.session, ask).await
    }
    /// Asks for `tool`; `Err` is the final "not approved" answer naming the call's own input.
    pub(crate) async fn approve(&self, tool: &'static str, input: Value, summary: Value) -> Result<(), Refusal> {
        let verdict = self.ask(Ask { tool, input: input.clone(), summary, connection_id: None, touches_private: false, always_ask: None }).await;
        match verdict {
            Verdict::Approved { .. } => Ok(()),
            _ => Err(not_approved_with(tool, &verdict, &input)),
        }
    }
    /// The same, for a family whose refusals name only `details` (not the whole input), and whose card may be a hard limit
    /// that asks even in Full mode (`always_ask`: why).
    pub(crate) async fn approve_for(&self, tool: &'static str, input: Value, summary: Value, details: Value, always_ask: Option<String>) -> Result<(), Refusal> {
        let verdict = self.ask(Ask { tool, input, summary, connection_id: None, touches_private: false, always_ask }).await;
        match verdict {
            Verdict::Approved { .. } => Ok(()),
            _ => Err(not_approved_with(tool, &verdict, &details)),
        }
    }
    /// The registered projects, the Assistant's own left out.
    pub(crate) async fn registered_projects(&self) -> Vec<Listed> {
        api::db(self.s.clone(), |db| {
            let mut st = db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
            let list = st.query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(list)
        })
        .await
        .unwrap_or_default()
    }
}

pub(crate) fn text<T>(msg: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::Text(msg.into()))
}

pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `text` cut to `max` characters, marking the cut.
pub(crate) fn clip(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max {
        return text.to_owned();
    }
    format!("{}… [{} more characters cut]", String::from_utf16_lossy(&units[..max]), units.len() - max)
}

/// `text` cut to its first `max` UTF-16 units, with no marker (`String.prototype.slice(0, max)`).
pub(crate) fn slice16(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    String::from_utf16_lossy(&units[..max.min(units.len())])
}

/// `JSON.stringify(value, null, 1)`.
pub(crate) fn pretty1(value: &Value) -> String {
    use serde::Serialize;
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    value.serialize(&mut serde_json::Serializer::with_formatter(&mut buf, fmt)).expect("serializing JSON into a vector");
    String::from_utf8(buf).expect("JSON is UTF-8")
}

/// `URLSearchParams.toString()` for one component: a space is `+`, everything but letters, digits and `*-._` is `%XX`.
pub(crate) fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"*-._".contains(&b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A whole number argument within bounds, its default when absent; None when it is malformed.
pub(crate) fn int_arg(value: Option<&Value>, fallback: i64, min: i64, max: i64) -> Option<i64> {
    match value {
        None | Some(Value::Null) => Some(fallback),
        Some(v) => v.as_f64().filter(|n| n.fract() == 0.0 && *n >= min as f64 && *n <= max as f64).map(|n| n as i64),
    }
}

/// A positive schedule id (a safe integer), or None.
pub(crate) fn id_arg(value: &Value) -> Option<i64> {
    value.as_f64().filter(|n| n.fract() == 0.0 && *n > 0.0 && *n <= 9_007_199_254_740_991.0).map(|n| n as i64)
}

/// The registered project whose folder *is* `folder` (equality, not containment), or None.
pub(crate) fn project_of_folder<'a>(folder: &str, projects: &'a [Listed]) -> Option<&'a Listed> {
    let target = real_or_self(&resolve(Path::new(folder)));
    projects.iter().find(|p| real_or_self(&resolve(Path::new(&p.path))) == target)
}

/// A JSON number the way JavaScript prints it: whole values without a fraction.
pub(crate) fn js_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clip_counts_utf16_and_marks_the_cut() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcdef", 3), "abc… [3 more characters cut]");
        assert_eq!(clip("é😀x", 2), "é\u{fffd}… [2 more characters cut]");
        assert_eq!(utf16_len("a😀"), 3);
    }

    #[test]
    fn javascript_text_helpers_match_their_originals() {
        assert_eq!(slice16("abcdef", 3), "abc");
        assert_eq!(slice16("ab", 10), "ab");
        assert_eq!(slice16("é😀", 2), "é\u{fffd}", "cut by UTF-16 units, not characters");
        assert_eq!(pretty1(&json!({"a":[1,2],"b":{"c":null},"d":[]})), "{\n \"a\": [\n  1,\n  2\n ],\n \"b\": {\n  \"c\": null\n },\n \"d\": []\n}");
        assert_eq!(form_encode("a b/c~d*e-f_g.h"), "a+b%2Fc%7Ed*e-f_g.h");
        assert_eq!(form_encode("é"), "%C3%A9");
        assert_eq!(form_encode("/w/app/sub dir"), "%2Fw%2Fapp%2Fsub+dir");
    }

    #[test]
    fn numbers_are_checked_the_way_the_reference_checks_them() {
        assert_eq!(int_arg(None, 10, 0, 50), Some(10));
        assert_eq!(int_arg(Some(&json!(null)), 10, 0, 50), Some(10));
        assert_eq!(int_arg(Some(&json!(50)), 10, 0, 50), Some(50));
        assert_eq!(int_arg(Some(&json!(5.0)), 10, 0, 50), Some(5));
        for bad in [json!(51), json!(-1), json!(1.5), json!("5"), json!(true)] {
            assert_eq!(int_arg(Some(&bad), 10, 0, 50), None, "{bad}");
        }
        assert_eq!(id_arg(&json!(7)), Some(7));
        for bad in [json!(0), json!(-3), json!(1.5), json!("7"), json!(null), json!(1e300)] {
            assert_eq!(id_arg(&bad), None, "{bad}");
        }
        assert_eq!(js_number(30.0).to_string(), "30");
        assert_eq!(js_number(0.5).to_string(), "0.5");
    }

    #[test]
    fn a_project_is_its_folder_not_a_folder_in_it() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(base.join("app/sub")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("app"), base.join("link")).unwrap();
        let list = vec![Listed { name: "app".into(), path: base.join("app").to_string_lossy().into_owned() }];
        assert!(project_of_folder(&base.join("app").to_string_lossy(), &list).is_some());
        assert!(project_of_folder(&format!("{}/app/", base.display()), &list).is_some());
        #[cfg(unix)]
        assert!(project_of_folder(&base.join("link").to_string_lossy(), &list).is_some(), "two names of one folder");
        assert!(project_of_folder(&base.join("app/sub").to_string_lossy(), &list).is_none());
        assert!(project_of_folder(&base.to_string_lossy(), &list).is_none());
    }
}
