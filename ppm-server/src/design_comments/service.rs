//! The comment services: roots, replies, and the element facts a comment may carry.
//! Ported from `design-comments.service.ts`, `design-comment-replies.service.ts` and
//! `design-comment-element-context.ts`.
//!
//! The snippet and quote that reach a prompt are always taken from the design's source file,
//! never from the request: the page can say anything about itself.
use super::{
    html_source::{self, MAX_BYTES},
    model::*,
    quote::{dice, element_source_range, head, resolve_anchor, units, AnchorLike, Candidate, Quote, Resolution},
    store::{self, read_comments, with_design, write_comments},
};
use crate::{design_share::links, files::project::Project, Server};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

type Res<T> = Result<T, Refusal>;
pub type Recheck = Box<dyn FnOnce(&Server) -> Res<()> + Send>;

#[derive(Default)]
pub struct Opts {
    pub actor: Option<Actor>,
    /// Runs once the design lock is held, before anything is read or written; an `Err` refuses
    /// the change (a reviewer's link may have been revoked while the write queued).
    pub recheck: Option<Recheck>,
    /// The snapshot a reviewer's page showed: required for a reviewer, refused for the owner.
    pub source: Option<String>,
}

pub struct Context {
    pub snippet: Option<String>,
    pub quote: Quote,
}

fn raw(v: &Value) -> Res<&serde_json::Map<String, Value>> {
    v.as_object().ok_or_else(|| bad_comment("Expected a JSON object"))
}
fn parse_body(v: Option<&Value>, required: bool) -> Res<Option<String>> {
    if v.is_none() && !required {
        return Ok(None);
    }
    let s = v.and_then(Value::as_str).map(|s| s.trim_matches(super::quote::js_space)).filter(|s| !s.is_empty());
    let (Some(trimmed), Some(full)) = (s, v.and_then(Value::as_str)) else {
        return Err(bad_comment("A comment needs some text"));
    };
    if units(full) > BODY {
        return Err(bad_comment(format!("A comment is at most {BODY} characters")));
    }
    Ok(Some(trimmed.to_owned()))
}
fn guest_of(actor: &Option<Actor>) -> Res<Option<Guest>> {
    match actor {
        None | Some(Actor::Owner) => Ok(None),
        Some(Actor::Guest { who, .. }) => {
            if !link_id(&who.link_id) || !key_hash(&who.key_hash) {
                return Err(bad_comment("Invalid reviewer"));
            }
            Ok(Some(who.clone()))
        }
    }
}
fn new_author(actor: &Option<Actor>) -> Res<Author> {
    match actor {
        None | Some(Actor::Owner) => Ok(Author::Owner),
        Some(Actor::Guest { who, name }) => {
            let who = guest_of(actor)?.unwrap_or_else(|| who.clone());
            let name = parse_guest_name(name.as_ref().map(|n| Value::String(n.clone())).as_ref()).map_err(bad_comment)?;
            Ok(Author::Guest { name, link_id: who.link_id, key_hash: who.key_hash })
        }
    }
}
fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
}
fn parse_anchor_input(input: &serde_json::Map<String, Value>) -> Res<Anchor> {
    let anchor = parse_anchor(input.get("anchor")).ok_or_else(|| bad_comment("Invalid element anchor"))?;
    if input.get("file").is_some_and(|f| f.as_str() != Some(anchor.file.as_str())) {
        return Err(bad_comment("file does not match the anchor"));
    }
    Ok(anchor)
}

// ---- element context -------------------------------------------------------

fn preview_denied() -> Refusal {
    refuse_plain(403, "EFAIL", "Preview path is not allowed")
}

/// Directory and relative path of the HTML file a comment is on: the live design folder, or
/// the named snapshot's copy of it.
fn comment_file(
    s: &Server,
    project: &str,
    slug: &str,
    dir: &Path,
    file: &str,
    snapshot: Option<&str>,
) -> Res<(std::path::PathBuf, String)> {
    let lower = file.to_ascii_lowercase();
    if !(lower.ends_with(".html") || lower.ends_with(".htm")) || file.starts_with('/') || file.split('/').any(|p| p == "..") {
        return Err(refuse(400, "EBADFILE", "A comment must be on an HTML file of the design"));
    }
    if file.contains(['\\', '\0', ':']) {
        return Err(preview_denied());
    }
    let base = match snapshot {
        None => dir.to_path_buf(),
        Some(id) => links::pin(s, project, slug, id)
            .ok_or_else(|| refuse(404, "ENOENT", "That version of the design no longer exists"))?
            .files,
    };
    let parts: Vec<&str> = file.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.is_empty() || parts.iter().any(|p| p.starts_with('.')) {
        return Err(preview_denied());
    }
    Ok((base, parts.join("/")))
}

