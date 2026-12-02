use super::{engine, group, members};
use crate::{api, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket},
        Path, Query, State, WebSocketUpgrade,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tokio::sync::broadcast;

pub async fn upgrade(
    State(s): State<Server>,
    Path((_, id)): Path<(String, String)>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    ws: api::MaybeUpgrade,
) -> Response {
    if !api::ws_authorized(&s, raw.as_deref()).await {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    let ws = match api::upgrade_of(ws) { Ok(w) => w, Err(r) => return r };
    ws.on_upgrade(move |socket| serve(s, id, socket))
}

async fn serve(s: Server, id: String, mut ws: WebSocket) {
    let (mut rx, replay) = s.group_runs.subscribe(&id);
    let key = id.clone();
    let initial = api::db(s.clone(), move |db| {
        let g = group(db, &key)?;
        let roster:Vec<_> = members(db,&key)?.into_iter().map(|m| json!({
            "id":m["id"],"name":m["name"],"role":m["role"],"status":m["status"],"color":m["color"]
        })).collect();
        Ok(json!({"type":"group_state","groupId":key,"status":g["status"],"members":roster}))
    })
    .await;
    if let Ok(greeting) = initial {
        for frame in std::iter::once(greeting).chain(replay) {
            if ws
                .send(Message::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
    }
    let mut ping = tokio::time::interval(Duration::from_secs(15));
    ping.tick().await;
    loop {
        let frame = tokio::select! {
            _ = ping.tick() => json!({"type":"ping"}),
            event = rx.recv() => match event {
                Ok((key,frame)) if key==id => frame,
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(_) => break,
            },
            incoming = ws.recv() => {
                let raw = match incoming {
                    Some(Ok(Message::Text(text))) => text.as_bytes().to_vec(),
                    Some(Ok(Message::Binary(bytes))) => bytes.to_vec(),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => continue,
                };
                let msg = serde_json::from_slice::<Value>(&raw);
                let error = match msg {
                    Err(_) => "invalid JSON".to_owned(),
                    Ok(m) if m["type"]=="message" => {
                        let Some(content)=m["content"].as_str().map(str::trim).filter(|v|!v.is_empty()) else{
                            if ws.send(Message::Text(json!({"type":"error","message":"empty message"}).to_string().into())).await.is_err(){break}
                            continue;
                        };
                        match engine::start(s.clone(),id.clone(),content.into()).await {
                            Ok(()) => continue,
                            Err(e) => e.1,
                        }
                    }
                    Ok(m) if m["type"]=="stop" => { let _=engine::stop(&s,&id).await; continue }
                    _ => continue,
                };
                json!({"type":"error","message":error})
            }
        };
        if ws
            .send(Message::Text(frame.to_string().into()))
            .await
            .is_err()
        {
            break;
        }
    }
}
