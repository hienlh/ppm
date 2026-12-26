//! Blind checks: a chat's own verdict on one pull request at one commit, worked out from the requirement and the rule
//! or source document alone (not the ticket's expected answer, not the code), then compared with the PR's tests.
//!
//! A merge paper for a PR touching money or rules is used only with a `match` verdict for that repo, PR and head
//! commit, written by a chat other than the one holding the paper and the one that proposed it. PPM records who wrote
//! each verdict from the calling chat's own token; nobody can write one for another chat. A newer commit needs a new
//! check. Any `differs` or `unsure` from an eligible chat for that commit holds the paper back: then the user decides.
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(crate) const SUBMIT_TOOL: &str = "blind_check_submit";
const VERDICTS: [&str; 3] = ["match", "differs", "unsure"];

/// One verdict as a chat submits it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Verdict {
    pub repo: String,
    pub pr: u64,
    pub commit: String,
    pub verdict: String,
    pub cases: Value,
    pub sources: Value,
    pub note: Option<String>,
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The verdict `args` names, or why it is not one PPM records. Pure.
pub(crate) fn parse(args: &Value) -> Result<Verdict, String> {
    let repo = text(args, "repo").filter(|r| r.split('/').count() == 2 && r.len() <= 200 && !r.contains(char::is_whitespace)).ok_or("`repo` must be owner/name.")?;
    let pr = args["pr"].as_u64().filter(|n| (1..=99_999_999).contains(n)).ok_or("`pr` must be the pull request's number.")?;
    let commit = text(args, "commit").filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("`commit` must be the full 40-character sha of the head commit you checked.")?;
    let verdict = text(args, "verdict").filter(|v| VERDICTS.contains(v)).ok_or("`verdict` must be match, differs or unsure.")?;
    let cases = args["cases"].as_array().filter(|c| !c.is_empty() && c.len() <= 100).ok_or("`cases` must list the cases you checked (1 to 100).")?;
    let sources = args["sources"].as_array().filter(|s| !s.is_empty() && s.len() <= 50).ok_or("`sources` must name the rule or document each answer comes from.")?;
    let size = serde_json::to_string(cases).map_or(usize::MAX, |s| s.len()) + serde_json::to_string(sources).map_or(usize::MAX, |s| s.len());
    if size > 64 * 1024 {
        return Err("`cases` and `sources` together must stay under 64 KB.".into());
    }
    Ok(Verdict {
        repo: repo.to_owned(),
        pr,
        commit: commit.to_ascii_lowercase(),
        verdict: verdict.to_owned(),
        cases: Value::Array(cases.clone()),
        sources: Value::Array(sources.clone()),
        note: text(args, "note").map(|n| n.chars().take(500).collect()),
    })
}

/// Records a verdict written by `checker` (the calling chat, from its token); its row id.
pub(crate) fn record(db: &Connection, v: &Verdict, checker: &str, now: i64) -> rusqlite::Result<i64> {
    db.execute(
        "INSERT INTO approval_blind_checks(repo,pr,commit_sha,verdict,checker_chat,cases_json,sources_json,note,at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        // A PR number is at most 99,999,999 (`parse`): SQLite stores it as an i64.
        params![v.repo, v.pr as i64, v.commit, v.verdict, checker, v.cases.to_string(), v.sources.to_string(), v.note, now],
    )?;
    Ok(db.last_insert_rowid())
}

