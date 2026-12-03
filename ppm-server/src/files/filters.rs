use super::*;

const KEYS: [(&str, &str); 3] = [
    ("filesExclude", "files.exclude"),
    ("searchExclude", "files.searchExclude"),
    ("useIgnoreFiles", "files.useIgnoreFiles"),
];
fn read(db: &Connection) -> Result<Value, Failure> {
    let mut v = json!({"filesExclude":[],"searchExclude":[],"useIgnoreFiles":true});
    for (field, key) in KEYS {
        if let Some(raw) = db
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            v[field] = serde_json::from_str(&raw)?;
        }
    }
    Ok(v)
}
fn validate(v: &mut Value, prefix: &str) -> Result<(), Failure> {
    for (field, _) in KEYS {
        if let Some(value) = v.get_mut(field) {
            if field == "useIgnoreFiles" {
                if !value.is_boolean() {
                    return Err(bad(format!("{prefix}{field} must be a boolean")));
                }
            } else {
                let array = value
                    .as_array_mut()
                    .ok_or_else(|| bad(format!("{prefix}{field} must be an array")))?;
                array.retain(Value::is_string);
                array.truncate(200);
            }
        }
    }
    Ok(())
}
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/files", get(global).patch(update_global))
        .route(
            "/api/projects/{project}/settings",
            get(project).patch(update_project),
        )
}
async fn global(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(read(db)?))).await
}
async fn update_global(State(s): State<Server>, crate::body::Body(mut body, _): crate::body::Body<Value, crate::body::Caught400>) -> Reply {
    validate(&mut body, "")?;
    api::db(s,move|db|{
        let tx=db.transaction()?;
        for(field,key)in KEYS{
            if let Some(v)=body.get(field){
                tx.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",rusqlite::params![key,v.to_string()])?;
            }
        }
        let result=read(&tx)?;
        tx.commit()?;
        Ok(api::ok(result))
    }).await
}
fn load_project(db: &Connection, name: &str) -> Result<Value, Failure> {
    let stored: Option<Option<String>> = db
        .query_row("SELECT filters FROM projects WHERE name=?1", [name], |r| {
            r.get(0)
        })
        .optional()?;
    let filters = stored
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, format!("Project not found: {name}")))?;
    let mut result = json!({});
    if let Some(raw) = filters {
        result["files"] = serde_json::from_str(&raw)?;
    }
    let extra: Option<String> = db
        .query_row(
            "SELECT extra FROM project_settings WHERE name=?1",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw) = extra {
        if let Value::Object(m) = serde_json::from_str(&raw)? {
            result.as_object_mut().unwrap().extend(m);
        }
    }
    Ok(result)
}
async fn project(State(s): State<Server>, Path(name): Path<String>) -> Reply {
    api::db(s, move |db| Ok(api::ok(load_project(db, &name)?))).await
}
async fn update_project(
    State(s): State<Server>,
    Path(name): Path<String>,
    req: axum::extract::Request,
) -> Reply {
    let project = name.clone();
    api::db(s.clone(), move |db| load_project(db, &project).map(drop)).await?;
    // The project is looked up before the body is read.
    let bytes = crate::body::read(req).await?;
    api::db(s,move|db|{
        let tx=db.transaction()?;
        let mut result=load_project(&tx,&name)?;
        let mut body=crate::body::parse_or_failure(&bytes,StatusCode::BAD_REQUEST)?;
        if let Some(f)=body.get_mut("files"){validate(f,"files.")?;}
        let Value::Object(mut patch)=body else {return Err(bad("Patch must be a plain object"));};
        if let Some(err) = crate::smart_approval::project_settings::project_settings_patch_error(&patch) {
            return Err(bad(err));
        }
        for key in [
            crate::smart_approval::project_settings::PROJECT_PROD_KEYWORDS_KEY,
            crate::smart_approval::project_settings::PROJECT_PROD_HOSTS_KEY,
        ] {
            if patch.get(key).is_some_and(Value::is_array) {
                let cleaned = crate::smart_approval::project_settings::clean_markers(patch.get(key));
                patch.insert(key.to_owned(), json!(cleaned));
            }
        }
        for (key,value) in patch {
            match (result.get_mut(&key),value) {
                (Some(Value::Object(previous)),Value::Object(fields))=>previous.extend(fields),
                (_,other)=>result[key]=other,
            }
        }
        let extra=result.as_object_mut().ok_or_else(||bad("Project settings must be an object"))?;
        let files=extra.remove("files").map(|v|v.to_string());
        tx.execute("UPDATE projects SET filters=?1 WHERE name=?2",rusqlite::params![files,name])?;
        tx.execute("INSERT INTO project_settings(name,extra) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET extra=excluded.extra",rusqlite::params![name,result.to_string()])?;
        let saved=load_project(&tx,&name)?;
        tx.commit()?;
        Ok(api::ok(saved))
    }).await
}