/// The file's text without its BOM and its `gen`; `None` when it is not UTF-8 or too large to
/// have ids, which leaves only the quote.
fn read_source(s: &Server, base: &Path, rel: &str) -> Res<Option<(String, String)>> {
    let root = Project::open(base.to_path_buf(), &s.home, rel, s.protected.clone())?.confined();
    let file = root.file(rel)?;
    if file.metadata()?.len() > MAX_BYTES as u64 {
        return Ok(None);
    }
    let mut bytes = vec![];
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let Ok(text) = String::from_utf8(bytes) else { return Ok(None) };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
    let gen = format!("{:x}", Sha256::digest(text.as_bytes()))[..16].to_owned();
    Ok(Some((text, gen)))
}

pub fn cap_snippet(markup: &str) -> String {
    let clean = strip_html_comments(markup);
    if units(&clean) <= SNIPPET {
        clean
    } else {
        format!("{}…", head(&clean, SNIPPET - 1))
    }
}

/// A non-null `snippet` means the anchor's `ppmId` and `gen` were confirmed against the file
/// read (the live one, or the named snapshot's).
pub fn element_context(s: &Server, project: &str, slug: &str, dir: &Path, anchor: &Anchor, snapshot: Option<&str>) -> Res<Context> {
    let (base, rel) = comment_file(s, project, slug, dir, &anchor.file, snapshot)?;
    let unconfirmed = || Context { snippet: None, quote: anchor.quote.clone() };
    let Some((text, gen)) = read_source(s, &base, &rel)? else { return Ok(unconfirmed()) };
    let Some(id) = anchor.ppm_id.filter(|_| anchor.gen.as_deref() == Some(gen.as_str())) else {
        return Ok(unconfirmed());
    };
    let html = html_source::parse(&text);
    match element_source_range(&html, &text, id) {
        Some(r) if r.tag == anchor.tag => Ok(Context { snippet: Some(cap_snippet(&text[r.start..r.end])), quote: r.quote }),
        _ => Ok(unconfirmed()),
    }
}

/// Checks that the element at `next` under the file's current gen is plausibly the one `stored`
/// was made on. Returns the new snippet; 409 otherwise.
fn validate_reanchor(s: &Server, project: &str, slug: &str, dir: &Path, stored: &Anchor, ppm_id: i64, gen: &str) -> Res<String> {
    let no = |why: &str| refuse(409, "EANCHOR", format!("Cannot move this comment: {why}"));
    let (base, rel) = comment_file(s, project, slug, dir, &stored.file, None)?;
    let source = read_source(s, &base, &rel)?;
    let Some((text, current)) = source.filter(|(_, g)| g == gen) else {
        return Err(no("the file has changed since the canvas loaded it"));
    };
    let html = html_source::parse(&text);
    let range = element_source_range(&html, &text, ppm_id)
        .filter(|r| r.tag == stored.tag)
        .ok_or_else(|| no("there is no matching element at that position"))?;
    let candidate = Candidate { ppm_id: Some(ppm_id), tag: range.tag.clone(), css_path: String::new(), quote: range.quote.clone() };
    let probe = AnchorLike { ppm_id: None, gen: stored.gen.as_deref(), tag: &stored.tag, css_path: &stored.css_path, quote: &stored.quote };
    if !matches!(resolve_anchor(&probe, &[candidate], Some(&current)), Resolution::Reanchored(_)) {
        return Err(no("that element's text does not match the comment's"));
    }
    let _ = dice;
    Ok(cap_snippet(&text[range.start..range.end]))
}

// ---- roots -----------------------------------------------------------------

pub async fn list_comments(s: &Server, project: &str, slug: &str) -> Res<Vec<Comment>> {
    let (server, project, slug) = (s.clone(), project.to_owned(), slug.to_owned());
    tokio::task::spawn_blocking(move || {
        let dir = store::resolve_design_dir(&server, &project, &slug)?;
        read_comments(&server, &dir)
    })
    .await
    .map_err(|e| refuse(500, "EFAIL", e.to_string()))?
}

