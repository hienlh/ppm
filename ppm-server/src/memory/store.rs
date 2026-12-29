//! The memory store's one write path (`memory-store.ts`, `memory-file.ts`, `memory-paths.ts` of the pinned reference): every write
//! redacts secrets first, then replaces the file in one step (temp file + rename) under one lock, so two writers can never both
//! pass the same revision check. A tool may only change memories written in PPM: an imported copy would be overwritten by the next
//! sync. Archiving keeps the file. The file format is the reference's own flat frontmatter, in a fixed order.
use regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

pub(crate) const TYPES: [&str; 4] = ["user", "feedback", "project", "reference"];
/// Saved in a turn the user sent, or on a card the user pressed: the words may still be the AI's.
pub(crate) const TRUST_PERSON: &str = "person";
/// It cites a commit, tag or file that PPM found.
pub(crate) const TRUST_CHECKED: &str = "checked";
pub(crate) const TRUST_AI: &str = "ai";
const SOURCES: [&str; 4] = ["claude", "codex", "antigravity", "ppm"];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Record {
    pub id: String,
    pub scope: &'static str,
    pub name: String,
    pub description: String,
    pub ty: String,
    pub source: String,
    pub created: String,
    pub updated: String,
    pub archived: bool,
    pub origin: Option<String>,
    pub origin_hash: Option<String>,
    /// How far to believe it, decided by PPM's code (ppm/336): `person`, `checked` or `ai`. `None` on an older memory.
    pub trust: Option<String>,
    /// The chat that last wrote it, filled by the server.
    pub chat: Option<String>,
    /// The commit, tag or file the writer cited and PPM found.
    pub evidence: Option<String>,
    pub body: String,
    pub revision: String,
}

#[derive(Debug)]
pub(crate) enum Error {
    NotFound(String),
    /// The message, and the revision the memory is at now.
    Revision(String, String),
    Imported(String),
    Invalid(String),
    Io(String),
}
impl Error {
    pub(crate) fn message(&self) -> &str {
        match self {
            Error::NotFound(m) | Error::Imported(m) | Error::Invalid(m) | Error::Io(m) | Error::Revision(m, _) => m,
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e.to_string())
    }
}
type Result<T> = std::result::Result<T, Error>;

/// First 12 hex of the sha256 of the whole file: the revision a write must name to replace it.
pub(crate) fn revision_of(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..12].to_owned()
}

/// `<memory>/projects/<key>` or `<memory>/global`. A project scope needs the project path.
pub(crate) fn dir(root: &Path, scope: &str, project_path: Option<&str>) -> Result<PathBuf> {
    if scope == "global" {
        return Ok(root.join("global"));
    }
    let path = project_path.ok_or_else(|| Error::Invalid("A project memory needs a project; use scope \"global\" outside one.".into()))?;
    Ok(root.join("projects").join(super::status::project_key(path)))
}

/// Creates a project's folder with a `project.json` naming the project path, since the folder name is a hash nobody can read back.
fn ensure_dir(root: &Path, scope: &str, project_path: Option<&str>) -> Result<PathBuf> {
    let dir = dir(root, scope, project_path)?;
    fs::create_dir_all(&dir)?;
    if scope == "project" {
        let marker = dir.join("project.json");
        if !marker.exists() {
            let body = serde_json::to_string_pretty(&json!({"path": project_path.unwrap_or("")})).map_err(|e| Error::Io(e.to_string()))?;
            fs::write(marker, format!("{body}\n"))?;
        }
    }
    Ok(dir)
}

/// An id is a file name: nothing that leaves the folder or hides the file.
pub(crate) fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id.encode_utf16().count() > 200 || id.starts_with('.') || id.contains(['/', '\\', '\0']) {
        return Err(Error::Invalid(format!("\"{id}\" is not a valid memory id.")));
    }
    Ok(())
}

static LOCK: Mutex<()> = Mutex::new(());

