//! Stored comment shapes, the checks every input passes, and the owner and reviewer views.
//! Ported from `design-comment-types.ts`, `design-comment-thread-types.ts`,
//! `design-comments-store.ts` (parsing) and `design-comment-views.ts`.
use super::quote::{head, tail, units, Quote};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{collections::HashMap, sync::OnceLock};

pub const MAX_COMMENTS: usize = 500;
pub const MAX_REPLIES: usize = 100;
pub const MAX_GUEST_PER_LINK: usize = 150;
pub const MAX_GUEST: usize = 1500;
pub const GUEST_NAME: usize = 40;
pub const BODY: usize = 4000;
pub const SNIPPET: usize = 2000;
pub const CSS_PATH: usize = 512;
pub const FILE: usize = 1024;
pub const REMOVED_LINK_LABEL: &str = "Removed link";

pub fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}
macro_rules! lazy_re {
    ($name:ident, $pat:expr) => {
        pub fn $name(s: &str) -> bool {
            static R: OnceLock<Regex> = OnceLock::new();
            re(&R, $pat).is_match(s)
        }
    };
}
lazy_re!(comment_id, r"^[0-9a-f]{12}$");
lazy_re!(element_tag, r"^[a-z][a-z0-9-]{0,31}$");
lazy_re!(gen_ok, r"^[0-9a-f]{16}$");
lazy_re!(snapshot_id, r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{4}$");
lazy_re!(link_id, r"^[0-9a-f]{12}$");
lazy_re!(key_hash, r"^[0-9a-f]{64}$");
lazy_re!(
    css_path_ok,
    r"^(?:(?:#[A-Za-z][A-Za-z0-9_-]{0,63}|body|[a-z][a-z0-9-]{0,31}:nth-of-type\([1-9][0-9]{0,5}\))(?: > [a-z][a-z0-9-]{0,31}:nth-of-type\([1-9][0-9]{0,5}\)){0,5})?$"
);

/// A refusal with the status the route answers with (TS `DesignError`).
#[derive(Debug, Clone)]
pub struct Refusal {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    /// A filesystem or path-guard error rather than a decision of the comment services (a TS
    /// plain `Error`, not a `DesignError`): the reviewer routes tell those apart.
    pub plain: bool,
}
pub fn refuse(status: u16, code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal { status, code, message: message.into(), plain: false }
}
pub fn refuse_plain(status: u16, code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal { plain: true, ..refuse(status, code, message) }
}
pub fn bad_comment(m: impl Into<String>) -> Refusal {
    refuse(400, "EBADCOMMENT", m)
}
pub fn not_found() -> Refusal {
    refuse(404, "ENOENT", "Comment not found")
}
pub fn too_many(m: impl Into<String>) -> Refusal {
    refuse(409, "ETOOMANY", m)
}
pub fn not_yours() -> Refusal {
    refuse(403, "ENOTYOURS", "You can only change your own comments")
}
pub fn guest_text_is_theirs() -> Refusal {
    refuse(403, "ENOTYOURS", "A reviewer's text can only be edited by them")
}

pub fn strip_html_comments(s: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?s)<!--.*?(?:-->|\z)").replace_all(s, "").into_owned()
}
fn capped(v: Option<&Value>, max: usize) -> String {
    v.and_then(Value::as_str).map_or_else(String::new, |s| head(s, max))
}

pub fn parse_quote(v: Option<&Value>) -> Quote {
    let none = Value::Null;
    let q = v.filter(|v| v.is_object()).unwrap_or(&none);
    Quote {
        exact: head(&strip_html_comments(&capped(q.get("exact"), 320)), 160),
        prefix: tail(&strip_html_comments(&capped(q.get("prefix"), 64)), 32),
        suffix: head(&strip_html_comments(&capped(q.get("suffix"), 64)), 32),
    }
}