/// The server-built context for an element, saving nothing ("Send to AI" on one element).
pub async fn preview_element_context(s: &Server, project: &str, slug: &str, input: Value) -> Res<Value> {
    let anchor = parse_anchor_input(raw(&input)?)?;
    let (server, project, slug) = (s.clone(), project.to_owned(), slug.to_owned());
    tokio::task::spawn_blocking(move || {
        let dir = store::resolve_design_dir(&server, &project, &slug)?;
        let c = element_context(&server, &project, &slug, &dir, &anchor, None)?;
        Ok(json!({"snippet":c.snippet,"quote":c.quote}))
    })
    .await
    .map_err(|e| refuse(500, "EFAIL", e.to_string()))?
}

pub async fn add_comment(s: &Server, project: &str, slug: &str, input: Value, opts: Opts) -> Res<Comment> {
    let input = raw(&input)?.clone();
    let anchor = parse_anchor_input(&input)?;
    let body = parse_body(input.get("body"), true)?.unwrap();
    let author = new_author(&opts.actor)?;
    let guest = matches!(author, Author::Guest { .. });
    if guest && opts.source.is_none() {
        return Err(bad_comment("A reviewer's comment needs the snapshot it was made on"));
    }
    if !guest && opts.source.is_some() {
        return Err(bad_comment("Only a reviewer's comment is pinned to a snapshot"));
    }
    let (p, sl) = (project.to_owned(), slug.to_owned());
    let Opts { recheck, source, .. } = opts;
    let comment = with_design(s, project, slug, move |s, dir| {
        if let Some(check) = recheck {
            check(s)?;
        }
        let mut comments = read_comments(s, dir)?;
        if let Some(why) = quota_refusal(&comments, &Some(author.clone()), None) {
            return Err(too_many(why));
        }
        let ctx = element_context(s, &p, &sl, dir, &anchor, source.as_deref())?;
        let now = now_iso();
        let mut created = Comment {
            id: new_id(),
            file: anchor.file.clone(),
            anchor: Anchor { quote: ctx.quote, ..anchor.clone() },
            body,
            snippet: ctx.snippet.clone(),
            created_at: now.clone(),
            updated_at: now,
            resolved_at: None,
            sent_at: None,
            author: None,
            replies: None,
            pinned_anchor: None,
        };
        if let (true, Some(snapshot_id)) = (guest, source) {
            created.author = Some(author);
            let confirmed = ctx.snippet.is_some();
            created.pinned_anchor = Some(Pinned {
                snapshot_id,
                ppm_id: anchor.ppm_id.filter(|_| confirmed),
                gen: anchor.gen.clone().filter(|_| confirmed),
            });
        }
        comments.push(created.clone());
        write_comments(s, dir, &comments)?;
        Ok(created)
    })
    .await?;
    store::changed(s, project, slug).await;
    Ok(comment)
}