fn stamp() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Splits off a `---` fenced frontmatter. An unclosed fence is no frontmatter: the whole file is body.
fn split(text: &str) -> (Option<Vec<&str>>, &str) {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^---[ \t]*\r?\n").unwrap());
    static CLOSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^---[ \t]*(?:\r?\n|$)").unwrap());
    let Some(open) = OPEN.find(text) else { return (None, text) };
    let rest = &text[open.end()..];
    let Some(close) = CLOSE.find(rest) else { return (None, text) };
    let lines = rest[..close.start()].split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    (Some(lines), &rest[close.end()..])
}

fn unquote(raw: &str) -> String {
    let v = raw.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        return serde_json::from_str::<String>(v).unwrap_or_else(|_| v[1..v.len() - 1].to_owned());
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].replace("''", "'");
    }
    v.to_owned()
}

/// Flat `key: value` pairs, plus the keys indented under `metadata:` (where Claude sometimes puts `type`).
fn pairs(lines: &[&str]) -> (Vec<(String, String)>, Vec<(String, String)>) {
    static KV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\s*)([A-Za-z0-9_-]+):(?:[ \t]+(.*))?$").unwrap());
    let (mut root, mut metadata) = (vec![], vec![]);
    let mut in_metadata = false;
    for line in lines {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let Some(c) = KV.captures(line) else { continue };
        let (indent, key, value) = (&c[1], c[2].to_owned(), c.get(3).map_or("", |m| m.as_str()));
        if indent.is_empty() {
            in_metadata = key == "metadata" && value.trim().is_empty();
            if !in_metadata {
                root.retain(|(k, _)| *k != key);
                root.push((key, unquote(value)));
            }
        } else if in_metadata {
            metadata.retain(|(k, _)| *k != key);
            metadata.push((key, unquote(value)));
        }
    }
    (root, metadata)
}

/// Reads one memory file. A file without frontmatter (or missing a field) still reads: the file name is its name and the first body
/// line its description. Unknown `type` → `project`, unknown or missing `source` → `ppm`.
pub(crate) fn parse(text: &str, id: &str, scope: &'static str) -> Record {
    let (lines, raw_body) = split(text.strip_prefix('\u{feff}').unwrap_or(text));
    let body = raw_body.trim_end_matches(['\r', '\n']).to_owned();
    let (root, metadata) = pairs(&lines.unwrap_or_default());
    let get = |list: &[(String, String)], key: &str| list.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let first_line = body.split('\n').map(|l| l.trim().trim_end_matches('\r')).find(|l| !l.is_empty()).unwrap_or("").to_owned();
    Record {
        id: id.to_owned(),
        scope,
        name: get(&root, "name").filter(|n| !n.is_empty()).unwrap_or_else(|| id.to_owned()),
        description: get(&root, "description").unwrap_or(first_line),
        ty: [get(&root, "type"), get(&metadata, "type")].into_iter().flatten().find(|t| TYPES.contains(&t.as_str())).unwrap_or_else(|| "project".into()),
        source: get(&root, "source").filter(|s| SOURCES.contains(&s.as_str())).unwrap_or_else(|| "ppm".into()),
        created: get(&root, "created").unwrap_or_default(),
        updated: get(&root, "updated").unwrap_or_default(),
        archived: get(&root, "archived").as_deref() == Some("true"),
        origin: get(&root, "origin"),
        origin_hash: get(&root, "origin_hash"),
        trust: get(&root, "trust").filter(|t| [TRUST_PERSON, TRUST_CHECKED, TRUST_AI].contains(&t.as_str())),
        chat: get(&root, "chat"),
        evidence: get(&root, "evidence"),
        body,
        revision: revision_of(text),
    }
}

/// A plain scalar when YAML would read it back as the same string, else a double-quoted one.
fn yaml_value(v: &str) -> String {
    static NEEDS_QUOTES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"^$",
            r#"^[\s"'#&*!|>%@`\[\]{},?:-]"#,
            r"\s$",
            r"[\r\n\t]",
            r": | #|:$",
            r"(?i)^(?:true|false|yes|no|on|off|null|~)$",
            r"(?i)^[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?$",
        ]
        .iter()
        .map(|r| Regex::new(r).unwrap())
        .collect()
    });
    if NEEDS_QUOTES.iter().any(|re| re.is_match(v)) {
        serde_json::to_string(v).unwrap()
    } else {
        v.to_owned()
    }
}