/// Whether a check by a chat not in `excluded` lets the merge of `repo` PR `pr` at `commit` go on: Ok with the
/// checker, or why not (no eligible check, or one that found differences or was unsure).
pub(crate) fn passes(db: &Connection, repo: &str, pr: u64, commit: &str, excluded: &[String]) -> rusqlite::Result<Result<String, String>> {
    let mut st = db.prepare("SELECT verdict, checker_chat FROM approval_blind_checks WHERE repo=?1 AND pr=?2 AND commit_sha=?3 ORDER BY at DESC, id DESC")?;
    let rows: Vec<(String, String)> = st.query_map(params![repo, i64::try_from(pr).unwrap_or(-1), commit.to_ascii_lowercase()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    // Every id the excluded chats go by: a Codex chat's PPM row id and its thread id are the same chat.
    let mut excluded_ids: Vec<String> = vec![];
    for e in excluded {
        for a in aliases(db, e)? {
            if !excluded_ids.contains(&a) {
                excluded_ids.push(a);
            }
        }
    }
    let mut eligible: Vec<&(String, String)> = vec![];
    for row in &rows {
        let own = aliases(db, &row.1)?;
        if !own.iter().any(|a| excluded_ids.contains(a)) && !opened_by(db, &row.1, &excluded_ids)? {
            eligible.push(row);
        }
    }
    if let Some((verdict, chat)) = eligible.iter().find(|(v, _)| v != "match") {
        return Ok(Err(format!("a blind check by chat {} found the PR {} at this commit, so the user decides", short(chat), if verdict == "differs" { "differs from the rules" } else { "unsure" })));
    }
    Ok(match eligible.first() {
        Some((_, chat)) => Ok(chat.clone()),
        None if rows.is_empty() => Err("this PR touches money or rules and has no blind check at its head commit yet".into()),
        None => Err("the only blind checks of this commit were written by the chat holding the paper or the one that proposed it".into()),
    })
}

/// Whether `chat` was opened, directly or through its own children, by one of `excluded` (`chat_spawns`): a check by
/// a chat the paper's holder opened is not independent of it.
fn opened_by(db: &Connection, chat: &str, excluded: &[String]) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let mut at = chat.to_owned();
    for _ in 0..16 {
        let mut parent = None;
        for a in aliases(db, &at)? {
            if let Some(p) = db.query_row("SELECT parent FROM chat_spawns WHERE child=?1", [&a], |r| r.get::<_, String>(0)).optional()? {
                parent = Some(p);
                break;
            }
        }
        let Some(parent) = parent else { return Ok(false) };
        if aliases(db, &parent)?.iter().any(|a| excluded.contains(a)) {
            return Ok(true);
        }
        at = parent;
    }
    // Deeper than any chain PPM opens: not taken as independent.
    Ok(true)
}

/// The ids one chat goes by in PPM's tables: its own, and for a Codex chat its PPM row id and its thread id.
fn aliases(db: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut out = vec![id.to_owned()];
    let mut st = db.prepare("SELECT id, thread_id FROM codex_sessions WHERE id=?1 OR thread_id=?1")?;
    let rows = st.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    for row in rows {
        let (a, b) = row?;
        for x in [Some(a), b].into_iter().flatten() {
            if !out.contains(&x) {
                out.push(x);
            }
        }
    }
    Ok(out)
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// What the tool answers once recorded.
pub(crate) fn answer(v: &Verdict, id: i64) -> Value {
    json!({"outcome": "recorded", "id": id, "repo": v.repo, "pr": v.pr, "commit": v.commit, "verdict": v.verdict,
        "note": "Recorded under this chat. A merge paper for this PR at this commit can use it only if this chat neither holds the paper nor proposed it."})
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::papers::ensure_schema(&db).unwrap();
        db.execute_batch("CREATE TABLE chat_spawns(child TEXT PRIMARY KEY,parent TEXT NOT NULL); CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);").unwrap();
        db
    }

    fn verdict(v: &str) -> Verdict {
        parse(&json!({"repo": "nxsys/nxsys-backend", "pr": 11941, "commit": SHA, "verdict": v, "cases": [{"in": "gross 1000", "expected": "tax 200"}], "sources": ["HMRC PAYE manual"]})).unwrap()
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_verdict_names_repo_pr_full_commit_cases_and_sources() {
        assert_eq!(verdict("match").commit, SHA);
        for bad in [
            json!({}),
            json!({"repo": "nxsys", "pr": 1, "commit": SHA, "verdict": "match", "cases": [1], "sources": ["x"]}),
            json!({"repo": "a/b", "pr": 0, "commit": SHA, "verdict": "match", "cases": [1], "sources": ["x"]}),
            json!({"repo": "a/b", "pr": 1, "commit": "0123abc", "verdict": "match", "cases": [1], "sources": ["x"]}),
            json!({"repo": "a/b", "pr": 1, "commit": SHA, "verdict": "looks fine", "cases": [1], "sources": ["x"]}),
            json!({"repo": "a/b", "pr": 1, "commit": SHA, "verdict": "match", "cases": [], "sources": ["x"]}),
            json!({"repo": "a/b", "pr": 1, "commit": SHA, "verdict": "match", "cases": [1]}),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_another_chats_match_at_that_commit_passes() {
        let db = db();
        let excluded = ids(&["holder", "miu"]);
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap().unwrap_err().contains("no blind check"));
        record(&db, &verdict("match"), "holder", 1).unwrap();
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap().unwrap_err().contains("chat holding the paper"), "its own check does not count");
        record(&db, &verdict("match"), "checker", 2).unwrap();
        assert_eq!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap(), Ok("checker".into()));
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, "fedcba9876543210fedcba9876543210fedcba98", &excluded).unwrap().is_err(), "another commit needs its own check");
        assert!(passes(&db, "nxsys/nxsys-backend", 11942, SHA, &excluded).unwrap().is_err(), "another PR");
        record(&db, &verdict("differs"), "second-checker", 3).unwrap();
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap().unwrap_err().contains("differs"), "a check that found differences holds it back");
    }

    #[test]
    fn a_check_by_a_chat_the_holder_opened_is_not_independent() {
        let db = db();
        let excluded = ids(&["holder", "miu"]);
        db.execute_batch("INSERT INTO chat_spawns VALUES('child','holder'),('grandchild','child'),('stranger-child','stranger');").unwrap();
        record(&db, &verdict("match"), "grandchild", 1).unwrap();
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap().is_err(), "opened by the holder's child");
        record(&db, &verdict("match"), "stranger-child", 2).unwrap();
        assert_eq!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap(), Ok("stranger-child".into()));
    }

    #[test]
    fn a_codex_chat_is_the_same_chat_under_its_thread_id() {
        let db = db();
        db.execute_batch(
            "INSERT INTO codex_sessions VALUES('codex-row','thread-77'),('helper-row','thread-88');
             INSERT INTO chat_spawns VALUES('helper-row','codex-row');",
        )
        .unwrap();
        // The holder is named by its thread id; its own check, written under its row id, is still its own.
        let excluded = ids(&["thread-77"]);
        record(&db, &verdict("match"), "codex-row", 1).unwrap();
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap().is_err());
        // A chat it opened, writing under its thread id, is not independent either.
        record(&db, &verdict("match"), "thread-88", 2).unwrap();
        assert!(passes(&db, "nxsys/nxsys-backend", 11941, SHA, &excluded).unwrap().is_err());
    }
}