/// `body`, `resolved`, `sent` and `anchor` (`{ppmId, gen}` the canvas found the element under,
/// re-validated against the source). A reviewer may send `body` only, on their own root; the
/// owner may send anything but `body` on a reviewer's root.
pub async fn update_comment(s: &Server, project: &str, slug: &str, id: &str, patch: Value, opts: Opts) -> Res<Comment> {
    if !comment_id(id) {
        return Err(not_found());
    }
    let patch = raw(&patch)?.clone();
    let guest = guest_of(&opts.actor)?;
    let body = parse_body(patch.get("body"), false)?;
    let resolved = match patch.get("resolved") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(bad_comment("resolved must be true or false")),
    };
    let sent = patch.get("sent").cloned();
    if sent.as_ref().is_some_and(|v| v != &Value::Bool(true)) {
        return Err(bad_comment("sent can only be true"));
    }
    let mut mv: Option<(i64, String)> = None;
    if let Some(a) = patch.get("anchor") {
        let empty = serde_json::Map::new();
        let a = a.as_object().unwrap_or(&empty);
        let id = parse_ppm_id(a.get("ppmId")).flatten();
        match (id, a.get("gen").and_then(Value::as_str).filter(|g| gen_ok(g))) {
            (Some(id), Some(gen)) => mv = Some((id, gen.to_owned())),
            _ => return Err(bad_comment("Invalid anchor update")),
        }
    }
    if body.is_none() && resolved.is_none() && sent.is_none() && mv.is_none() {
        return Err(bad_comment("Nothing to update"));
    }
    if guest.is_some() && (resolved.is_some() || sent.is_some() || mv.is_some()) {
        return Err(refuse(403, "ENOTALLOWED", "A reviewer can only edit the text of their comment"));
    }
    let (p, sl, id) = (project.to_owned(), slug.to_owned(), id.to_owned());
    let recheck = opts.recheck;
    let updated = with_design(s, project, slug, move |s, dir| {
        if let Some(check) = recheck {
            check(s)?;
        }
        let mut comments = read_comments(s, dir)?;
        let at = comments
            .iter()
            .position(|c| c.id == id && guest.as_ref().is_none_or(|g| visible_to_link(&c.author, &g.link_id)))
            .ok_or_else(not_found)?;
        let current = comments[at].clone();
        if guest.as_ref().is_some_and(|g| !is_mine(&current.author, g)) {
            return Err(not_yours());
        }
        if guest.is_none() && body.is_some() && !is_owner_entry(&current.author) {
            return Err(guest_text_is_theirs());
        }
        let now = now_iso();
        let mut next = Comment { updated_at: now.clone(), ..current };
        if let Some(b) = body {
            next.body = b;
        }
        if resolved == Some(true) && next.resolved_at.is_none() {
            next.resolved_at = Some(now.clone());
        }
        if resolved == Some(false) {
            next.resolved_at = None;
        }
        if sent.is_some() {
            next.sent_at = Some(now);
        }
        if let Some((ppm_id, gen)) = mv {
            next.snippet = Some(validate_reanchor(s, &p, &sl, dir, &next.anchor, ppm_id, &gen)?);
            next.anchor = Anchor { ppm_id: Some(ppm_id), gen: Some(gen), ..next.anchor };
        }
        comments[at] = next.clone();
        write_comments(s, dir, &comments)?;
        Ok(next)
    })
    .await?;
    store::changed(s, project, slug).await;
    Ok(updated)
}

/// The owner deletes any thread; a reviewer only their own, and only while it has no replies.
pub async fn delete_comment(s: &Server, project: &str, slug: &str, id: &str, opts: Opts) -> Res<()> {
    if !comment_id(id) {
        return Err(not_found());
    }
    let guest = guest_of(&opts.actor)?;
    let (id, recheck) = (id.to_owned(), opts.recheck);
    with_design(s, project, slug, move |s, dir| {
        if let Some(check) = recheck {
            check(s)?;
        }
        let comments = read_comments(s, dir)?;
        let target = comments
            .iter()
            .find(|c| c.id == id && guest.as_ref().is_none_or(|g| visible_to_link(&c.author, &g.link_id)))
            .ok_or_else(not_found)?;
        if let Some(g) = &guest {
            if !is_mine(&target.author, g) {
                return Err(not_yours());
            }
            if !guest_may_delete_root(target, g) {
                return Err(refuse(409, "EHASREPLIES", "This comment has replies, so it can no longer be deleted; edit it instead"));
            }
        }
        let rest: Vec<Comment> = comments.iter().filter(|c| c.id != id).cloned().collect();
        write_comments(s, dir, &rest)
    })
    .await?;
    store::changed(s, project, slug).await;
    Ok(())
}

// ---- replies ---------------------------------------------------------------

/// Runs `change` on one thread under the lock and writes the result back.
async fn change_thread<T: Send + 'static>(
    s: &Server,
    project: &str,
    slug: &str,
    thread_id: &str,
    guest: Option<Guest>,
    recheck: Option<Recheck>,
    change: impl FnOnce(&Comment, &[Comment]) -> Res<(Comment, T)> + Send + 'static,
) -> Res<T> {
    let id = thread_id.to_owned();
    let out = with_design(s, project, slug, move |s, dir| {
        if let Some(check) = recheck {
            check(s)?;
        }
        let mut comments = read_comments(s, dir)?;
        let at = comments
            .iter()
            .position(|c| c.id == id && guest.as_ref().is_none_or(|g| visible_to_link(&c.author, &g.link_id)))
            .ok_or_else(not_found)?;
        let (thread, result) = change(&comments[at], &comments)?;
        comments[at] = thread;
        write_comments(s, dir, &comments)?;
        Ok(result)
    })
    .await?;
    store::changed(s, project, slug).await;
    Ok(out)
}
fn not_found_if_bad(ids: &[&str]) -> Res<()> {
    if ids.iter().any(|i| !comment_id(i)) {
        return Err(not_found());
    }
    Ok(())
}
fn find_reply<'a>(t: &'a Comment, id: &str) -> Res<&'a Reply> {
    t.replies.iter().flatten().find(|r| r.id == id).ok_or_else(not_found)
}