/// Writes a memory as flat frontmatter (in a fixed order) followed by its body.
fn serialize(r: &Record) -> String {
    let mut lines = vec![
        "---".to_owned(),
        format!("name: {}", yaml_value(&r.name)),
        format!("description: {}", yaml_value(&r.description)),
        format!("type: {}", r.ty),
        format!("source: {}", r.source),
        format!("created: {}", yaml_value(&r.created)),
        format!("updated: {}", yaml_value(&r.updated)),
    ];
    if r.archived {
        lines.push("archived: true".into());
    }
    if let Some(o) = &r.origin {
        lines.push(format!("origin: {}", yaml_value(o)));
    }
    for (key, value) in [("origin_hash", &r.origin_hash), ("trust", &r.trust), ("chat", &r.chat), ("evidence", &r.evidence)] {
        if let Some(value) = value {
            lines.push(format!("{key}: {}", yaml_value(value)));
        }
    }
    lines.push("---".into());
    format!("{}\n{}", lines.join("\n"), if r.body.is_empty() { String::new() } else { format!("{}\n", r.body) })
}

/// The memory file's text (`None` when there is no such file), read the way the index reads it (`bounded.rs`).
fn read_text(path: &Path) -> Result<Option<String>> {
    let Some((file, meta)) = super::bounded::open_regular(path)? else { return Ok(None) };
    Ok(Some(super::bounded::read_bounded(file, &meta)?))
}

fn read_in(dir: &Path, id: &str, scope: &'static str) -> Result<Option<Record>> {
    Ok(read_text(&dir.join(format!("{id}.md")))?.map(|text| parse(&text, id, scope)))
}

/// Replaces the file in one step, so a reader never sees half of it.
fn write_atomic(dir: &Path, r: &Record) -> Result<Record> {
    let text = serialize(r);
    let mut tmp = tempfile::Builder::new().prefix(&format!(".{}.md.", r.id)).suffix(".tmp").tempfile_in(dir)?;
    io::Write::write_all(&mut tmp, text.as_bytes())?;
    tmp.persist(dir.join(format!("{}.md", r.id))).map_err(|e| Error::Io(e.error.to_string()))?;
    Ok(parse(&text, &r.id, r.scope))
}

fn refuse_imported(existing: &Record) -> Result<()> {
    if existing.source == "ppm" {
        return Ok(());
    }
    Err(Error::Imported(format!(
        "Memory \"{}\" was copied from {}, and its next sync would overwrite any change here — save a new PPM memory instead.",
        existing.id, existing.source
    )))
}

fn check_revision(existing: &Record, expected: Option<&str>, required: bool) -> Result<()> {
    if expected.is_none() && !required {
        return Ok(());
    }
    if expected == Some(existing.revision.as_str()) {
        return Ok(());
    }
    Err(Error::Revision(
        format!(
            "Memory \"{}\" is at revision {}{}. Read it again, then write with revision {}.",
            existing.id,
            existing.revision,
            expected.map(|e| format!(", not {e}")).unwrap_or_default(),
            existing.revision
        ),
        existing.revision.clone(),
    ))
}

pub(super) fn new_id(dir: &Path) -> String {
    loop {
        let id = format!("m-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        if !dir.join(format!("{id}.md")).exists() {
            return id;
        }
    }
}

pub(crate) fn read(root: &Path, id: &str, scope: &'static str, project_path: Option<&str>) -> Result<Option<Record>> {
    check_id(id)?;
    read_in(&dir(root, scope, project_path)?, id, scope)
}

pub(crate) struct Input<'a> {
    pub id: Option<&'a str>,
    pub scope: &'static str,
    pub project_path: Option<&'a str>,
    pub name: &'a str,
    pub description: &'a str,
    pub ty: &'a str,
    pub body: &'a str,
    /// Server facts about this write, never tool arguments.
    pub chat: Option<&'a str>,
    pub by_person: bool,
    /// A citation [`super::provenance::found`] confirmed.
    pub evidence: Option<&'a str>,
}