/// `Some(None)` for null, `Some(Some(n))` for an id, `None` for anything else.
pub fn parse_ppm_id(v: Option<&Value>) -> Option<Option<i64>> {
    match v? {
        Value::Null => Some(None),
        Value::Number(n) => {
            let f = n.as_f64()?;
            (f.fract() == 0.0 && (0.0..=2147483647.0).contains(&f)).then_some(Some(f as i64))
        }
        _ => None,
    }
}
fn parse_gen(v: Option<&Value>) -> Option<Option<String>> {
    match v? {
        Value::Null => Some(None),
        Value::String(s) if gen_ok(s) => Some(Some(s.clone())),
        _ => None,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Anchor {
    pub file: String,
    #[serde(rename = "ppmId")]
    pub ppm_id: Option<i64>,
    pub gen: Option<String>,
    pub tag: String,
    #[serde(rename = "cssPath")]
    pub css_path: String,
    pub quote: Quote,
}

pub fn parse_anchor(v: Option<&Value>) -> Option<Anchor> {
    let v = v?.as_object()?;
    let ppm_id = parse_ppm_id(v.get("ppmId"))?;
    let gen = parse_gen(v.get("gen"))?;
    let file = v.get("file").and_then(Value::as_str).unwrap_or("");
    let tag = v.get("tag").and_then(Value::as_str).unwrap_or("").to_lowercase();
    if file.is_empty() || units(file) > FILE || !element_tag(&tag) {
        return None;
    }
    let raw = capped(v.get("cssPath"), CSS_PATH);
    Some(Anchor {
        file: file.to_owned(),
        ppm_id,
        gen,
        tag,
        css_path: if css_path_ok(&raw) { raw } else { String::new() },
        quote: parse_quote(v.get("quote")),
    })
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Author {
    Owner,
    Guest {
        name: String,
        #[serde(rename = "linkId")]
        link_id: String,
        #[serde(rename = "keyHash")]
        key_hash: String,
    },
}

/// `Err` carries the message the reviewer sees.
pub fn parse_guest_name(v: Option<&Value>) -> Result<String, String> {
    let Some(s) = v.and_then(Value::as_str) else { return Err("A name is needed".into()) };
    let name: String = s
        .chars()
        .filter(|c| !(c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{61c}')))
        .collect();
    let name = name.trim_matches(super::quote::js_space).to_owned();
    let length = name.chars().count();
    if length == 0 {
        return Err("A name is needed".into());
    }
    if length > GUEST_NAME {
        return Err(format!("A name is at most {GUEST_NAME} characters"));
    }
    if reserved(&name) {
        return Err("That name is reserved".into());
    }
    Ok(name)
}
/// `"owner"` after NFKC, with format characters removed, trimmed and lowercased.
fn reserved(name: &str) -> bool {
    use icu_normalizer::ComposingNormalizerBorrowed;
    let folded: String = ComposingNormalizerBorrowed::new_nfkc()
        .normalize(name)
        .chars()
        .filter(|c| !is_format(*c))
        .collect();
    folded.trim_matches(super::quote::js_space).to_lowercase() == "owner"
}
/// `\p{Cf}`.
fn is_format(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{8e2}' | '\u{180e}'
        | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0001}' | '\u{e0020}'..='\u{e007f}')
}

#[derive(Clone, Debug, Serialize)]
pub struct Reply {
    pub id: String,
    pub body: String,
    pub author: Author,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Pinned {
    #[serde(rename = "snapshotId")]
    pub snapshot_id: String,
    #[serde(rename = "ppmId")]
    pub ppm_id: Option<i64>,
    pub gen: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Comment {
    pub id: String,
    pub file: String,
    pub anchor: Anchor,
    pub body: String,
    pub snippet: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(rename = "resolvedAt", skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(rename = "sentAt", skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replies: Option<Vec<Reply>>,
    #[serde(rename = "pinnedAnchor", skip_serializing_if = "Option::is_none")]
    pub pinned_anchor: Option<Pinned>,
}

pub fn now_iso() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}
fn iso_ok(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    (s.len() <= 40 && (s.parse::<jiff::Timestamp>().is_ok() || s.parse::<jiff::civil::DateTime>().is_ok()))
        .then(|| s.to_owned())
}
fn parse_text(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    (!s.trim_matches(super::quote::js_space).is_empty()).then(|| head(s, BODY))
}

/// `Ok(None)` when absent (the owner), `Err` when present but not an author.
fn parse_author(v: Option<&Value>) -> Result<Option<Author>, ()> {
    let Some(v) = v else { return Ok(None) };
    let o = v.as_object().ok_or(())?;
    match o.get("kind").and_then(Value::as_str) {
        Some("owner") => Ok(Some(Author::Owner)),
        Some("guest") => {
            let name = parse_guest_name(o.get("name")).map_err(|_| ())?;
            let link = o.get("linkId").and_then(Value::as_str).filter(|s| link_id(s)).ok_or(())?;
            let key = o.get("keyHash").and_then(Value::as_str).filter(|s| key_hash(s)).ok_or(())?;
            Ok(Some(Author::Guest { name, link_id: link.into(), key_hash: key.into() }))
        }
        _ => Err(()),
    }
}

fn parse_pinned(v: Option<&Value>) -> Option<Pinned> {
    let o = v?.as_object()?;
    let id = o.get("snapshotId")?.as_str().filter(|s| snapshot_id(s))?;
    Some(Pinned {
        snapshot_id: id.into(),
        ppm_id: parse_ppm_id(o.get("ppmId"))?,
        gen: parse_gen(o.get("gen"))?,
    })
}

fn parse_reply(v: &Value) -> Option<Reply> {
    let o = v.as_object()?;
    let id = o.get("id")?.as_str().filter(|s| comment_id(s))?;
    let body = parse_text(o.get("body"))?;
    let created = iso_ok(o.get("createdAt"))?;
    let author = match o.get("author") {
        None => Author::Owner,
        some => parse_author(some).ok()??,
    };
    Some(Reply {
        id: id.into(),
        body,
        author,
        updated_at: iso_ok(o.get("updatedAt")).unwrap_or_else(|| created.clone()),
        created_at: created,
    })
}

pub fn parse_stored(v: &Value) -> Option<Comment> {
    let o = v.as_object()?;
    let id = o.get("id")?.as_str().filter(|s| comment_id(s))?;
    let anchor = parse_anchor(o.get("anchor"))?;
    let created = iso_ok(o.get("createdAt"))?;
    let author = parse_author(o.get("author")).ok()?;
    let body = o.get("body")?.as_str().filter(|b| !b.trim_matches(super::quote::js_space).is_empty())?;
    let mut replies: Vec<Reply> = vec![];
    if let Some(list) = o.get("replies").and_then(Value::as_array) {
        for raw in list {
            if replies.len() >= MAX_REPLIES {
                break;
            }
            if let Some(r) = parse_reply(raw) {
                if !replies.iter().any(|x| x.id == r.id) {
                    replies.push(r);
                }
            }
        }
    }
    Some(Comment {
        id: id.into(),
        file: anchor.file.clone(),
        anchor,
        body: head(body, BODY),
        snippet: o.get("snippet").and_then(Value::as_str).map(|s| head(s, SNIPPET)),
        updated_at: iso_ok(o.get("updatedAt")).unwrap_or_else(|| created.clone()),
        created_at: created,
        resolved_at: iso_ok(o.get("resolvedAt")),
        sent_at: iso_ok(o.get("sentAt")),
        author,
        replies: (!replies.is_empty()).then_some(replies),
        pinned_anchor: parse_pinned(o.get("pinnedAnchor")),
    })
}

/// A reviewer: their link and the hash of their browser key.
#[derive(Clone, Debug)]
pub struct Guest {
    pub link_id: String,
    pub key_hash: String,
}
/// Who is making a change; a reviewer's `name` is needed only to write something new.
#[derive(Clone, Debug)]
pub enum Actor {
    Owner,
    Guest { who: Guest, name: Option<String> },
}

pub fn is_owner_entry(a: &Option<Author>) -> bool {
    matches!(a, None | Some(Author::Owner))
}
pub fn is_mine(a: &Option<Author>, who: &Guest) -> bool {
    matches!(a, Some(Author::Guest { link_id, key_hash, .. }) if *link_id == who.link_id && *key_hash == who.key_hash)
}
pub fn visible_to_link(a: &Option<Author>, link: &str) -> bool {
    matches!(a, Some(Author::Guest { link_id, .. }) if link_id == link)
}
pub fn guest_may_delete_root(c: &Comment, who: &Guest) -> bool {
    is_mine(&c.author, who) && c.replies.as_ref().is_none_or(Vec::is_empty)
}
pub fn count_guest_entries(all: &[Comment], link: Option<&str>) -> usize {
    let counts = |a: &Option<Author>| matches!(a, Some(Author::Guest { link_id, .. }) if link.is_none_or(|l| l == link_id));
    all.iter()
        .map(|c| usize::from(counts(&c.author)) + c.replies.iter().flatten().filter(|r| counts(&Some(r.author.clone()))).count())
        .sum()
}
pub fn quota_refusal(all: &[Comment], author: &Option<Author>, thread: Option<&Comment>) -> Option<String> {
    if thread.is_some_and(|t| t.replies.as_ref().map_or(0, Vec::len) >= MAX_REPLIES) {
        return Some(format!("A thread holds at most {MAX_REPLIES} replies"));
    }
    if let Some(Author::Guest { link_id, .. }) = author {
        if count_guest_entries(all, Some(link_id)) >= MAX_GUEST_PER_LINK {
            return Some(format!("A share link holds at most {MAX_GUEST_PER_LINK} comments and replies"));
        }
        if count_guest_entries(all, None) >= MAX_GUEST {
            return Some(format!("A design holds at most {MAX_GUEST} reviewer comments and replies"));
        }
        return None;
    }
    if thread.is_none() && all.iter().filter(|c| is_owner_entry(&c.author)).count() >= MAX_COMMENTS {
        return Some(format!("A design holds at most {MAX_COMMENTS} comments; delete resolved ones first"));
    }
    None
}

fn owner_author(a: &Option<Author>, labels: &HashMap<String, String>) -> Value {
    match a {
        Some(Author::Guest { name, link_id, .. }) => json!({
            "kind":"guest","name":name,"linkId":link_id,
            "linkLabel":labels.get(link_id).map_or(REMOVED_LINK_LABEL,|s| s.as_str())}),
        _ => json!({"kind":"owner"}),
    }
}
fn guest_author(a: &Option<Author>) -> Value {
    match a {
        Some(Author::Guest { name, .. }) => json!({"kind":"guest","name":name}),
        _ => json!({"kind":"owner"}),
    }
}

/// The owner's view: every field but the key hash, each guest's link by its label.
pub fn owner_view(c: &Comment, labels: &HashMap<String, String>) -> Value {
    let mut v = serde_json::to_value(c).unwrap();
    let o = v.as_object_mut().unwrap();
    o.insert("author".into(), owner_author(&c.author, labels));
    let replies: Vec<Value> = c.replies.iter().flatten().map(|r| {
        json!({"id":r.id,"body":r.body,"author":owner_author(&Some(r.author.clone()),labels),
               "createdAt":r.created_at,"updatedAt":r.updated_at})
    }).collect();
    o.insert("replies".into(), Value::Array(replies));
    v
}

pub struct LinkRef<'a> {
    pub id: &'a str,
    pub snapshot_id: &'a str,
}

/// A reviewer's view of one thread, built field by field.
pub fn guest_view(c: &Comment, link: &LinkRef, key: &str) -> Value {
    let who = Guest { link_id: link.id.into(), key_hash: key.into() };
    let pinned = c.pinned_anchor.as_ref().filter(|p| p.snapshot_id == link.snapshot_id);
    let mut anchor = serde_json::to_value(&c.anchor).unwrap();
    anchor["ppmId"] = pinned.and_then(|p| p.ppm_id).map_or(Value::Null, Value::from);
    anchor["gen"] = pinned.and_then(|p| p.gen.clone()).map_or(Value::Null, Value::from);
    let mut o = Map::new();
    o.insert("id".into(), c.id.clone().into());
    o.insert("file".into(), c.file.clone().into());
    o.insert("anchor".into(), anchor);
    o.insert("body".into(), c.body.clone().into());
    o.insert("createdAt".into(), c.created_at.clone().into());
    o.insert("updatedAt".into(), c.updated_at.clone().into());
    o.insert("author".into(), guest_author(&c.author));
    o.insert("mine".into(), is_mine(&c.author, &who).into());
    o.insert(
        "replies".into(),
        c.replies.iter().flatten().map(|r| {
            let a = Some(r.author.clone());
            json!({"id":r.id,"body":r.body,"author":guest_author(&a),"createdAt":r.created_at,
                   "updatedAt":r.updated_at,"mine":is_mine(&a,&who)})
        }).collect(),
    );
    if let Some(r) = &c.resolved_at {
        o.insert("resolvedAt".into(), r.clone().into());
    }
    Value::Object(o)
}

pub fn guest_threads(all: &[Comment], link: &LinkRef, key: &str) -> Vec<Value> {
    all.iter().filter(|c| visible_to_link(&c.author, link.id)).map(|c| guest_view(c, link, key)).collect()
}
