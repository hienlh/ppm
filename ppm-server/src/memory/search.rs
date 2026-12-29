//! Hybrid memory search. The score merges two rankings by place (reciprocal rank fusion): meaning (the
//! cosine of the note's closest current-model, current-revision vector) and words (BM25), each giving
//! `1 / (RANK_OFFSET + place)`; a note missing from a ranking gets nothing from it. Without an embedding
//! source the score is full-text BM25 (weights 4, 2, 1, normalized to the top hit). `FILLER_WORDS` are
//! left out of the query in both cases.
//!
//! Strength (`strong` vs `weak`), see `is_strong`: a result is a clear match when it holds
//! `STRONG_COVERAGE` of the rarity-weighted query words and also stands `SUPPORT_Z` above the store's
//! similarity, or stands `STRONG_Z` above it on meaning alone. A z score needs `MIN_VECTORS_FOR_Z = 20`
//! current vectors and `sd > 0`; without one the words decide.
//!
//! Strong results sort first, then score descending, with stable ties keeping newest-first
//! (`updated DESC, id`). Archived memories and stale-revision vectors are excluded.

use regex::Regex;
use rusqlite::{params_from_iter, Connection, OpenFlags};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::LazyLock,
};

/// How flat the merged ranking is: the first place gives 1/10, the second 1/11.
const RANK_OFFSET: f64 = 10.0;
/// Share of the query's (rarity-weighted) words a memory must hold to match on words.
pub(crate) const STRONG_COVERAGE: f64 = 0.7;
/// How far above the store's similarity such a memory must also stand, when it has a vector.
pub(crate) const SUPPORT_Z: f64 = 1.5;
/// Standing this far above the store is a match on meaning alone.
pub(crate) const STRONG_Z: f64 = 5.5;

/// Whether a result answers the query clearly, or is only the closest the store has.
fn is_strong(coverage: f64, z: Option<f64>) -> bool {
    match z {
        Some(z) => z >= STRONG_Z || (coverage >= STRONG_COVERAGE && z >= SUPPORT_Z),
        None => coverage >= STRONG_COVERAGE,
    }
}
/// A new memory this close to a stored one is taken for the same fact. Measured on 553 PPM memories: 8 pairs reach it,
/// some true copies and some neighbours on one subject, so the writer may insist (ppm/336).
pub(crate) const DUPLICATE_COSINE: f64 = 0.96;

#[derive(Debug, PartialEq)]
pub(crate) struct Similar {
    pub id: String,
    pub scope: String,
    pub name: String,
}

/// PPM memories a new one named `name` would repeat: the same name, or a whole-note vector at [`DUPLICATE_COSINE`].
/// Copies from another AI are left out: they cannot be updated.
pub(crate) fn similar(root: &Path, keys: &[String], name: &str, vector: Option<(String, Vec<f32>)>) -> Result<Vec<Similar>> {
    super::index::reconcile(root)?;
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let db = Connection::open_with_flags(root.join("index.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let mut close: HashMap<(String, String), f64> = HashMap::new();
    if let Some((model, query)) = vector {
        for v in super::index::get_vectors(&db, keys, &model)? {
            close.insert((v.project_key, v.id), cosine(&query, &v.vector));
        }
    }
    let wanted = super::index::fold(name.trim()).to_lowercase();
    let mut found: Vec<(f64, Similar)> = super::index::list_active(&db, keys)?
        .into_iter()
        .filter(|r| r.source == "ppm")
        .filter_map(|r| {
            let same = super::index::fold(r.name.trim()).to_lowercase() == wanted;
            let near = close.get(&(r.project_key.clone(), r.id.clone())).copied().unwrap_or(0.0);
            let score = if same { 2.0 } else { near };
            (score >= DUPLICATE_COSINE).then(|| (score, Similar { id: r.id, scope: r.scope, name: r.name }))
        })
        .collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(found.into_iter().take(3).map(|f| f.1).collect())
}

/// Characters of a long note's matching part a result shows.
pub(crate) const PASSAGE_SHOWN: usize = 300;
/// Below this many vectors a z-score says nothing; meaning alone then never makes a strong match.
pub(crate) const MIN_VECTORS_FOR_Z: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchMode {
    Hybrid,
    Text,
}

impl SearchMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SearchMode::Hybrid => "hybrid",
            SearchMode::Text => "text",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub id: String,
    pub scope: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub score: f64,
    pub strong: bool,
    /// The share of the query's words held.
    pub coverage: f64,
    /// How far the meaning stands out, over each note's closest vector. Support for `strong` is judged on the whole
    /// note's vector instead; this value counts there only from `STRONG_Z`.
    pub z: Option<f64>,
    /// The part of a long note that is closest to the query.
    pub passage: Option<Passage>,
}

#[derive(Debug, Clone)]
pub(crate) struct Passage {
    /// Where it starts in the body, as `memory_read` counts.
    pub offset: usize,
    pub text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct SearchResponse {
    pub mode: SearchMode,
    pub reason: Option<String>,
    pub results: Vec<Hit>,
}

/// Vietnamese and English words that carry no subject: a question is full of them and every note holds some.
static FILLER_WORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
    "the a an is are was to of in on for and or how do does i my we our it its this that with by be can will what \
     where when who why which if from at as about into \
     là gì nào sao làm thế của cho và hay thì ở đâu khi nếu có không được bị một các những này kia đó ra vào lên \
     xuống cái con về với đã sẽ đang rồi nhỉ vậy bao nhiêu mấy bằng phải cách nằm"
        .split_whitespace()
        .map(super::index::fold)
        .collect()
});

