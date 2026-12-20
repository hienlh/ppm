//! Groups (session, model) rows by project, chat, model or account and shapes the answer: the top groups, the rest rolled
//! into one line, each with its tokens and its share of the weighted total.
use super::tokens::{weighted, Tokens};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One session's use of one model.
pub(crate) struct Row {
    pub session_id: String,
    pub project: String,
    pub title: Option<String>,
    pub account: String,
    pub model: String,
    pub tokens: Tokens,
    /// Messages of the whole session (the same on each of its rows).
    pub messages: u64,
    /// The caller may not see this chat: it belongs to another project. A chat grouping counts it in one line for its project,
    /// with no title, session id or account; the other groupings only add its token counts.
    pub hidden: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum By {
    Project,
    Chat,
    Model,
    Account,
}

impl By {
    pub(crate) fn parse(s: &str) -> Option<By> {
        match s {
            "project" => Some(By::Project),
            "chat" => Some(By::Chat),
            "model" => Some(By::Model),
            "account" => Some(By::Account),
            _ => None,
        }
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            By::Project => "project",
            By::Chat => "chat",
            By::Model => "model",
            By::Account => "account",
        }
    }
}

#[derive(Default)]
struct Agg {
    label: String,
    tokens: Tokens,
    weighted: f64,
    sessions: BTreeSet<String>,
    /// Weighted cost per model, to name the models a group ran on.
    models: BTreeMap<String, f64>,
    detail: Map<String, Value>,
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn share(part: f64, total: f64) -> f64 {
    if total > 0.0 { round1(part / total * 100.0) } else { 0.0 }
}

fn key_and_label(r: &Row, by: By) -> (String, String) {
    if by == By::Chat && r.hidden {
        // One line per other project; the key carries no session id.
        return (format!("project:{}", r.project), format!("{} (other project, all its chats)", r.project));
    }
    match by {
        By::Project => (r.project.clone(), r.project.clone()),
        By::Chat => (r.session_id.clone(), r.title.clone().unwrap_or_else(|| format!("(untitled) {}", r.session_id.chars().take(8).collect::<String>()))),
        By::Model => (r.model.clone(), r.model.clone()),
        By::Account => (r.account.clone(), r.account.clone()),
    }
}

fn group_json(rank: usize, key: &str, a: &Agg, total: f64) -> Value {
    let mut models: Vec<(&String, &f64)> = a.models.iter().collect();
    models.sort_by(|x, y| y.1.total_cmp(x.1));
    let mut g = json!({
        "rank": rank, "key": key, "label": a.label, "share_pct": share(a.weighted, total), "weighted": a.weighted.round() as u64,
        "tokens": a.tokens.to_json(), "sessions": a.sessions.len(),
        "models": models.into_iter().take(3).map(|(m, _)| m).collect::<Vec<_>>(),
    });
    for (k, v) in &a.detail {
        g[k] = v.clone();
    }
    g
}

pub(crate) fn breakdown(rows: &[Row], by: By, top: usize) -> Value {
    let mut groups: HashMap<String, Agg> = HashMap::new();
    let mut total = Tokens::default();
    let mut total_weighted = 0.0;
    let mut sessions = BTreeSet::new();
    let mut messages: HashMap<&str, u64> = HashMap::new();
    for r in rows {
        let w = weighted(&r.model, &r.tokens);
        let (key, label) = key_and_label(r, by);
        let a = groups.entry(key).or_default();
        a.label = label;
        a.tokens.add(&r.tokens);
        a.weighted += w;
        a.sessions.insert(r.session_id.clone());
        *a.models.entry(r.model.clone()).or_default() += w;
        if by == By::Chat {
            a.detail.insert("project".into(), json!(r.project));
            if r.hidden {
                a.detail.insert("aggregated".into(), json!(true));
            } else {
                a.detail.insert("session_id".into(), json!(r.session_id));
                a.detail.insert("account".into(), json!(r.account));
            }
        }
        total.add(&r.tokens);
        total_weighted += w;
        sessions.insert(r.session_id.as_str());
        messages.insert(r.session_id.as_str(), r.messages);
    }
    let mut ordered: Vec<(String, Agg)> = groups.into_iter().collect();
    ordered.sort_by(|a, b| b.1.weighted.total_cmp(&a.1.weighted).then_with(|| a.0.cmp(&b.0)));
    let rest = ordered.split_off(top.min(ordered.len()));
    let shown: Vec<Value> = ordered.iter().enumerate().map(|(i, (k, a))| group_json(i + 1, k, a, total_weighted)).collect();
    let other = (!rest.is_empty()).then(|| {
        let mut t = Tokens::default();
        rest.iter().for_each(|(_, a)| t.add(&a.tokens));
        let w: f64 = rest.iter().map(|(_, a)| a.weighted).sum();
        json!({"groups": rest.len(), "share_pct": share(w, total_weighted), "weighted": w.round() as u64, "tokens": t.to_json()})
    });
    json!({
        "total": {"sessions": sessions.len(), "messages": messages.values().sum::<u64>(), "tokens": total.to_json(), "weighted": total_weighted.round() as u64},
        "groups": shown,
        "other": other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, project: &str, model: &str, output: u64, cache_read: u64) -> Row {
        Row { session_id: id.into(), project: project.into(), title: Some(format!("title {id}")), account: "Main".into(), model: model.into(), tokens: Tokens { input: 0, output, cache_read, cache_write: 0 }, messages: 3, hidden: false }
    }

    #[test]
    fn a_hidden_chat_is_one_aggregated_line_for_its_project_with_no_title_id_or_account() {
        let mut other1 = row("secret-id-1", "other", "claude-opus-5-5", 10, 0);
        let mut other2 = row("secret-id-2", "other", "claude-opus-5-5", 10, 0);
        other1.hidden = true;
        other2.hidden = true;
        let rows = vec![row("mine", "alpha", "claude-opus-5-5", 1, 0), other1, other2];
        let v = breakdown(&rows, By::Chat, 10);
        let text = v.to_string();
        assert!(!text.contains("secret-id") && !text.contains("title secret"), "{text}");
        let groups = v["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2, "my chat and one line for the other project");
        let other = groups.iter().find(|g| g["aggregated"] == true).unwrap();
        assert_eq!(other["label"], "other (other project, all its chats)");
        assert_eq!(other["sessions"], 2);
        assert!(other.get("session_id").is_none() && other.get("account").is_none());
        let mine = groups.iter().find(|g| g["session_id"] == "mine").unwrap();
        assert_eq!(mine["label"], "title mine");
        // By project, the other project is a named line either way, and the total counts everything.
        assert_eq!(breakdown(&rows, By::Project, 10)["groups"].as_array().unwrap().len(), 2);
        assert_eq!(v["total"]["sessions"], 3);
    }

    #[test]
    fn groups_are_ranked_by_weighted_cost_and_the_rest_is_rolled_up() {
        let rows = vec![
            row("a", "alpha", "claude-opus-5-5", 100, 0),   // 100 output * 5 * 5 = 2500
            row("b", "beta", "claude-sonnet-5-5", 100, 0),  // 500
            row("c", "beta", "claude-sonnet-5-5", 100, 0),  // 500
            row("d", "gamma", "claude-haiku-5-5", 300, 0),  // 300 * 5 / 3 = 500
        ];
        let v = breakdown(&rows, By::Project, 2);
        let names: Vec<&str> = v["groups"].as_array().unwrap().iter().map(|g| g["label"].as_str().unwrap()).collect();
        assert_eq!(names, ["alpha", "beta"]);
        assert_eq!(v["groups"][0]["share_pct"], 62.5);
        assert_eq!(v["groups"][1]["share_pct"], 25.0);
        assert_eq!(v["groups"][1]["sessions"], 2);
        assert_eq!(v["other"]["groups"], 1);
        assert_eq!(v["other"]["share_pct"], 12.5);
        assert_eq!(v["total"]["weighted"], 4000);
        assert_eq!(v["total"]["sessions"], 4);
    }

    #[test]
    fn a_chat_group_names_the_chat_its_project_and_account() {
        let v = breakdown(&[row("abcdef123456", "alpha", "claude-opus-5-5", 1, 1000)], By::Chat, 10);
        let g = &v["groups"][0];
        assert_eq!(g["label"], "title abcdef123456");
        assert_eq!(g["session_id"], "abcdef123456");
        assert_eq!(g["project"], "alpha");
        assert_eq!(g["account"], "Main");
        assert_eq!(v["other"], Value::Null);
    }

    #[test]
    fn an_untitled_chat_is_shown_by_a_short_id_and_no_rows_gives_an_empty_answer() {
        let mut r = row("abcdef123456", "alpha", "claude-opus-5-5", 1, 1);
        r.title = None;
        assert_eq!(breakdown(&[r], By::Chat, 1)["groups"][0]["label"], "(untitled) abcdef12");
        let empty = breakdown(&[], By::Model, 10);
        assert_eq!(empty["groups"].as_array().unwrap().len(), 0);
        assert_eq!(empty["total"]["weighted"], 0);
    }

    #[test]
    fn a_chat_on_two_models_is_one_chat_group_and_two_model_groups() {
        let rows = vec![row("a", "alpha", "claude-opus-5-5", 10, 0), row("a", "alpha", "claude-sonnet-5-5", 10, 0)];
        assert_eq!(breakdown(&rows, By::Chat, 10)["groups"].as_array().unwrap().len(), 1);
        assert_eq!(breakdown(&rows, By::Model, 10)["groups"].as_array().unwrap().len(), 2);
    }
}
