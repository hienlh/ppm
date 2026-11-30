use super::*;

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str, Failure> {
    body[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad(format!("Missing: {key}")))
}
pub(super) fn reference<'a>(v: &'a str, key: &str, status: StatusCode) -> Result<&'a str, Failure> {
    let v = v.trim();
    if v.is_empty()
        || v.starts_with(['-', '+'])
        || v.contains("..")
        || v.bytes()
            .any(|b| b.is_ascii_control() || br"~^:?*[]\".contains(&b))
    {
        return Err(Failure(
            status,
            format!("Invalid git ref for {key}: \"{v}\""),
        ));
    }
    Ok(v)
}
fn hash(v: &str) -> Result<&str, Failure> {
    let v = v.trim();
    if !(4..=64).contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad(format!("Invalid commit hash for hash: \"{v}\"")));
    }
    Ok(v)
}
async fn apply(repo: &std::path::Path, action: &str, b: &Value) -> Result<Value, Failure> {
    let (args, result) = match action {
        "create" => {
            let raw = required(b, "name")?;
            let name = reference(raw, "name", StatusCode::INTERNAL_SERVER_ERROR)?;
            let from = reference(
                b["from"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("HEAD"),
                "from",
                StatusCode::INTERNAL_SERVER_ERROR,
            )?;
            (vec!["checkout", "-b", name, from], json!({"created":raw}))
        }
        "checkout" => {
            let raw = required(b, "ref")?;
            let mut args = vec!["checkout"];
            match b["mode"].as_str().unwrap_or("checkout") {
                "track" => args.push("-t"),
                "detach" => args.push("--detach"),
                "checkout" | "" => {}
                mode => return Err(bad(format!("Unknown checkout mode: \"{mode}\""))),
            }
            args.extend([
                reference(raw, "ref", StatusCode::INTERNAL_SERVER_ERROR)?,
                "--",
            ]);
            (args, json!({"checkedOut":raw}))
        }
        "delete" => {
            let name = reference(required(b, "name")?, "name", StatusCode::BAD_REQUEST)?;
            (
                vec!["branch", if b["force"] == true { "-D" } else { "-d" }, name],
                json!({"deleted":name}),
            )
        }
        "merge" => {
            let src = reference(required(b, "source")?, "source", StatusCode::BAD_REQUEST)?;
            (vec!["merge", src], json!({"merged":src}))
        }
        "cherry-pick" => {
            let h = hash(required(b, "hash")?)?;
            (vec!["cherry-pick", h], json!({"cherryPicked":h}))
        }
        "revert" => {
            let h = hash(required(b, "hash")?)?;
            (vec!["revert", "--no-edit", h], json!({"reverted":h}))
        }
        "tag" => {
            let tag = reference(required(b, "name")?, "name", StatusCode::BAD_REQUEST)?;
            let mut args = vec!["tag", tag];
            if let Some(v) = b["hash"].as_str().filter(|v| !v.is_empty()) {
                args.push(hash(v)?)
            }
            (args, json!({"tagged":tag}))
        }
        _ => unreachable!(),
    };
    git(repo, &args).await?;
    Ok(result)
}

pub(super) async fn change(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    Json(b): Json<Value>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = apply(&path, uri.path().rsplit('/').next().unwrap(), &b).await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
    result.map(api::ok)
}