/// The query's words without the filler ones; all of them when it has no other.
fn subject_words(query: &str) -> Vec<String> {
    let all = terms(query);
    let kept: Vec<String> = all.iter().filter(|t| !FILLER_WORDS.contains(&t.to_lowercase())).cloned().collect();
    if kept.is_empty() {
        all
    } else {
        kept
    }
}

/// The query's words, folded, as FTS sees them.
fn terms(query: &str) -> Vec<String> {
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}\p{M}]+").unwrap());
    SPLIT
        .split(&super::index::fold(query))
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

pub(crate) fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let (xf, yf) = (x as f64, y as f64);
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if na > 0.0 && nb > 0.0 {
        dot / (na * nb).sqrt()
    } else {
        0.0
    }
}

pub(crate) fn z_scores(sim: &HashMap<(String, String), f64>) -> HashMap<(String, String), f64> {
    let mut out = HashMap::new();
    if sim.len() < MIN_VECTORS_FOR_Z {
        return out;
    }
    let n = sim.len() as f64;
    let mean = sim.values().sum::<f64>() / n;
    let variance = sim.values().map(|&s| (s - mean).powi(2)).sum::<f64>() / n;
    let sd = variance.sqrt();
    if sd == 0.0 {
        return out;
    }
    for (k, &s) in sim {
        out.insert(k.clone(), (s - mean) / sd);
    }
    out
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(crate) fn keys_for_scope(project_path: Option<&str>, scope: &str) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(path) = project_path.filter(|p| !p.is_empty() && scope != "global") {
        keys.push(super::status::project_key(path));
    }
    if scope != "project" {
        keys.push("global".to_owned());
    }
    keys
}

/// Hybrid search across the project (when set and allowed by `scope`) and global stores.
pub(crate) fn find_hybrid(
    root: &Path,
    project_path: Option<&str>,
    query: &str,
    scope: &str,
    limit: usize,
    query_vector: std::result::Result<(String, Vec<f32>), String>,
) -> Result<SearchResponse> {
    let keys = keys_for_scope(project_path, scope);
    search_hybrid(root, &keys, query, limit, query_vector)
}

