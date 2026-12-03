//! The edit-version tree of a chat: which sessions are alternate versions of one conversation (`edit`) and which are
//! deliberate forks (`fork`), as the reference's `session-branch.service.ts` keeps them in `session_branches`.
//!
//! Rows live in `chat_branches(child, parent, fork_msg_id, fork_ordinal, root_id, kind, created_at)`. An edit shares
//! its source's prefix, so versions are matched by the *ordinal* of the divergent user message (message ids change on
//! every fork). Only `edit` rows collapse in the history list; a row with no `kind` (written before the column) is a fork.
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// How many parents a climb follows before giving up, as in the reference (a cycle can never loop for ever).
const MAX_HOPS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchRow {
    pub child: String,
    pub parent: String,
    pub fork_ordinal: Option<i64>,
    pub root_id: Option<String>,
    pub kind: Option<String>,
}

const COLUMNS: &str = "child, parent, fork_ordinal, root_id, kind";

fn row_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<BranchRow> {
    Ok(BranchRow { child: r.get(0)?, parent: r.get(1)?, fork_ordinal: r.get(2)?, root_id: r.get(3)?, kind: r.get(4)? })
}

/// Root of the tree this session belongs to, or `None` when it has no branch row (or a row from before roots).
pub fn root_id(c: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    Ok(c.query_row("SELECT root_id FROM chat_branches WHERE child=?1", [session], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
}

/// The branch row of this session (`None` when it is a tree root, i.e. not forked).
pub fn branch_row(c: &Connection, session: &str) -> rusqlite::Result<Option<BranchRow>> {
    c.query_row(&format!("SELECT {COLUMNS} FROM chat_branches WHERE child=?1"), [session], row_of).optional()
}

/// Record a fork relationship, idempotent on `child` (`INSERT OR REPLACE`). The root is inherited from the parent's row
/// when the parent is itself a forked node, else the parent is the root.
pub fn record_branch(c: &Connection, child: &str, parent: &str, fork_msg_id: &str, fork_ordinal: i64, kind: &str) -> rusqlite::Result<()> {
    let root = root_id(c, parent)?.unwrap_or_else(|| parent.to_owned());
    c.execute(
        // `created_at` is named here, not left to the column default: a table upgraded from the two-column form gained the
        // column without one (SQLite cannot add a non-constant default), and the version order is `created_at`, then row.
        "INSERT OR REPLACE INTO chat_branches(child,parent,fork_msg_id,fork_ordinal,root_id,kind,created_at) VALUES (?1,?2,?3,?4,?5,?6,datetime('now'))",
        params![child, parent, fork_msg_id, fork_ordinal, root, kind],
    )?;
    Ok(())
}

/// Children forked from `parent` at user ordinal `ordinal`, oldest first.
fn siblings_by_ordinal(c: &Connection, parent: &str, ordinal: i64) -> rusqlite::Result<Vec<BranchRow>> {
    let mut q = c.prepare(&format!("SELECT {COLUMNS} FROM chat_branches WHERE parent=?1 AND fork_ordinal=?2 ORDER BY created_at ASC, rowid ASC"))?;
    let rows = q.query_map(params![parent, ordinal], row_of)?.collect();
    rows
}

/// Every node sharing `root` (the whole tree, the root itself excluded), oldest first.
fn tree_by_root(c: &Connection, root: &str) -> rusqlite::Result<Vec<BranchRow>> {
    let mut q = c.prepare(&format!("SELECT {COLUMNS} FROM chat_branches WHERE root_id=?1 ORDER BY created_at ASC, rowid ASC"))?;
    let rows = q.query_map([root], row_of)?.collect();
    rows
}

/// A session's version group at one ordinal: the ids (the original first, then its edits oldest first) and the position
/// of the queried session in them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionGroup {
    pub ids: Vec<String>,
    pub current_index: usize,
}

impl VersionGroup {
    pub fn to_json(&self) -> Value {
        json!({"ids": self.ids, "currentIndex": self.current_index})
    }
}

/// Climb while the queried message lies in the prefix this node inherited (`ordinal < its own divergence ordinal`), so a
/// deep leaf still shows its ancestor's group. A NULL ordinal compares as 0 like JavaScript's `3 < null`, and equals nothing.
fn climb(ordinal: i64, session: &str, mut find: impl FnMut(&str) -> rusqlite::Result<Option<BranchRow>>) -> rusqlite::Result<(String, Option<BranchRow>)> {
    let mut current = session.to_owned();
    let mut row = find(&current)?;
    let mut hops = 0;
    while let Some(r) = &row {
        if !(ordinal < r.fork_ordinal.unwrap_or(0) && hops < MAX_HOPS) {
            break;
        }
        current = r.parent.clone();
        row = find(&current)?;
        hops += 1;
    }
    Ok((current, row))
}

/// The sibling versions of the user message at `ordinal`, whether `session` is the original or one of its edits; `None`
/// when no fork exists there (the switcher hides).
pub fn resolve_version_group(c: &Connection, session: &str, ordinal: i64) -> rusqlite::Result<Option<VersionGroup>> {
    let (current, row) = climb(ordinal, session, |id| branch_row(c, id))?;
    // `current` forked at this very ordinal: its siblings live under its parent; otherwise it IS the parent of any group here.
    let parent = match &row {
        Some(r) if r.fork_ordinal == Some(ordinal) => r.parent.clone(),
        _ => current.clone(),
    };
    let children = siblings_by_ordinal(c, &parent, ordinal)?;
    if children.is_empty() {
        return Ok(None);
    }
    let mut ids = vec![parent];
    ids.extend(children.into_iter().map(|r| r.child));
    let current_index = ids.iter().position(|id| *id == current).unwrap_or(0);
    Ok(Some(VersionGroup { ids, current_index }))
}

/// Every version group in `session`'s tree keyed by user-message ordinal (the history response's `versionMap`): the same
/// answer as `resolve_version_group` per ordinal, from one read of the tree.
pub fn resolve_version_map(c: &Connection, session: &str) -> rusqlite::Result<Value> {
    let root = branch_row(c, session)?.and_then(|r| r.root_id).unwrap_or_else(|| session.to_owned());
    let tree = tree_by_root(c, &root)?;
    if tree.is_empty() {
        return Ok(json!({}));
    }
    let by_child: HashMap<&str, &BranchRow> = tree.iter().map(|r| (r.child.as_str(), r)).collect();
    let mut siblings: HashMap<(&str, i64), Vec<&BranchRow>> = HashMap::new();
    for r in &tree {
        // A row from before `fork_ordinal` existed has it NULL and never matches, so it is skipped here too.
        if let Some(o) = r.fork_ordinal {
            siblings.entry((r.parent.as_str(), o)).or_default().push(r);
        }
    }
    let ordinals: HashSet<i64> = tree.iter().filter_map(|r| r.fork_ordinal).collect();
    let mut map: BTreeMap<i64, VersionGroup> = BTreeMap::new();
    for ordinal in ordinals {
        let (current, row) = climb(ordinal, session, |id| Ok(by_child.get(id).map(|r| (*r).clone())))?;
        let parent = match &row {
            Some(r) if r.fork_ordinal == Some(ordinal) => r.parent.clone(),
            _ => current.clone(),
        };
        let Some(children) = siblings.get(&(parent.as_str(), ordinal)).filter(|v| !v.is_empty()) else { continue };
        let mut ids = vec![parent.clone()];
        ids.extend(children.iter().map(|r| r.child.clone()));
        let current_index = ids.iter().position(|id| *id == current).unwrap_or(0);
        map.insert(ordinal, VersionGroup { ids, current_index });
    }
    // JavaScript keys integer-like properties in ascending order, so the response's keys do too.
    let mut out = Map::new();
    for (ordinal, group) in map {
        out.insert(ordinal.to_string(), group.to_json());
    }
    Ok(Value::Object(out))
}

/// `child → parent` of every edit row. A climb goes on only while a hop is an edit, so this is all it ever reads.
pub fn edit_parents(c: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    let mut q = c.prepare("SELECT child, parent FROM chat_branches WHERE kind='edit'")?;
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect();
    rows
}

/// The session whose history row `session` folds into: climb while every hop is an edit and stop at the first explicit
/// fork (or a row with no kind), so a fork anchors its own group.
pub fn collapse_group_id(edits: &HashMap<String, String>, session: &str) -> String {
    let mut current = session;
    for _ in 0..MAX_HOPS {
        match edits.get(current) {
            Some(parent) => current = parent,
            None => return current.to_owned(),
        }
    }
    current.to_owned()
}

/// Collapse each edit-version group to one row, its most recently active node (`activity` is `None` for an unreadable
/// time, which beats nothing, like `NaN` in the reference). `keep` rows (pinned, a manager chat) pass through untouched.
/// Kept rows come first, then the heads in the order their groups were first seen; the caller sorts.
pub fn collapse_trees_to_heads<T>(
    edits: &HashMap<String, String>,
    items: Vec<T>,
    id: impl Fn(&T) -> &str,
    keep: impl Fn(&T) -> bool,
    activity: impl Fn(&T) -> Option<i64>,
) -> Vec<T> {
    let mut order: Vec<String> = Vec::new();
    let mut heads: HashMap<String, T> = HashMap::new();
    let mut out = Vec::new();
    for item in items {
        if keep(&item) {
            out.push(item);
            continue;
        }
        let group = collapse_group_id(edits, id(&item));
        match heads.get(&group) {
            None => {
                order.push(group.clone());
                heads.insert(group, item);
            }
            Some(current) => {
                if matches!((activity(&item), activity(current)), (Some(a), Some(b)) if a > b) {
                    heads.insert(group, item);
                }
            }
        }
    }
    for group in order {
        if let Some(head) = heads.remove(&group) {
            out.push(head);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE chat_branches(child TEXT PRIMARY KEY,parent TEXT NOT NULL,fork_msg_id TEXT,fork_ordinal INTEGER,root_id TEXT,kind TEXT,created_at TEXT NOT NULL DEFAULT (datetime('now')));").unwrap();
        c
    }

    fn ids(g: &VersionGroup) -> Vec<&str> {
        g.ids.iter().map(String::as_str).collect()
    }

    #[test]
    fn record_branch_inherits_the_root_of_a_forked_parent() {
        let c = db();
        record_branch(&c, "b", "a", "m1", 2, "edit").unwrap();
        record_branch(&c, "c", "b", "m2", 3, "fork").unwrap();
        assert_eq!(root_id(&c, "b").unwrap().as_deref(), Some("a"));
        assert_eq!(root_id(&c, "c").unwrap().as_deref(), Some("a"));
        assert_eq!(root_id(&c, "a").unwrap(), None);
        // idempotent on the child
        record_branch(&c, "b", "a", "m1", 2, "edit").unwrap();
        assert_eq!(tree_by_root(&c, "a").unwrap().len(), 2);
    }

    #[test]
    fn version_group_is_the_same_from_the_original_and_from_every_edit() {
        let c = db();
        // a is edited twice at ordinal 2; both edits hang under a
        record_branch(&c, "b", "a", "m", 2, "edit").unwrap();
        record_branch(&c, "d", "a", "m", 2, "edit").unwrap();
        for (from, index) in [("a", 0), ("b", 1), ("d", 2)] {
            let g = resolve_version_group(&c, from, 2).unwrap().unwrap();
            assert_eq!((ids(&g), g.current_index), (vec!["a", "b", "d"], index), "from {from}");
        }
        assert_eq!(resolve_version_group(&c, "a", 1).unwrap(), None);
        assert_eq!(resolve_version_group(&c, "a", 3).unwrap(), None);
    }

    #[test]
    fn a_deep_leaf_keeps_its_ancestors_group_for_the_inherited_prefix() {
        let c = db();
        record_branch(&c, "b", "a", "m", 2, "edit").unwrap(); // b diverges from a at ordinal 2
        record_branch(&c, "e", "b", "m", 4, "edit").unwrap(); // e diverges from b at ordinal 4
        // from e, ordinal 2 lies in the inherited prefix: the group of a and b, with e standing for b
        let g = resolve_version_group(&c, "e", 2).unwrap().unwrap();
        assert_eq!((ids(&g), g.current_index), (vec!["a", "b"], 1));
        let g = resolve_version_group(&c, "e", 4).unwrap().unwrap();
        assert_eq!((ids(&g), g.current_index), (vec!["b", "e"], 1));
        let map = resolve_version_map(&c, "e").unwrap();
        assert_eq!(map, json!({"2": {"ids": ["a", "b"], "currentIndex": 1}, "4": {"ids": ["b", "e"], "currentIndex": 1}}));
        // from the root, e's edit of b is not a version of any message a has (its group hangs under b, which a is not)
        assert_eq!(resolve_version_map(&c, "a").unwrap(), json!({"2": {"ids": ["a", "b"], "currentIndex": 0}}));
        assert_eq!(resolve_version_group(&c, "a", 4).unwrap(), None);
    }

    #[test]
    fn version_map_skips_rows_without_an_ordinal_and_is_empty_for_a_lone_chat() {
        let c = db();
        assert_eq!(resolve_version_map(&c, "solo").unwrap(), json!({}));
        // a row from before fork_ordinal existed: only (child, parent) and a root
        c.execute("INSERT INTO chat_branches(child,parent,root_id) VALUES('old','a','a')", []).unwrap();
        assert_eq!(resolve_version_map(&c, "a").unwrap(), json!({}));
        record_branch(&c, "b", "a", "m", 2, "edit").unwrap();
        assert_eq!(resolve_version_map(&c, "a").unwrap(), json!({"2": {"ids": ["a", "b"], "currentIndex": 0}}));
    }

    #[test]
    fn version_map_keys_ascend_as_numbers_not_as_text() {
        let c = db();
        for (child, ordinal) in [("x10", 10), ("x2", 2), ("x1", 1)] {
            record_branch(&c, child, "a", "m", ordinal, "edit").unwrap();
        }
        let map = resolve_version_map(&c, "a").unwrap();
        assert_eq!(map.as_object().unwrap().keys().collect::<Vec<_>>(), ["1", "2", "10"]);
    }

    #[test]
    fn only_edit_hops_collapse_and_a_fork_anchors_its_own_group() {
        let c = db();
        record_branch(&c, "b", "a", "m", 2, "edit").unwrap();
        record_branch(&c, "f", "b", "m", 3, "fork").unwrap();
        record_branch(&c, "g", "f", "m", 4, "edit").unwrap();
        c.execute("INSERT INTO chat_branches(child,parent,root_id) VALUES('legacy','a','a')", []).unwrap(); // no kind: a fork
        let edits = edit_parents(&c).unwrap();
        for (session, group) in [("a", "a"), ("b", "a"), ("f", "f"), ("g", "f"), ("legacy", "legacy"), ("elsewhere", "elsewhere")] {
            assert_eq!(collapse_group_id(&edits, session), group, "{session}");
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Item(&'static str, bool, Option<i64>);

    fn collapse(edits: &HashMap<String, String>, items: Vec<Item>) -> Vec<&'static str> {
        collapse_trees_to_heads(edits, items, |i| i.0, |i| i.1, |i| i.2).into_iter().map(|i| i.0).collect()
    }

    #[test]
    fn a_group_collapses_to_its_most_recently_active_node_and_ties_keep_the_first() {
        let edits = HashMap::from([("b".to_owned(), "a".to_owned()), ("d".to_owned(), "a".to_owned())]);
        // a, b, d are one group; b is the most recently active
        assert_eq!(collapse(&edits, vec![Item("a", false, Some(1)), Item("x", false, Some(5)), Item("b", false, Some(9)), Item("d", false, Some(3))]), ["b", "x"]);
        // a tie keeps the first seen (the reference replaces only on a strictly newer time)
        assert_eq!(collapse(&edits, vec![Item("d", false, Some(4)), Item("b", false, Some(4))]), ["d"]);
        // an unreadable time never replaces, and is replaced by nothing either
        assert_eq!(collapse(&edits, vec![Item("a", false, None), Item("b", false, Some(1))]), ["a"]);
    }

    #[test]
    fn pinned_rows_pass_through_first_and_untouched() {
        let edits = HashMap::from([("b".to_owned(), "a".to_owned())]);
        assert_eq!(collapse(&edits, vec![Item("b", false, Some(9)), Item("a", true, Some(1)), Item("z", false, Some(2))]), ["a", "b", "z"]);
        // two pinned nodes of one group both stay
        assert_eq!(collapse(&edits, vec![Item("a", true, Some(1)), Item("b", true, Some(2))]), ["a", "b"]);
    }
}
