//! Memory search for the AI's `memory_search` (`memory-search.ts`, `memory-index.ts` of the pinned reference): full-text over name,
//! description and body (bm25 weights 4, 2, 1, the query's words OR-ed, archived memories left out, scores relative to the top hit),
//! plus a per-memory share of the query's words weighted by rarity, which decides whether a result is a real match. ppm-rs has no
//! embeddings in the tool path, so the answer is always the text-only one the reference gives when no source is configured.
use regex::Regex;
use rusqlite::{params_from_iter, Connection, OpenFlags};
use std::{collections::HashMap, path::Path, sync::LazyLock};

/// Share of the query's (rarity-weighted) words a memory must hold to match on words.
const STRONG_COVERAGE: f64 = 0.3;

#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub id: String,
    pub scope: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub score: f64,
    pub strong: bool,
}

/// The query's words, folded, as FTS sees them.
fn terms(query: &str) -> Vec<String> {
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}\p{M}]+").unwrap());
    SPLIT.split(&super::index::fold(query)).filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The stores a search covers: this project's (when there is one and the scope allows it) and the global one.
pub(crate) fn find(root: &Path, project_path: Option<&str>, query: &str, scope: &str, limit: usize) -> Result<Vec<Hit>> {
    let mut keys = vec![];
    if let Some(path) = project_path.filter(|p| !p.is_empty() && scope != "global") {
        keys.push(super::status::project_key(path));
    }
    if scope != "project" {
        keys.push("global".to_owned());
    }
    search(root, &keys, query, limit)
}

/// Brings the index in line with the files, then answers. `keys` are the `project_key`s to look in.
pub(crate) fn search(root: &Path, keys: &[String], query: &str, limit: usize) -> Result<Vec<Hit>> {
    super::index::reconcile(root)?;
    let db = Connection::open_with_flags(root.join("index.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    if keys.is_empty() {
        return Ok(vec![]);
    }
    let marks = marks(keys.len());
    // Every active memory, newest first: the order a tie in score keeps.
    let mut rows: Vec<(String, String, Hit)> = vec![];
    {
        let mut q = db.prepare(&format!("SELECT project_key,id,scope,name,description,source FROM memories WHERE archived=0 AND project_key IN ({marks}) ORDER BY updated DESC, id"))?;
        let found = q.query_map(params_from_iter(keys), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, Hit { id: r.get(1)?, scope: r.get(2)?, name: r.get(3)?, description: r.get(4)?, source: r.get(5)?, score: 0.0, strong: false }))
        })?;
        for row in found {
            rows.push(row?);
        }
    }
    let all = terms(query);
    if all.is_empty() || limit == 0 {
        return Ok(vec![]);
    }
    let expression = all.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(" OR ");
    let mut text: HashMap<(String, String), f64> = HashMap::new();
    {
        let mut q = db.prepare(&format!(
            "SELECT m.project_key,m.id,bm25(memories_fts,4,2,1) AS rank FROM memories_fts JOIN memories m ON m.rid=memories_fts.rowid \
             WHERE memories_fts MATCH ? AND m.archived=0 AND m.project_key IN ({marks}) ORDER BY rank LIMIT ?"
        ))?;
        let mut args: Vec<rusqlite::types::Value> = vec![expression.into()];
        args.extend(keys.iter().map(|k| k.clone().into()));
        args.push((rows.len() as i64).into());
        let hits = q.query_map(params_from_iter(args), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?)))?;
        let hits = hits.collect::<rusqlite::Result<Vec<_>>>()?;
        let top = hits.first().map_or(0.0, |h| h.2);
        for (key, id, rank) in hits {
            text.insert((key, id), if top < 0.0 { rank / top } else { 1.0 });
        }
    }
    // The share of the query each memory holds, each word weighted by its rarity among the active memories.
    let mut unique: Vec<String> = vec![];
    for t in all.iter().map(|t| t.to_lowercase()) {
        if !unique.contains(&t) {
            unique.push(t);
        }
    }
    let total = rows.len() as f64;
    let mut held: HashMap<(String, String), f64> = HashMap::new();
    let mut weight_of_all = 0.0;
    let mut q = db.prepare(&format!(
        "SELECT m.id,m.project_key FROM memories_fts JOIN memories m ON m.rid=memories_fts.rowid WHERE memories_fts MATCH ? AND m.archived=0 AND m.project_key IN ({marks})"
    ))?;
    for term in &unique {
        let mut args: Vec<rusqlite::types::Value> = vec![format!("\"{term}\"").into()];
        args.extend(keys.iter().map(|k| k.clone().into()));
        let hits = q.query_map(params_from_iter(args), |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(0)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let weight = (1.0 + total / (hits.len() as f64 + 0.5)).ln();
        weight_of_all += weight;
        for hit in hits {
            *held.entry(hit).or_insert(0.0) += weight;
        }
    }
    let mut scored: Vec<Hit> = vec![];
    for (key, id, mut hit) in rows {
        let k = (key, id);
        let Some(f) = text.get(&k) else { continue };
        hit.score = *f;
        hit.strong = if weight_of_all > 0.0 { held.get(&k).copied().unwrap_or(0.0) / weight_of_all } else { 0.0 } >= STRONG_COVERAGE;
        scored.push(hit);
    }
    // Strong results first, then by score; the sort is stable, so equal ones keep newest-first.
    scored.sort_by(|a, b| b.strong.cmp(&a.strong).then(b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal)));
    scored.truncate(limit);
    Ok(scored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::{write_tool, Input};

    fn save(root: &Path, name: &str, description: &str, body: &str) -> String {
        write_tool(root, &Input { id: None, scope: "global", project_path: None, name, description, ty: "user", body }, None).unwrap().0.id
    }

    #[test]
    fn words_find_a_memory_and_a_query_of_unknown_words_finds_nothing_strong() {
        let root = tempfile::tempdir().unwrap();
        let deploy = save(root.path(), "Deploy restart", "how to restart the live PPM", "Never restart ppm.service from inside a chat.");
        save(root.path(), "Android emulator", "running tests on the emulator", "Use the pixel image.");
        let keys = vec!["global".to_owned()];
        let hits = search(root.path(), &keys, "restart deploy", 10).unwrap();
        assert_eq!((hits[0].id.as_str(), hits[0].strong, hits[0].score), (deploy.as_str(), true, 1.0));
        assert!(search(root.path(), &keys, "zzzz qqqq", 10).unwrap().is_empty());
        // `đ` meets `d`, and FTS syntax in a query is only text.
        let dong = save(root.path(), "đồng bộ", "dong bo memory", "x");
        assert_eq!(search(root.path(), &keys, "dong bo", 10).unwrap()[0].id, dong);
        assert!(search(root.path(), &keys, "\"restart\" AND (", 10).is_ok());
    }

    #[test]
    fn an_archived_memory_is_never_found() {
        let root = tempfile::tempdir().unwrap();
        let id = save(root.path(), "Old fact", "x", "unique-word-body");
        crate::memory::store::archive_tool(root.path(), &id, "global", None).unwrap();
        assert!(search(root.path(), &["global".to_owned()], "unique-word-body", 10).unwrap().is_empty());
    }
}
