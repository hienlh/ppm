//! A bounded, chat-bound report list. The backend uses the same source as Waiting on you.
use super::{backend::Backend, inbound::Action};
use crate::notifications::escape_html;
use serde_json::{json, Value};

const PAGE_SIZE: usize = 8;

pub fn link(base: &str, project: Option<&str>, card: Option<&str>) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    if !matches!(url.scheme(), "http" | "https") { return None; }
    url.set_path("/waiting"); url.set_query(None); url.set_fragment(None);
    if card.is_none() { url.query_pairs_mut().append_pair("kind", "reports"); }
    if let Some(project) = project { url.query_pairs_mut().append_pair("project", project); }
    if let Some(card) = card { url.query_pairs_mut().append_pair("card", card); }
    Some(url.into())
}

pub fn draw(backend: &dyn Backend, project: Option<&str>, page: usize, mint: impl Fn(Action) -> String) -> Result<(String, Value), String> {
    let reports = backend.unread_reports(project)?;
    let pages = reports.len().div_ceil(PAGE_SIZE).max(1);
    let page = page.min(pages - 1);
    let mut html = format!("<b>Unread reports · {}</b>\n{} reports", escape_html(project.unwrap_or("All projects")), reports.len());
    let mut buttons = Vec::new();
    let base = backend.waiting_base();
    for card in reports.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
        let id = card["id"].as_str().ok_or("Report has no id")?;
        let title = card["title"].as_str().unwrap_or("Report");
        let title: String = title.chars().take(150).collect();
        html.push_str(&format!("\n\n<b>{}</b>\n{}", escape_html(&title), escape_html(card["projectName"].as_str().unwrap_or("PPM"))));
        let mut row = vec![json!({"text":format!("OK (read) {}", title.chars().take(30).collect::<String>()), "callback_data":mint(Action::Report { project: project.map(str::to_owned), page, dismiss: Some(id.to_owned()) })})];
        if let Some(url) = base.as_deref().and_then(|b| link(b, card["projectName"].as_str(), Some(id))) { row.push(json!({"text":"Open in PPM","url":url})); }
        buttons.push(row);
    }
    if reports.is_empty() { html.push_str("\n\nNothing waiting."); }
    let mut paging = Vec::new();
    for (label, target) in [("Previous", page.checked_sub(1)), ("Next", (page + 1 < pages).then_some(page + 1))] {
        if let Some(target) = target { paging.push(json!({"text":label,"callback_data":mint(Action::Report { project: project.map(str::to_owned), page: target, dismiss: None })})); }
    }
    if !paging.is_empty() { buttons.push(paging); }
    if let Some(url) = base.as_deref().and_then(|b| link(b, project, None)) { buttons.push(vec![json!({"text":"Open in PPM","url":url})]); }
    Ok((html, json!({"inline_keyboard":buttons})))
}
