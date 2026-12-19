use super::snapshots::{self, Tree};
use crate::{
    api::{self, bad, Failure},
    files::project::{descriptor_path, Project},
    Server,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, io::Write};
const JOURNAL: &str = "restore-journal.json";
fn io(e: std::io::Error) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn valid_id(id: &str) -> bool {
    regex::Regex::new(r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{4}$")
        .unwrap()
        .is_match(id)
}
#[derive(Serialize, Deserialize)]
struct Journal {
    id: String,
    tmp: String,
    phase: String,
    names: BTreeSet<String>,
}
impl Journal {
    fn valid(&self) -> bool {
        valid_id(&self.id)
            && self.tmp == format!("tmp-{}", self.id)
            && matches!(self.phase.as_str(), "staged" | "swapping")
            && self.names.iter().all(|n| {
                !n.is_empty()
                    && n.len() <= 255
                    && !matches!(n.as_str(), "." | ".." | ".design")
                    && !n.contains(['/', '\\', '\0'])
            })
    }
    fn save(&self, dot: &fs::File) -> Result<(), Failure> {
        let mut staging = tempfile::NamedTempFile::new_in(descriptor_path(dot)).map_err(io)?;
        staging.write_all(&serde_json::to_vec(self)?).map_err(io)?;
        staging
            .persist(descriptor_path(dot).join(JOURNAL))
            .map_err(|e| io(e.error))?;
        Ok(())
    }
}
fn names(root: &Project, rel: &str) -> Result<BTreeSet<String>, Failure> {
    let dir = root.directory(rel)?;
    fs::read_dir(descriptor_path(&dir))
        .map_err(io)?
        .map(|e| {
            e.map_err(io).and_then(|e| {
                e.file_name()
                    .into_string()
                    .map_err(|_| bad("Invalid filename"))
            })
        })
        .collect()
}
fn finish(root: &Project, j: &Journal) -> Result<(), Failure> {
    let staging = format!(".design/{}", j.tmp);
    if j.phase == "swapping" {
        let pending = names(root, &staging)?;
        for name in names(root, "")? {
            if name != ".design" && (!j.names.contains(&name) || pending.contains(&name)) {
                root.remove(&name)?;
            }
        }
        for name in pending.intersection(&j.names) {
            root.rename(&format!("{staging}/{name}"), name)?;
        }
    }
    root.remove(&format!(".design/{JOURNAL}"))?;
    root.remove(&staging)
}
pub(crate) fn recover(root: &Project) -> Result<(), Failure> {
    let dot = match root.directory(".design") {
        Ok(v) => v,
        Err(e) if e.0 == StatusCode::NOT_FOUND => return Ok(()),
        Err(e) => return Err(e),
    };
    let path = descriptor_path(&dot).join(JOURNAL);
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Ok(());
    }
    let raw = root.bytes(&format!(".design/{JOURNAL}"))?;
    match serde_json::from_slice::<Journal>(&raw) {
        Ok(j) if j.valid() => finish(root, &j),
        _ => root.remove(&format!(".design/{JOURNAL}")),
    }
}
pub(crate) async fn list(
    State(s): State<Server>,
    Path((name, slug)): Path<(String, String)>,
) -> Result<Json<Value>, Failure> {
    let state = s.clone();
    api::db(s, move |db| {
        let project = api::project_path(db, &name)?;
        // The reference's `resolveDesignDir` names the design, not the file the open failed on.
        let root = snapshots::root(&state, &project, &slug).map_err(|e| {
            if e.0 == StatusCode::NOT_FOUND {
                Failure(StatusCode::NOT_FOUND, format!("Design not found: {slug}"))
            } else {
                e
            }
        })?;
        Ok(api::ok(json!(snapshots::history(&root)?)))
    })
    .await
}
pub(crate) async fn apply(
    State(s): State<Server>,
    Path((name, slug, id)): Path<(String, String, String)>,
) -> Result<Json<Value>, Failure> {
    if !valid_id(&id) {
        return Err(bad("Invalid snapshot id"));
    }
    let _held = crate::design_comments::store::lock_by_name(&s, &name, &slug).await?;
    let state = s.clone();
    // No database write lock: the design's own lock (`_held`) keeps every change to it and to its share links in turn,
    // and the whole tree is read, copied and swapped below, which must not hold up every other write in PPM.
    api::db(s, move |db| {
        let project = api::project_path(db, &name)?;
        let root = snapshots::root(&state, &project, &slug)?;
        recover(&root)?;
        if !snapshots::history(&root)?
            .iter()
            .any(|meta| meta["id"] == id)
        {
            return Err(Failure(
                StatusCode::NOT_FOUND,
                format!("Snapshot not found: {id}"),
            ));
        }
        let before = Tree::read(&root)?;
        let previous = snapshots::take(
            db,
            &project,
            &slug,
            &root,
            &before,
            "pre-restore",
            Some(&id),
        )?;
        let pin = super::links::pin(&state, &project, &slug, &id)
            .ok_or_else(|| bad("Missing snapshot files"))?;
        let files =
            Project::open(pin.files, &state.home, &slug, state.protected.clone())?.confined();
        let target = Tree::read(&files)?;
        let dot = root.directory(".design")?;
        let tmp = format!("tmp-{id}");
        let stage = descriptor_path(&dot).join(&tmp);
        if stage.symlink_metadata().is_ok() {
            root.remove(&format!(".design/{tmp}"))?;
        }
        target.write(&stage)?;
        let mut journal = Journal {
            id: id.clone(),
            names: names(&root, &format!(".design/{tmp}"))?,
            tmp,
            phase: "staged".into(),
        };
        journal.save(&dot)?;
        journal.phase = "swapping".into();
        journal.save(&dot)?;
        finish(&root, &journal)?;
        let _=state.events.send(json!({"type":"design:history_changed","projectName":name,"slug":slug}).to_string());
        let _=state.events.send(json!({"type":"design:list_changed","projectName":name}).to_string());
        Ok(api::ok(json!({"restored":id,"previousStateId":previous})))
    })
    .await
}
