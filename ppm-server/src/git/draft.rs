use super::*;
use rusqlite::{Connection, OptionalExtension};

fn read(db: &Connection, key: &str) -> Result<Value, Failure> {
    let row = db
        .query_row(
            "SELECT message,updated FROM git_commit_drafts WHERE repo=?",
            [key],
            |r| Ok(json!({"message":r.get::<_,String>(0)?,"updatedAt":r.get::<_,String>(1)?})),
        )
        .optional()?;
    Ok(row.unwrap_or_else(|| json!({"message":"","updatedAt":null})))
}

fn write(db: &Connection, key: &str, message: &str) -> Result<Value, Failure> {
    let units = message.encode_utf16().take(50 * 1024).collect::<Vec<_>>();
    let text = String::from_utf16_lossy(&units);
    if text.trim().is_empty() {
        db.execute("DELETE FROM git_commit_drafts WHERE repo=?", [key])?;
    } else {
        db.execute("INSERT INTO git_commit_drafts(repo,message,updated) VALUES (?,?,datetime('now')) ON CONFLICT(repo) DO UPDATE SET message=excluded.message,updated=excluded.updated",rusqlite::params![key,text])?;
    }
    read(db, key)
}

fn notify(s: &Server, name: &str, key: &str, draft: &Value, client: Option<&str>) {
    let _=s.events.send(json!({"type":"git:commit-draft","projectName":name,"repo":key,"message":draft["message"],"updatedAt":draft["updatedAt"],"clientId":client}).to_string());
}

pub(super) async fn get_draft(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s.clone(), name, &q).await?;
    let key = path
        .canonicalize()
        .map(|p| crate::platform::strip_windows_verbatim_path(&p))
        .unwrap_or(path);
    api::db(s, move |db| read(db, &key.to_string_lossy()))
        .await
        .map(api::ok)
}
pub(super) async fn put_draft(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let body = body.map(|x| x.0).unwrap_or_default();
    let message = body["message"]
        .as_str()
        .ok_or_else(|| bad("Missing: message"))?
        .to_owned();
    let key = path
        .canonicalize()
        .map(|p| crate::platform::strip_windows_verbatim_path(&p))
        .unwrap_or_else(|_| path.clone());
    let draft = api::db(s.clone(), move |db| {
        let tx = db.transaction()?;
        let v = write(&tx, &key.to_string_lossy(), &message)?;
        tx.commit()?;
        Ok(v)
    })
    .await?;
    notify(
        &s,
        &name,
        &path.to_string_lossy(),
        &draft,
        body["clientId"].as_str(),
    );
    Ok(api::ok(draft))
}

pub(super) async fn commit(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    crate::body::Body(b, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = async {
        let message = b["message"].as_str().unwrap_or("");
        let amend = b["amend"] == true;
        if amend {
            let head=git(&path,&["rev-parse","--verify","HEAD"]).await?;
            if changes::pushed(&path,head.trim()).await? {return Err(Failure(StatusCode::CONFLICT,"This commit is already on the remote, so amending it would rewrite pushed history.".into()))}
        }
        if !amend && message.is_empty() {
            return Err(bad("Missing: message"));
        }
        let key = path
            .canonicalize()
            .map(|p| crate::platform::strip_windows_verbatim_path(&p))
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .into_owned();
        let copy = key.clone();
        let before = api::db(s.clone(), move |db| read(db, &copy)).await?;
        let mut args = vec!["commit"];
        if amend {
            args.push("--amend")
        }
        if amend && message.trim().is_empty() {
            args.push("--no-edit")
        } else {
            args.extend(["-m", message])
        }
        if b["signoff"] == true {
            args.push("--signoff")
        }
        git(&path, &args).await?;
        let hash = git(&path, &["rev-parse", "HEAD"]).await?;
        let message = message.trim().to_owned();
        let cleared = api::db(s.clone(), move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current = read(&tx, &key)?;
            let cleared = if current["message"] == before["message"]
                || current["message"].as_str().unwrap_or("").trim() == message
            {
                Some(write(&tx, &key, "")?)
            } else {
                None
            };
            tx.commit()?;
            Ok(cleared)
        })
        .await?;
        if let Some(draft) = cleared {
            notify(&s, &name, &path.to_string_lossy(), &draft, None)
        }
        Ok(api::ok(json!({"hash":hash.trim()})))
    }
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
    result
}

pub(super) async fn undo(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = async {
        let body = body.map(|v| v.0).unwrap_or_default();
        let hash = body["hash"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("Missing: hash"))?;
        let refuse = |msg: &str| Failure(StatusCode::CONFLICT, msg.into());
        if !(40..=64).contains(&hash.len())
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(refuse("Invalid commit id."));
        }
        let head = git(&path, &["rev-parse", "--verify", "HEAD"])
            .await
            .map_err(|_| refuse("There is no commit to undo."))?;
        let head = head.trim();
        if !head.starts_with(hash) {
            return Err(refuse(&format!(
                "The last commit is no longer {}, so nothing was undone.",
                &hash[..7]
            )));
        }
        if let Some(op) = operation::current(&path).await {
            return Err(refuse(&format!(
                "Finish or abort the {} first.",
                op["kind"].as_str().unwrap()
            )));
        }
        let parent = git(&path, &["rev-parse", "--verify", &format!("{head}~1")])
            .await
            .map_err(|_| refuse("The first commit of a repository cannot be undone this way."))?;
        if changes::pushed(&path, head).await? {
            return Err(refuse(
                "This commit is already on the remote, so undoing it would rewrite pushed history.",
            ));
        }
        let msg = git(&path, &["log", "-1", "--format=%B", head])
            .await?
            .trim_end_matches('\n')
            .to_owned();
        git(
            &path,
            &[
                "update-ref",
                "-m",
                &format!("undo commit {}", &head[..7]),
                "HEAD",
                parent.trim(),
                head,
            ],
        )
        .await
        .map_err(|e| refuse(e.1.trim()))?;
        let key = path
            .canonicalize()
            .map(|p| crate::platform::strip_windows_verbatim_path(&p))
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .into_owned();
        let text = msg.clone();
        let (draft, changed) = api::db(s.clone(), move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let old = read(&tx, &key)?;
            let changed = old["message"].as_str().unwrap_or("").trim().is_empty();
            let draft = if changed {
                write(&tx, &key, &text)?
            } else {
                old
            };
            tx.commit()?;
            Ok((draft, changed))
        })
        .await?;
        if changed {
            notify(&s, &name, &path.to_string_lossy(), &draft, None)
        }
        Ok(api::ok(json!({"hash":head,"message":msg,"draft":draft})))
    }
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
    result
}
