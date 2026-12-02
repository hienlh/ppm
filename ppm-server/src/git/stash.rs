use super::*;
use std::path::Path as Directory;

async fn list(repo: &Directory) -> Vec<Value> {
    let raw = git(
        repo,
        &["stash", "list", "-z", "--format=%H%x1f%P%x1f%gs%x1f%cI"],
    )
    .await
    .unwrap_or_default();
    raw.split_terminator('\0').enumerate().filter_map(|(index,record)|{
        let mut fields=record.split('\x1f');
        let hash=fields.next()?;let parents=fields.next()?;let subject=fields.next()?;let date=fields.next()?;
        let mut branch=None;let mut message=subject;
        if let Some((name,msg))=subject.strip_prefix("On ").and_then(|s|s.split_once(": ")){branch=Some(name);message=msg;}
        else if let Some((name,msg))=subject.strip_prefix("WIP on ").and_then(|s|s.split_once(": ")){
            branch=Some(name);
            message=msg.split_once(' ').filter(|(h,_)|h.bytes().all(|b|b.is_ascii_hexdigit())).map_or(msg,|(_,s)|s);
        }
        Some(json!({"index":index,"hash":hash,"base":parents.split_whitespace().next(),"branch":branch,"message":message,"date":date}))
    }).collect()
}

pub(super) async fn get_list(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    Ok(api::ok(json!(list(&repo(s, name, &q).await?).await)))
}
async fn apply(path: &Directory, action: &str, body: &Value) -> Result<Value, Failure> {
    if action == "stash" {
        let top = ["rev-parse", "-q", "--verify", "refs/stash"];
        let before = git(path, &top).await.ok();
        let mut args = vec!["stash", "push"];
        if body["includeUntracked"] == true {
            args.push("--include-untracked")
        }
        if let Some(msg) = body["message"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            args.extend(["-m", msg]);
        }
        git(path, &args).await?;
        let after = git(path, &top).await.ok();
        let entry = if before != after {
            list(path)
                .await
                .into_iter()
                .find(|r| r["hash"].as_str() == after.as_deref().map(str::trim))
        } else {
            None
        };
        return Ok(json!({"stashed":entry.is_some(),"stash":entry}));
    }
    if !body["index"].is_number() || !body["hash"].is_string() {
        return Err(bad("Missing: index, hash"));
    }
    let failure = |msg: &str| Failure(StatusCode::INTERNAL_SERVER_ERROR, msg.to_owned());
    let index = body["index"]
        .as_u64()
        .ok_or_else(|| failure("Invalid stash index."))?;
    let hash = body["hash"].as_str().unwrap();
    if !(40..=64).contains(&hash.len())
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(failure("Invalid stash id."));
    }
    let reference = format!("stash@{{{index}}}");
    if git(path, &["rev-parse", "--verify", "-q", &reference])
        .await
        .unwrap_or_default()
        .trim()
        != hash
    {
        return Err(failure("The stash list changed. Reload it and try again."));
    }
    if action == "drop" {
        git(path, &["stash", "drop", &reference]).await?;
        return Ok(json!({"drop":true}));
    }
    let restored = match git(path, &["stash", action, "--index", &reference]).await {
        Ok(_) => true,
        Err(e) if e.1.to_ascii_lowercase().contains("conflicts in index") => {
            git(path, &["stash", action, &reference]).await?;
            false
        }
        Err(e) => return Err(failure(e.1.trim())),
    };
    Ok(json!({(action):true,"indexRestored":restored}))
}
pub(super) async fn change(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = apply(
        &path,
        uri.path().rsplit('/').next().unwrap(),
        &body.map(|x| x.0).unwrap_or_default(),
    )
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result.map(api::ok)
}