/// Brings the index in line with the files, then answers using hybrid or text-only scoring.
pub(crate) fn search_hybrid(
    root: &Path,
    keys: &[String],
    query: &str,
    limit: usize,
    query_vector: std::result::Result<(String, Vec<f32>), String>,
) -> Result<SearchResponse> {
    super::index::reconcile(root)?;
    let (mode, reason) = match &query_vector {
        Ok(_) => (SearchMode::Hybrid, None),
        Err(why) => (SearchMode::Text, Some(why.clone())),
    };
    if keys.is_empty() || limit == 0 {
        return Ok(SearchResponse {
            mode,
            reason,
            results: Vec::new(),
        });
    }
    let db = Connection::open_with_flags(root.join("index.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;

    // Every active memory, newest first: the order a tie in score keeps.
    let rows = super::index::list_active(&db, keys)?;
    if rows.is_empty() {
        return Ok(SearchResponse {
            mode,
            reason,
            results: Vec::new(),
        });
    }

    let all = subject_words(query);
    let marks = marks(keys.len());
    let mut text: HashMap<(String, String), f64> = HashMap::new();
    // The FTS hits in the order SQLite ranked them: TS's `text` Map is iterated in this order when
    // the query cannot be embedded, and the stable sort keeps it for equal strength and score.
    let mut text_order: Vec<(String, String)> = Vec::new();
    let mut held: HashMap<(String, String), f64> = HashMap::new();
    let mut weight_of_all = 0.0;

    if !all.is_empty() {
        let expression = all
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        {
            let mut q = db.prepare(&format!(
                "SELECT m.project_key,m.id,bm25(memories_fts,4,2,1) AS rank \
                 FROM memories_fts JOIN memories m ON m.rid=memories_fts.rowid \
                 WHERE memories_fts MATCH ? AND m.archived=0 AND m.project_key IN ({marks}) \
                 ORDER BY rank LIMIT ?"
            ))?;
            let mut args: Vec<rusqlite::types::Value> = vec![expression.into()];
            args.extend(keys.iter().map(|k| k.clone().into()));
            args.push((rows.len() as i64).into());
            let hits = q
                .query_map(params_from_iter(args), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, f64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let top = hits.first().map_or(0.0, |h| h.2);
            for (key, id, rank) in hits {
                let k = (key, id);
                if text.insert(k.clone(), if top < 0.0 { rank / top } else { 1.0 }).is_none() {
                    text_order.push(k);
                }
            }
        }
        // Rarity-weighted share of the query's unique words held by each memory.
        let mut unique: Vec<String> = Vec::new();
        for t in all.iter().map(|t| t.to_lowercase()) {
            if !unique.contains(&t) {
                unique.push(t);
            }
        }
        let total = rows.len() as f64;
        let mut q = db.prepare(&format!(
            "SELECT m.id,m.project_key FROM memories_fts JOIN memories m ON m.rid=memories_fts.rowid \
             WHERE memories_fts MATCH ? AND m.archived=0 AND m.project_key IN ({marks})"
        ))?;
        for term in &unique {
            let mut args: Vec<rusqlite::types::Value> = vec![format!("\"{term}\"").into()];
            args.extend(keys.iter().map(|k| k.clone().into()));
            let hits = q
                .query_map(params_from_iter(args), |r| {
                    Ok((r.get::<_, String>(1)?, r.get::<_, String>(0)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let weight = (1.0 + total / (hits.len() as f64 + 0.5)).ln();
            weight_of_all += weight;
            for hit in hits {
                *held.entry(hit).or_insert(0.0) += weight;
            }
        }
    }

    let coverage_of = |k: &(String, String)| -> f64 {
        if weight_of_all > 0.0 {
            held.get(k).copied().unwrap_or(0.0) / weight_of_all
        } else {
            0.0
        }
    };

    let mut scored: Vec<Hit> = Vec::new();
    match &query_vector {
        Ok((model, q_vec)) => {
            let row_rev: HashMap<(String, String), &str> = rows
                .iter()
                .map(|r| ((r.project_key.clone(), r.id.clone()), r.revision.as_str()))
                .collect();
            let mut sim: HashMap<(String, String), f64> = HashMap::new();
            for v in super::index::get_vectors(&db, keys, model)? {
                let k = (v.project_key, v.id);
                // Only current-revision vectors of active memories with matching dimensions count.
                if row_rev.get(&k).copied() != Some(v.revision.as_str())
                    || v.vector.len() != q_vec.len()
                {
                    continue;
                }
                sim.insert(k, cosine(q_vec, &v.vector));
            }
            // A long note is as close as its closest part.
            let mut best: HashMap<(String, String), (f64, Passage)> = HashMap::new();
            for c in super::index::get_chunks(&db, keys, model)? {
                let k = (c.project_key, c.id);
                if row_rev.get(&k).copied() != Some(c.revision.as_str()) || c.vector.len() != q_vec.len() {
                    continue;
                }
                let near = cosine(q_vec, &c.vector);
                if best.get(&k).is_none_or(|(had, _)| near > *had) {
                    let text = c.text.chars().take(PASSAGE_SHOWN).collect();
                    best.insert(k, (near, Passage { offset: c.offset, text }));
                }
            }
            // Judged on the notes' own vectors: the closest of many parts is high by chance, so it counts toward
            // strength only when it clears `STRONG_Z`.
            let of_whole_notes = z_scores(&sim);
            for (k, (near, _)) in &best {
                let had = sim.entry(k.clone()).or_insert(*near);
                *had = had.max(*near);
            }
            let stands_out = z_scores(&sim);
            // Places in each ranking; a stable sort leaves a tie to the newest, and to FTS order for words.
            let mut by_meaning: Vec<(String, String)> = rows
                .iter()
                .map(|r| (r.project_key.clone(), r.id.clone()))
                .filter(|k| sim.contains_key(k))
                .collect();
            by_meaning.sort_by(|a, b| sim[b].total_cmp(&sim[a]));
            let places = |ranked: Vec<(String, String)>| -> HashMap<(String, String), f64> {
                ranked.into_iter().enumerate().map(|(at, k)| (k, 1.0 / (RANK_OFFSET + at as f64))).collect()
            };
            let (meaning, words) = (places(by_meaning), places(text_order));
            for row in rows {
                let k = (row.project_key, row.id.clone());
                if !sim.contains_key(&k) && !text.contains_key(&k) {
                    continue;
                }
                let coverage = coverage_of(&k);
                let score = meaning.get(&k).copied().unwrap_or(0.0) + words.get(&k).copied().unwrap_or(0.0);
                let z = stands_out.get(&k).copied();
                let strong = is_strong(coverage, of_whole_notes.get(&k).copied()) || z.is_some_and(|z| z >= STRONG_Z);
                scored.push(Hit {
                    passage: best.remove(&k).map(|(_, p)| p),
                    id: row.id,
                    scope: row.scope,
                    name: row.name,
                    description: row.description,
                    source: row.source,
                    score,
                    strong,
                    coverage,
                    z,
                });
            }
        }
        Err(_) => {
            // Text only: rows in FTS rank order (TS walks `text`), not in `list_active`'s recency order.
            let mut by_key: HashMap<(String, String), super::index::IndexRow> = rows
                .into_iter()
                .map(|r| ((r.project_key.clone(), r.id.clone()), r))
                .collect();
            for k in text_order {
                let Some(row) = by_key.remove(&k) else {
                    continue;
                };
                let f = text[&k];
                scored.push(Hit {
                    id: row.id,
                    scope: row.scope,
                    name: row.name,
                    description: row.description,
                    source: row.source,
                    score: f,
                    strong: is_strong(coverage_of(&k), None),
                    coverage: coverage_of(&k),
                    z: None,
                    passage: None,
                });
            }
        }
    }

    // Strong results first, then by score; stable sort keeps newest-first ties.
    scored.sort_by(|a, b| {
        b.strong
            .cmp(&a.strong)
            .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal))
    });
    scored.truncate(limit);
    Ok(SearchResponse {
        mode,
        reason,
        results: scored,
    })
}

#[cfg(test)]
pub(crate) fn search(root: &Path, keys: &[String], query: &str, limit: usize) -> Result<Vec<Hit>> {
    Ok(search_hybrid(
        root,
        keys,
        query,
        limit,
        Err("no embedding source is configured".to_owned()),
    )?
    .results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{
        index,
        store::{write_tool, Input},
    };

    fn save(root: &Path, name: &str, description: &str, body: &str) -> (String, String) {
        let rec = write_tool(
            root,
            &Input {
                id: None,
                scope: "global",
                project_path: None,
                name,
                description,
                ty: "user",
                body,
                chat: None,
                by_person: false,
                evidence: None,
            },
            None,
        )
        .unwrap()
        .0;
        (rec.id, rec.revision)
    }

    #[test]
    fn words_find_a_memory_and_a_query_of_unknown_words_finds_nothing_strong() {
        let root = tempfile::tempdir().unwrap();
        let (deploy, _) = save(
            root.path(),
            "Deploy restart",
            "how to restart the live PPM",
            "Never restart ppm.service from inside a chat.",
        );
        save(
            root.path(),
            "Android emulator",
            "running tests on the emulator",
            "Use the pixel image.",
        );
        let keys = vec!["global".to_owned()];
        let hits = search(root.path(), &keys, "restart deploy", 10).unwrap();
        assert_eq!(
            (hits[0].id.as_str(), hits[0].strong, hits[0].score),
            (deploy.as_str(), true, 1.0)
        );
        assert!(search(root.path(), &keys, "zzzz qqqq", 10).unwrap().is_empty());
        // `đ` meets `d`, and FTS syntax in a query is only text.
        let (dong, _) = save(root.path(), "đồng bộ", "dong bo memory", "x");
        assert_eq!(search(root.path(), &keys, "dong bo", 10).unwrap()[0].id, dong);
        assert!(search(root.path(), &keys, "\"restart\" AND (", 10).is_ok());
    }

    #[test]
    fn text_mode_keeps_fts_encounter_order_while_hybrid_keeps_recency_order() {
        let root = tempfile::tempdir().unwrap();
        let (a, _) = save(root.path(), "Twin note", "same words", "identical indexed text");
        let (b, _) = save(root.path(), "Twin note", "same words", "identical indexed text");
        index::reconcile(root.path()).unwrap();
        let keys = vec!["global".to_owned()];
        let path = root.path().join("index.db");

        // The id SQLite ranks first for the query (equal bm25: its own tie order), and the other one.
        let db = Connection::open(&path).unwrap();
        let fts_first: String = db
            .query_row(
                "SELECT m.id FROM memories_fts JOIN memories m ON m.rid=memories_fts.rowid \
                 WHERE memories_fts MATCH '\"identical\"' ORDER BY bm25(memories_fts,4,2,1) LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let newest = if fts_first == a { b.clone() } else { a.clone() };
        // Opposing recency: the one FTS does not rank first is the newest.
        db.execute("UPDATE memories SET updated='2026-01-01T00:00:00.000Z'", []).unwrap();
        db.execute("UPDATE memories SET updated='2026-06-01T00:00:00.000Z' WHERE id=?", [&newest]).unwrap();
        drop(db);
        assert_ne!(fts_first, newest);
        assert_eq!(index::list_active(&Connection::open(&path).unwrap(), &keys).unwrap()[0].id, newest);

        // Text only (no embedder): TS walks its FTS hits, so the FTS-first memory wins the tie.
        let text = search(root.path(), &keys, "identical", 1).unwrap();
        assert_eq!(text[0].id, fts_first, "text mode must keep FTS encounter order");
        let all = search(root.path(), &keys, "identical", 10).unwrap();
        assert_eq!(all[0].id, fts_first);

        // Hybrid walks `rows` (newest first): equally close notes take meaning places by recency, so each is
        // first in one ranking and second in the other, and the newest memory wins that tie.
        for id in [&a, &b] {
            let rev: String = Connection::open(&path)
                .unwrap()
                .query_row("SELECT revision FROM memories WHERE id=?", [id], |r| r.get(0))
                .unwrap();
            index::put_vector(root.path(), "global", id, "global", "api:http://test#m", &rev, &[1.0, 0.0]).unwrap();
        }
        let hybrid = search_hybrid(
            root.path(),
            &keys,
            "identical",
            1,
            Ok(("api:http://test#m".to_owned(), vec![1.0, 0.0])),
        )
        .unwrap();
        assert_eq!(hybrid.results[0].id, newest, "hybrid mode must keep recency order");
    }

    /// Words shared by topic alone, or a meaning that only stands out a little, are not a clear match.
    #[test]
    fn only_a_clear_match_is_called_strong() {
        assert!(!is_strong(0.45, Some(1.8)), "under half of the words");
        assert!(!is_strong(1.0, Some(1.38)), "every word, but nothing close in meaning");
        assert!(!is_strong(0.35, Some(4.33)), "close in meaning, hardly any word");
        assert!(is_strong(0.83, Some(4.55)));
        assert!(is_strong(0.7, Some(1.5)));
        assert!(is_strong(0.0, Some(5.5)), "meaning alone, far above the store");
        assert!(is_strong(0.7, None) && !is_strong(0.69, None), "no vectors: words decide");
    }

    /// The numbers behind `strong`, for measuring the thresholds.
    #[test]
    fn a_hit_says_what_its_strength_was_judged_on() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "Deploy restart", "how to restart the live PPM", "x");
        save(root.path(), "Android emulator", "pixel image", "y");
        let hits = search(root.path(), &["global".to_owned()], "restart zzzz", 10).unwrap();
        assert!(hits[0].coverage > 0.0 && hits[0].coverage < 1.0, "{}", hits[0].coverage);
        assert_eq!(hits[0].z, None, "no vectors, no z");
    }

    /// ppm/336: the same name, or a vector close enough, is the same memory; an archived one is not.
    #[test]
    fn a_new_memory_is_compared_with_the_stored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (deploy, rev) = save(root, "Deploy restart", "d", "b");
        let (other, other_rev) = save(root, "Android keys", "d", "c");
        crate::memory::index::reconcile(root).unwrap();
        for (id, rev, v) in [(&deploy, &rev, [1.0f32, 0.0]), (&other, &other_rev, [0.0, 1.0])] {
            crate::memory::index::put_vector(root, "global", id, "global", "m", rev, &v).unwrap();
        }
        let keys = ["global".to_owned()];
        let ids = |name: &str, v: Option<[f32; 2]>| {
            similar(root, &keys, name, v.map(|v| ("m".to_owned(), v.to_vec()))).unwrap().into_iter().map(|s| s.id).collect::<Vec<_>>()
        };
        assert_eq!(ids("  deploy RESTART ", None), [deploy.clone()]);
        assert_eq!(ids("New", Some([1.0, 0.2])), [deploy.clone()]);
        assert!(ids("New", Some([1.0, 0.4])).is_empty());
        assert!(ids("New", None).is_empty());
        crate::memory::store::archive_tool(root, &deploy, "global", None).unwrap();
        assert!(ids("Deploy restart", Some([1.0, 0.0])).is_empty());
    }

    #[test]
    fn an_archived_memory_is_never_found() {
        let root = tempfile::tempdir().unwrap();
        let (id, _) = save(root.path(), "Old fact", "x", "unique-word-body");
        crate::memory::store::archive_tool(root.path(), &id, "global", None).unwrap();
        assert!(search(root.path(), &["global".to_owned()], "unique-word-body", 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn hybrid_fusion_zscore_threshold_and_stale_vector_exclusion_match_ts() {
        let root = tempfile::tempdir().unwrap();
        let model = "api:http://test#m";
        // Seed 19 background memories (below MIN_VECTORS_FOR_Z = 20) plus 1 semantic target
        // with zero overlapping words.
        let (target_id, target_rev) = save(
            root.path(),
            "Ocean voyage",
            "nautical vessel crossing",
            "Sailing across deep blue seas.",
        );
        let mut bg = Vec::new();
        for i in 0..31 {
            bg.push(save(
                root.path(),
                &format!("Note {i}"),
                "unrelated office log",
                &format!("Routine entry number {i}."),
            ));
        }
        index::reconcile(root.path()).unwrap();

        // With 19 vectors (< 20): semantic match still ranks #1 via cosine, but is weak (no z-score).
        index::put_vector(root.path(), "global", &target_id, "global", model, &target_rev, &[1.0, 0.0]).unwrap();
        for (id, rev) in &bg[..18] {
            index::put_vector(root.path(), "global", id, "global", model, rev, &[0.0, 1.0]).unwrap();
        }
        let keys = vec!["global".to_owned()];
        let small = search_hybrid(
            root.path(),
            &keys,
            "completely unmatched query",
            5,
            Ok((model.to_owned(), vec![1.0, 0.0])),
        )
        .unwrap();
        assert_eq!(small.mode, SearchMode::Hybrid);
        assert_eq!(small.results[0].id, target_id);
        assert!(!small.results[0].strong, "below 20 vectors, meaning alone must stay weak");

        // With 32 vectors the target has cosine 1.0 vs 31 memories at 0.0 => z = sqrt(31) ≈ 5.57 >= STRONG_Z.
        for (id, rev) in &bg[18..] {
            index::put_vector(root.path(), "global", id, "global", model, rev, &[0.0, 1.0]).unwrap();
        }
        let full = search_hybrid(
            root.path(),
            &keys,
            "completely unmatched query",
            5,
            Ok((model.to_owned(), vec![1.0, 0.0])),
        )
        .unwrap();
        assert_eq!(full.mode, SearchMode::Hybrid);
        assert_eq!(full.results[0].id, target_id);
        assert!(full.results[0].strong, "z >= 5.5 must make a meaning-only hit strong");
        assert!((full.results[0].score - 0.1).abs() < 1e-9, "got {}", full.results[0].score);

        // First in meaning and first in words.
        let both = search_hybrid(
            root.path(),
            &keys,
            "nautical vessel",
            5,
            Ok((model.to_owned(), vec![1.0, 0.0])),
        )
        .unwrap();
        assert_eq!(both.results[0].id, target_id);
        assert!((both.results[0].score - 0.2).abs() < 1e-9, "got {}", both.results[0].score);

        // Stale-revision vector is excluded from cosine scoring.
        index::put_vector(
            root.path(),
            "global",
            &target_id,
            "global",
            model,
            "stale0000000",
            &[1.0, 0.0],
        )
        .unwrap();
        let stale = search_hybrid(
            root.path(),
            &keys,
            "completely unmatched query",
            5,
            Ok((model.to_owned(), vec![1.0, 0.0])),
        )
        .unwrap();
        assert!(
            stale.results.iter().all(|h| h.id != target_id),
            "stale-revision vector must be ignored"
        );
    }

    #[test]
    fn filler_words_neither_find_nor_cover_a_note() {
        let root = tempfile::tempdir().unwrap();
        let (deploy, _) = save(root.path(), "Deploy", "d", "restart the server");
        save(root.path(), "Lunch", "d", "Cái này là gì, ở đâu, the of and");
        let keys = vec!["global".to_owned()];
        // `đâu` and `là` are folded like the query, so `đ` words of the list are dropped too.
        let hits = search(root.path(), &keys, "restart ở đâu là gì the", 10).unwrap();
        assert_eq!(hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), [deploy.as_str()]);
        assert!((hits[0].coverage - 1.0).abs() < 1e-9, "{}", hits[0].coverage);
        // A query of filler words only still searches with them.
        assert!(!search(root.path(), &keys, "là gì", 10).unwrap().is_empty());
    }

    #[test]
    fn a_note_without_a_vector_is_still_found_by_its_words() {
        let root = tempfile::tempdir().unwrap();
        let (near, near_rev) = save(root.path(), "One", "d", "x");
        let (far, far_rev) = save(root.path(), "Two", "d", "y");
        let (bare, _) = save(root.path(), "Three", "d", "harbor");
        index::reconcile(root.path()).unwrap();
        for (id, rev, v) in [(&near, &near_rev, [1.0f32, 0.0]), (&far, &far_rev, [0.0, 1.0])] {
            index::put_vector(root.path(), "global", id, "global", "m", rev, &v).unwrap();
        }
        let keys = vec!["global".to_owned()];
        let found = search_hybrid(root.path(), &keys, "harbor zzzz", 5, Ok(("m".to_owned(), vec![1.0, 0.0]))).unwrap().results;
        let score = |id: &str| found.iter().find(|h| h.id == id).expect("found").score;
        // Places count, not the cosines: 1/10 and 1/11 for meaning, 1/10 for the only word hit.
        assert!((score(&near) - 0.1).abs() < 1e-9 && (score(&far) - 1.0 / 11.0).abs() < 1e-9);
        assert!((score(&bare) - 0.1).abs() < 1e-9);
    }

    /// A long note holds every word somewhere and has many parts to be close with: neither makes it an answer.
    #[test]
    fn a_long_unrelated_note_is_not_strong_beside_the_short_right_one() {
        let root = tempfile::tempdir().unwrap();
        let model = "m";
        let mut notes = Vec::new();
        for i in 0..30 {
            notes.push((save(root.path(), &format!("Lunch {i}"), "food", "Rice."), [0.0, 1.0]));
        }
        let long = save(root.path(), "Release log", "history", "quay harbor tide, and much else");
        let right = save(root.path(), "Ferry", "crossing", "The ferry leaves at noon.");
        notes.push((long.clone(), [0.0, 1.0]));
        notes.push((right.clone(), [1.0, 0.0]));
        index::reconcile(root.path()).unwrap();
        for ((id, rev), vector) in &notes {
            index::put_vector(root.path(), "global", id, "global", model, rev, vector).unwrap();
        }
        let parts = vec![(0, "intro".to_owned(), vec![0.0, 1.0]), (900, "part".to_owned(), vec![1.0, 0.0])];
        index::put_chunks(root.path(), "global", &long.0, model, &long.1, &parts).unwrap();
        let keys = vec!["global".to_owned()];
        let found = search_hybrid(root.path(), &keys, "quay harbor tide", 5, Ok((model.to_owned(), vec![1.0, 0.0]))).unwrap().results;
        let of = |id: &str| found.iter().find(|h| h.id == id).expect("found");
        assert!(of(&right.0).strong, "{:?}", of(&right.0).z);
        assert!(!of(&long.0).strong, "coverage {} z {:?}", of(&long.0).coverage, of(&long.0).z);
    }

    /// A long note is found through the one part that answers, and says where that part is.
    #[test]
    fn a_long_note_answers_with_its_matching_part() {
        let root = tempfile::tempdir().unwrap();
        let (long, long_rev) = save(root.path(), "Release log", "history", "Old line.");
        let (short, short_rev) = save(root.path(), "Lunch", "food", "Rice.");
        index::reconcile(root.path()).unwrap();
        let model = "m";
        index::put_vector(root.path(), "global", &long, "global", model, &long_rev, &[0.0, 1.0]).unwrap();
        index::put_vector(root.path(), "global", &short, "global", model, &short_rev, &[0.6, 0.8]).unwrap();
        let parts = vec![(0, "intro".to_owned(), vec![0.0, 1.0]), (900, "x".repeat(400), vec![1.0, 0.0])];
        index::put_chunks(root.path(), "global", &long, model, &long_rev, &parts).unwrap();
        let keys = vec!["global".to_owned()];
        let found = search_hybrid(root.path(), &keys, "zzz", 5, Ok((model.to_owned(), vec![1.0, 0.0]))).unwrap().results;
        assert_eq!(found[0].id, long);
        let part = found[0].passage.as_ref().expect("passage");
        assert_eq!((part.offset, part.text.chars().count()), (900, PASSAGE_SHOWN));
        assert!(found[1].passage.is_none(), "a short note has no part to point at");

        // Parts of an older revision are not read.
        index::put_chunks(root.path(), "global", &long, model, "stale0000000", &parts).unwrap();
        let stale = search_hybrid(root.path(), &keys, "zzz", 5, Ok((model.to_owned(), vec![1.0, 0.0]))).unwrap().results;
        assert_eq!(stale[0].id, short);

        // A removed note leaves no parts behind.
        std::fs::remove_file(root.path().join("global").join(format!("{long}.md"))).unwrap();
        index::reconcile(root.path()).unwrap();
        let db = Connection::open(root.path().join("index.db")).unwrap();
        let left: i64 = db.query_row("SELECT (SELECT count(*) FROM chunks)+(SELECT count(*) FROM chunk_sets)", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}