/// `{ body }`. Answers the thread as it now stands.
pub async fn add_reply(s: &Server, project: &str, slug: &str, thread_id: &str, input: Value, opts: Opts) -> Res<Comment> {
    not_found_if_bad(&[thread_id])?;
    let body = parse_body(raw(&input)?.get("body"), true)?.unwrap();
    let author = new_author(&opts.actor)?;
    let guest = guest_of(&opts.actor)?;
    change_thread(s, project, slug, thread_id, guest, opts.recheck, move |thread, all| {
        if let Some(why) = quota_refusal(all, &Some(author.clone()), Some(thread)) {
            return Err(too_many(why));
        }
        let now = now_iso();
        let reply = Reply { id: new_id(), body, author, created_at: now.clone(), updated_at: now };
        let mut next = thread.clone();
        next.replies.get_or_insert_with(Vec::new).push(reply);
        Ok((next.clone(), next))
    })
    .await
}

/// `{ body }`, on a reply the actor wrote.
pub async fn update_reply(s: &Server, project: &str, slug: &str, thread_id: &str, reply_id: &str, input: Value, opts: Opts) -> Res<Comment> {
    not_found_if_bad(&[thread_id, reply_id])?;
    let body = parse_body(raw(&input)?.get("body"), true)?.unwrap();
    let guest = guest_of(&opts.actor)?;
    let (rid, g) = (reply_id.to_owned(), guest.clone());
    change_thread(s, project, slug, thread_id, guest, opts.recheck, move |thread, _| {
        let current = find_reply(thread, &rid)?;
        let owned = Some(current.author.clone());
        if g.as_ref().is_some_and(|g| !is_mine(&owned, g)) {
            return Err(not_yours());
        }
        if g.is_none() && !is_owner_entry(&owned) {
            return Err(guest_text_is_theirs());
        }
        let mut next = thread.clone();
        for r in next.replies.iter_mut().flatten().filter(|r| r.id == rid) {
            r.body = body.clone();
            r.updated_at = now_iso();
        }
        Ok((next.clone(), next))
    })
    .await
}

/// The owner deletes any reply; a reviewer only their own.
pub async fn delete_reply(s: &Server, project: &str, slug: &str, thread_id: &str, reply_id: &str, opts: Opts) -> Res<Comment> {
    not_found_if_bad(&[thread_id, reply_id])?;
    let guest = guest_of(&opts.actor)?;
    let (rid, g) = (reply_id.to_owned(), guest.clone());
    change_thread(s, project, slug, thread_id, guest, opts.recheck, move |thread, _| {
        let current = find_reply(thread, &rid)?;
        if g.as_ref().is_some_and(|g| !is_mine(&Some(current.author.clone()), g)) {
            return Err(not_yours());
        }
        let mut next = thread.clone();
        let rest: Vec<Reply> = thread.replies.iter().flatten().filter(|r| r.id != rid).cloned().collect();
        next.replies = (!rest.is_empty()).then_some(rest);
        Ok((next.clone(), next))
    })
    .await
}

/// Deletes every thread reviewers on `link` started, replies included; answers how many went.
/// Works for a link whose row is already gone. Nothing is written, and no event sent, when
/// there were none.
pub async fn delete_threads_of_link(s: &Server, project: &str, slug: &str, link: &str) -> Res<usize> {
    if !link_id(link) {
        return Err(not_found());
    }
    let link = link.to_owned();
    let removed = with_design(s, project, slug, move |s, dir| {
        let comments = read_comments(s, dir)?;
        let rest: Vec<Comment> = comments.iter().filter(|c| !visible_to_link(&c.author, &link)).cloned().collect();
        if rest.len() != comments.len() {
            write_comments(s, dir, &rest)?;
        }
        Ok(comments.len() - rest.len())
    })
    .await?;
    if removed > 0 {
        store::changed(s, project, slug).await;
    }
    Ok(removed)
}
