use super::*;
use axum::body::Bytes;
use std::sync::LazyLock;

fn one_line(text: &str) -> String {
    static TAG: LazyLock<regex::Regex> = LazyLock::new(|| {
        let invisible = r"[\s\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}]*";
        let pattern =
            format!("(?i)<({invisible}/?{invisible}p{invisible}p{invisible}m{invisible}-)");
        regex::Regex::new(&pattern).expect("valid PPM tag pattern")
    });
    TAG.replace_all(
        &text.split_whitespace().collect::<Vec<_>>().join(" "),
        "‹$1",
    )
    .into_owned()
}

pub(super) async fn decide(
    State(s): State<Server>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let b = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    let Some(expected) = lifecycle::revision(&b["revision"]) else {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "revision is required: the task's revision as last read",
        ));
    };
    let Some(option) = b["optionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return Ok(config::fail(
            StatusCode::BAD_REQUEST,
            "invalid",
            "optionId is required",
        ));
    };
    let chats = s.chats.clone();
    let events = s.events.clone();
    let result=api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let Some(task)=list::one(&tx,&chats,&id)?else{return Ok(Err(detail::missing(&tx,&id)?));};
        let key=task["projectKey"].as_str().unwrap();
        let manager = tx
            .query_row("SELECT session_id FROM manager_chats WHERE project_key=?", [key], |r| r.get::<_, String>(0))
            .optional()?
            .map(|m| resolve_chat_session(&tx, &m).map(|opt| opt.map(|i| i.live_id).unwrap_or(m)))
            .transpose()?;
        let target_raw = task["workingSessionId"].as_str().or(manager.as_deref());
        let resolved_target = match target_raw {
            Some(t) => resolve_chat_session(&tx, t)?,
            None => None,
        };
        let valid = resolved_target.as_ref().is_some_and(|info| {
            info.project_path.as_deref() == Some(key)
                && info.project.as_deref().is_some_and(|p| p != "__assistant__")
                && !info.is_design
        });
        if !valid {
            return Ok(Err(config::fail(
                StatusCode::CONFLICT,
                "no_session",
                "No chat works on this task and the project has no manager chat: start a chat first",
            )));
        }
        let target = resolved_target.unwrap().live_id;
        if task["revision"]!=expected{
            let rev=&task["revision"];
            return Ok(Err((StatusCode::CONFLICT,Json(json!({"ok":false,"code":"stale","revision":rev,"error":format!("The task changed since it was read: it is now at revision {rev}. Read it again and retry.")})))));
        }
        let mut decision=task["decision"].clone();
        let Some(options)=decision["options"].as_array()else{return Ok(Err(config::fail(StatusCode::BAD_REQUEST,"invalid","This task is not a decision")));};
        let Some((i,item))=options.iter().enumerate().find(|(_,v)|v["id"]==option)else{return Ok(Err(config::fail(StatusCode::BAD_REQUEST,"invalid",format!("No option {option} on this decision"))));};
        let text=format!("Decision on {} \"{}\": {} — {}",task["ref"].as_str().unwrap(),one_line(task["title"].as_str().unwrap()),char::from(b'A'+i as u8),one_line(item["label"].as_str().unwrap()));
        let now=jiff::Timestamp::now().as_millisecond();
        decision["chosen"]=json!({"optionId":option,"at":now,"by":"You"});
        write::apply_revision(&tx,key,&id,&vec![("decision".into(),decision)],&task,now,Some("decided"))?;
        let task=list::one(&tx,&chats,&id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        tx.commit()?;
        let _=events.send(json!({"type":"tasks:changed","project":task["project"],"taskIds":[id]}).to_string());
        Ok(Ok((target,manager,text,task)))
    }).await?;
    let (target, manager, text, task) = match result {
        Ok(v) => v,
        Err(reply) => return Ok(reply),
    };
    let result = crate::chat::socket::send_project_turn(
        s,
        task["project"].as_str().unwrap().into(),
        target.clone(),
        text,
    )
    .await;
    let mut answer = json!({"task":task,"managerPrompt":manager.is_some() && (result.is_err()||manager.as_ref()!=Some(&target)),"delivered":null,"sessionId":target});
    match result {
        Ok(queued) => answer["delivered"] = json!(if queued { "queued" } else { "started" }),
        Err(e) => answer["deliveryError"] = json!(e.1),
    }
    Ok((StatusCode::OK, api::ok(answer)))
}