/// A tool's write: always source `ppm`, and an update must name the revision it read.
pub(crate) fn write_tool(root: &Path, input: &Input, expected_revision: Option<&str>) -> Result<(Record, usize, bool)> {
    if let Some(id) = input.id {
        check_id(id)?;
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = ensure_dir(root, input.scope, input.project_path)?;
    let existing = input.id.map(|id| read_in(&dir, id, input.scope)).transpose()?.flatten();
    if let (Some(id), None) = (input.id, &existing) {
        return Err(Error::NotFound(format!("No memory \"{id}\" in the {} store. Omit the id to create one.", input.scope)));
    }
    if let Some(e) = &existing {
        refuse_imported(e)?;
        check_revision(e, expected_revision, true)?;
    }
    let mut redacted = 0;
    let mut clean = |text: &str| {
        let (text, n) = super::redact::clean(text);
        redacted += n;
        text
    };
    let now = stamp();
    let record = Record {
        id: input.id.map(str::to_owned).unwrap_or_else(|| new_id(&dir)),
        scope: input.scope,
        name: clean(input.name),
        description: clean(input.description),
        ty: input.ty.to_owned(),
        source: "ppm".into(),
        created: existing.as_ref().map(|e| e.created.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| now.clone()),
        updated: now,
        archived: false,
        // An update keeps where the memory came from; trust is judged again, on this write.
        origin: existing.as_ref().and_then(|e| e.origin.clone()),
        origin_hash: existing.as_ref().and_then(|e| e.origin_hash.clone()),
        trust: Some(if input.by_person { TRUST_PERSON } else if input.evidence.is_some() { TRUST_CHECKED } else { TRUST_AI }.into()),
        chat: input.chat.map(str::to_owned),
        evidence: input.evidence.map(str::to_owned),
        body: clean(input.body),
        revision: String::new(),
    };
    let written = write_atomic(&dir, &record)?;
    Ok((written, redacted, existing.is_none()))
}

/// Marks a memory archived, keeping its file.
pub(crate) fn archive_tool(root: &Path, id: &str, scope: &'static str, project_path: Option<&str>) -> Result<Record> {
    check_id(id)?;
    let dir = dir(root, scope, project_path)?;
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let existing = read_in(&dir, id, scope)?.ok_or_else(|| Error::NotFound(format!("No memory \"{id}\" in the {scope} store.")))?;
    refuse_imported(&existing)?;
    write_atomic(&dir, &Record { archived: true, updated: stamp(), ..existing })
}

/// Takes a memory out of the archive again (an Undo in Learning, ppm/154 D5), keeping its text.
pub(crate) fn unarchive_tool(root: &Path, id: &str, scope: &'static str, project_path: Option<&str>) -> Result<Record> {
    check_id(id)?;
    let dir = dir(root, scope, project_path)?;
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let existing = read_in(&dir, id, scope)?.ok_or_else(|| Error::NotFound(format!("No memory \"{id}\" in the {scope} store.")))?;
    refuse_imported(&existing)?;
    write_atomic(&dir, &Record { archived: false, updated: stamp(), ..existing })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(id: Option<&'a str>, name: &'a str, body: &'a str) -> Input<'a> {
        Input { id, scope: "global", project_path: None, name, description: "when it matters", ty: "user", body, chat: None, by_person: false, evidence: None }
    }

    /// ppm/336: trust comes from facts the server knows about this write, and archiving keeps it.
    #[test]
    fn trust_is_judged_on_each_write_and_survives_archiving() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let first = Input { chat: Some("s-1"), by_person: true, ..input(None, "N", "b") };
        let (made, ..) = write_tool(root, &first, None).unwrap();
        assert_eq!((made.trust.as_deref(), made.chat.as_deref()), (Some("person"), Some("s-1")));
        let gone = archive_tool(root, &made.id, "global", None).unwrap();
        let back = unarchive_tool(root, &made.id, "global", None).unwrap();
        for r in [&gone, &back] {
            assert_eq!((r.trust.as_deref(), r.chat.as_deref()), (Some("person"), Some("s-1")));
        }
        let cited = Input { chat: Some("s-2"), evidence: Some("commit:abc1234"), ..input(Some(&made.id), "N", "new") };
        let (next, ..) = write_tool(root, &cited, Some(&back.revision)).unwrap();
        assert_eq!((next.trust.as_deref(), next.chat.as_deref(), next.evidence.as_deref()), (Some("checked"), Some("s-2"), Some("commit:abc1234")));
        let plain = input(Some(&made.id), "N", "newer");
        let (last, ..) = write_tool(root, &plain, Some(&next.revision)).unwrap();
        assert_eq!((last.trust.as_deref(), last.chat, last.evidence), (Some("ai"), None, None));
    }

    #[test]
    fn an_update_keeps_the_origin() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let dir = ensure_dir(root, "global", None).unwrap();
        fs::write(dir.join("m-1.md"), "---\nname: N\nsource: ppm\norigin: codex:t\norigin_hash: h1\n---\nb\n").unwrap();
        let old = read(root, "m-1", "global", None).unwrap().unwrap();
        let (new, ..) = write_tool(root, &input(Some("m-1"), "N", "c"), Some(&old.revision)).unwrap();
        assert_eq!((new.origin.as_deref(), new.origin_hash.as_deref()), (Some("codex:t"), Some("h1")));
    }

    #[test]
    fn a_memory_round_trips_through_the_reference_file_format() {
        let r = Record {
            id: "m-1".into(), scope: "global", name: "true".into(), description: "a: b".into(), ty: "user".into(), source: "ppm".into(),
            created: "2026-12-01T00:00:00Z".into(), updated: "2026-12-01T00:00:00Z".into(), archived: true, origin: Some("codex:t".into()),
            origin_hash: None, trust: Some("ai".into()), chat: Some("s-1".into()), evidence: None, body: "line one\n\nline two".into(), revision: String::new(),
        };
        let text = serialize(&r);
        assert!(text.starts_with("---\nname: \"true\"\ndescription: \"a: b\"\ntype: user\nsource: ppm\ncreated: 2026-12-01T00:00:00Z"), "{text}");
        let back = parse(&text, "m-1", "global");
        assert_eq!((back.name.as_str(), back.description.as_str(), back.archived, back.origin.as_deref(), back.body.as_str()), ("true", "a: b", true, Some("codex:t"), "line one\n\nline two"));
        assert_eq!(back.revision, revision_of(&text));
    }

    #[test]
    fn a_file_without_frontmatter_reads_from_its_name_and_first_line() {
        let r = parse("\n  First thing\nmore\n", "note", "project");
        assert_eq!((r.name.as_str(), r.description.as_str(), r.ty.as_str(), r.source.as_str()), ("note", "First thing", "project", "ppm"));
        let r = parse("---\nname: x\nmetadata:\n  type: feedback\ntype: bogus\n---\nbody\n", "n", "project");
        assert_eq!(r.ty, "feedback");
        let unclosed = parse("---\nname: x\nbody", "n", "project");
        assert_eq!(unclosed.name, "n");
    }

    #[test]
    fn a_tool_write_redacts_checks_the_revision_and_refuses_imported_memories() {
        let root = tempfile::tempdir().unwrap();
        let (a, redacted, created) = write_tool(root.path(), &input(None, "Key", "api_key = abcdefgh12345678"), None).unwrap();
        assert!(created && redacted == 1 && a.body.contains("[REDACTED]") && a.id.starts_with("m-") && a.id.len() == 10);
        let stale = write_tool(root.path(), &input(Some(&a.id), "Key", "new"), Some("000000000000")).unwrap_err();
        assert!(matches!(&stale, Error::Revision(m, cur) if cur == &a.revision && m.contains("not 000000000000")), "{stale:?}");
        assert!(matches!(write_tool(root.path(), &input(Some(&a.id), "Key", "new"), None), Err(Error::Revision(..))));
        let (b, _, created) = write_tool(root.path(), &input(Some(&a.id), "Key", "new"), Some(&a.revision)).unwrap();
        assert!(!created && b.created == a.created && b.body == "new");
        assert!(matches!(write_tool(root.path(), &input(Some("m-nope"), "x", "y"), Some("x")), Err(Error::NotFound(_))));
        let imported = parse("---\nname: x\nsource: claude\n---\nb\n", "claude-1", "global");
        fs::write(root.path().join("global/claude-1.md"), serialize(&imported)).unwrap();
        assert!(matches!(write_tool(root.path(), &input(Some("claude-1"), "x", "y"), Some(&imported.revision)), Err(Error::Imported(_))));
        assert!(matches!(archive_tool(root.path(), "claude-1", "global", None), Err(Error::Imported(_))));
        let archived = archive_tool(root.path(), &a.id, "global", None).unwrap();
        assert!(archived.archived && fs::read_to_string(root.path().join(format!("global/{}.md", a.id))).unwrap().contains("archived: true"));
        for bad in ["", ".x", "a/b", "a\\b"] {
            assert!(matches!(check_id(bad), Err(Error::Invalid(_))), "{bad}");
        }
    }

    #[test]
    fn a_project_store_needs_a_project_and_names_it_in_a_marker() {
        let root = tempfile::tempdir().unwrap();
        let mut i = input(None, "P", "b");
        i.scope = "project";
        assert!(matches!(write_tool(root.path(), &i, None), Err(Error::Invalid(_))));
        i.project_path = Some("/work/app");
        let (r, ..) = write_tool(root.path(), &i, None).unwrap();
        let dir = dir(root.path(), "project", Some("/work/app")).unwrap();
        assert!(dir.join(format!("{}.md", r.id)).exists());
        assert_eq!(fs::read_to_string(dir.join("project.json")).unwrap(), "{\n  \"path\": \"/work/app\"\n}\n");
    }

    #[test]
    fn a_memory_that_is_not_a_small_regular_file_is_refused_without_holding_the_store() {
        let root = tempfile::tempdir().unwrap();
        let (a, ..) = write_tool(root.path(), &input(None, "Fine", "b"), None).unwrap();
        let global = root.path().join("global");
        // A sparse file over the limit: its size alone refuses it, nothing is read, and the file is left as it was.
        let big = fs::File::create(global.join("big.md")).unwrap();
        big.set_len(super::super::bounded::LIMIT + 1).unwrap();
        assert!(matches!(read(root.path(), "big", "global", None), Err(Error::Io(m)) if m.contains("exceeds 50 MiB")));
        assert!(matches!(write_tool(root.path(), &input(Some("big"), "x", "y"), Some("aaaaaaaaaaaa")), Err(Error::Io(_))));
        assert!(matches!(archive_tool(root.path(), "big", "global", None), Err(Error::Io(_))));
        assert_eq!(fs::metadata(global.join("big.md")).unwrap().len(), super::super::bounded::LIMIT + 1);
        // A link and a folder are no memory either; the link's target is not touched.
        #[cfg(unix)]
        {
            fs::write(root.path().join("outside.txt"), "secret").unwrap();
            std::os::unix::fs::symlink(root.path().join("outside.txt"), global.join("link.md")).unwrap();
            assert!(matches!(read(root.path(), "link", "global", None), Err(Error::Io(_))));
            assert!(matches!(archive_tool(root.path(), "link", "global", None), Err(Error::Io(_))));
            assert_eq!(fs::read_to_string(root.path().join("outside.txt")).unwrap(), "secret");
        }
        fs::create_dir(global.join("dir.md")).unwrap();
        assert!(matches!(read(root.path(), "dir", "global", None), Ok(None)));
        assert!(matches!(archive_tool(root.path(), "dir", "global", None), Err(Error::NotFound(_))));
        // The store-wide lock was never kept: an ordinary memory still reads, updates and archives.
        let (b, ..) = write_tool(root.path(), &input(Some(&a.id), "Fine", "new"), Some(&a.revision)).unwrap();
        assert_eq!(b.body, "new");
        assert!(archive_tool(root.path(), &a.id, "global", None).unwrap().archived);
    }
}
