use super::*;
pub(crate) const PROJECT: &str = "__assistant__";
pub(crate) fn main_id(db: &Connection) -> Result<Option<String>, Failure> {
    Ok(db
        .query_row(
            "SELECT session_id FROM assistant_main WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}
fn main_ref(id: Option<String>) -> Value {
    id.map_or(
        Value::Null,
        |id| json!({"providerId":"claude","sessionId":id}),
    )
}
fn announce(s: &Server, id: Option<&str>) {
    let _ = s.events.send(
        json!({"type":"assistant:main_session_changed","providerId":id.map(|_|"claude"),"sessionId":id})
            .to_string(),
    );
}
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route(
            "/api/project/__assistant__/chat/sessions/{id}",
            axum::routing::delete(remove),
        )
        .route(
            "/api/assistant/main-session",
            get(main_session).put(set_main),
        )
}
async fn main_session(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(json!({"main":main_ref(main_id(db)?)})))).await
}
async fn set_main(State(s): State<Server>, raw: Bytes) -> Reply {
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let id = super::managers::valid_id(body["sessionId"].as_str())?.to_owned();
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let provider:Option<String>=tx.query_row("SELECT provider FROM assistant_sessions WHERE id=?",[&id],|r|r.get(0)).optional()?;
        match provider.as_deref(){None=>return Err(api::bad("Not a PPM Assistant session")),Some("claude")=>(),_=>return Err(api::bad("The main session runs on Claude for now"))}
        let prev=main_id(&tx)?;
        tx.execute("INSERT INTO assistant_main VALUES(1,?) ON CONFLICT(singleton) DO UPDATE SET session_id=excluded.session_id",[&id])?;
        tx.commit()?;
        if prev.as_ref()!=Some(&id){announce(&s,Some(&id));}
        Ok(api::ok(json!({"main":main_ref(Some(id))})))
    }).await
}
pub(crate) async fn create(
    s: Server,
    title: String,
    provider: String,
) -> Result<(StatusCode, axum::Json<Value>), Failure> {
    let path = s.home.join("assistant/ppm");
    std::fs::create_dir_all(&path).map_err(|e| api::bad(e.to_string()))?;
    api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id=uuid::Uuid::new_v4().to_string();
        let created=jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        tx.execute("INSERT INTO assistant_sessions VALUES(?,?,?,?)",params![id,provider,title,created])?;
        let adopted=provider=="claude" && tx.execute("INSERT OR IGNORE INTO assistant_main VALUES(1,?)",[&id])?==1;
        tx.commit()?;
        if adopted{announce(&s,Some(&id));}
        Ok((StatusCode::CREATED,api::ok(json!({"id":id,"providerId":provider,"title":title,"projectName":PROJECT,"projectPath":path,"createdAt":created}))))
    }).await
}

async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_branches WHERE parent=?)",
            [&id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Failure(
                StatusCode::CONFLICT,
                "Cannot delete: this session has edited versions branched from it".into(),
            ));
        }
        let was_main = main_id(&tx)?.as_ref() == Some(&id);
        if tx.execute("DELETE FROM assistant_sessions WHERE id=?", [&id])? == 0 {
            return Err(Failure(StatusCode::NOT_FOUND, "Session not found".into()));
        }
        if was_main {
            tx.execute("INSERT INTO settings(key,value) VALUES('assistant',json_object('main_session',NULL)) ON CONFLICT(key) DO UPDATE SET value=json_set(value,'$.main_session',NULL)", [])?;
        }
        tx.commit()?;
        if was_main {
            // The main-session pointer and the row were removed together.
            announce(&s, None);
        }
        s.devices.drop_session(&s.chats.assistant_canonical(&id));
        super::device_broker::forget_session(&id);
        Ok(api::ok(json!({"deleted":id})))
    })
    .await
}
