use super::store;
use crate::{api, database::ppm_password, Server};
use axum::{
    extract::{OriginalUri, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::rand::{SecureRandom, SystemRandom};
use scrypt::{scrypt, Params as ScryptParams};
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    path::Path,
};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(value: &Value) -> Result<Vec<u8>, api::Failure> {
    let text = value.as_str().unwrap_or_default();
    if text.len() % 2 != 0 || !text.is_ascii() {
        return Err(api::bad("Invalid backup format"));
    }
    text.as_bytes()
        .chunks_exact(2)
        .map(|c| {
            u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16)
                .map_err(|_| api::bad("Invalid backup format"))
        })
        .collect()
}
fn key(password: &str, salt: &[u8]) -> Result<[u8; 32], api::Failure> {
    let params = ScryptParams::new(14, 8, 1).map_err(|e| api::bad(e.to_string()))?;
    let mut key = [0u8; 32];
    scrypt(password.as_bytes(), salt, &params, &mut key).map_err(|e| api::bad(e.to_string()))?;
    Ok(key)
}
fn seal(data: &Value, password: &str) -> Result<Value, api::Failure> {
    let rng = SystemRandom::new();
    let (mut salt, mut iv) = ([0u8; 32], [0u8; 12]);
    rng.fill(&mut salt)
        .and_then(|_| rng.fill(&mut iv))
        .map_err(|_| api::bad("Random generation failed"))?;
    let cipher = Aes256Gcm::new_from_slice(&key(password, &salt)?)
        .map_err(|_| api::bad("Invalid key"))?;
    let mut ct = data.to_string().into_bytes();
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&iv), &[], &mut ct)
        .map_err(|_| api::bad("Encryption failed"))?;
    Ok(
        json!({"version":1,"kdf":"scrypt","salt":hex(&salt),"iv":hex(&iv),"authTag":hex(tag.as_slice()),"ciphertext":STANDARD.encode(ct)}),
    )
}
fn open(data: &str, password: &str) -> Result<Value, api::Failure> {
    let blob: Value = serde_json::from_str(data).map_err(|_| api::bad("Invalid backup format"))?;
    if blob["version"] != 1 || blob["kdf"] != "scrypt" {
        return Err(api::bad("Unsupported backup version"));
    }
    let (iv, tag) = (unhex(&blob["iv"])?, unhex(&blob["authTag"])?);
    if iv.len() != 12 || tag.len() != 16 {
        return Err(api::bad("Invalid backup format"));
    }
    let mut ct = STANDARD
        .decode(blob["ciphertext"].as_str().unwrap_or_default())
        .map_err(|_| api::bad("Invalid backup format"))?;
    let cipher = Aes256Gcm::new_from_slice(&key(password, &unhex(&blob["salt"])?)?)
        .map_err(|_| api::bad("Wrong password or corrupted backup"))?;
    cipher
        .decrypt_in_place_detached(Nonce::from_slice(&iv), &[], &mut ct, tag.as_slice().into())
        .map_err(|_| api::bad("Wrong password or corrupted backup"))?;
    serde_json::from_slice(&ct).map_err(|_| api::bad("Invalid backup format"))
}
async fn guard(s: &Server, body: &Value) -> Result<(), api::Failure> {
    let required = api::auth_enabled(s).await;
    if let Some((code, reason)) = ppm_password::refusal_when(body.get("ppmPassword"), &s.token.get(), required) {
        return Err(api::Failure(
            StatusCode::from_u16(code).unwrap_or(StatusCode::FORBIDDEN),
            reason,
        ));
    }
    Ok(())
}
fn provider(uri: &OriginalUri) -> &'static str {
    if uri.0.path().starts_with("/api/codex-accounts/") { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        "codex"
    } else {
        "claude"
    }
}
fn selected(
    db: &rusqlite::Connection,
    provider: &str,
    ids: &Value,
) -> Result<Vec<Value>, api::Failure> {
    if let Some(ids) = ids.as_array().filter(|v| !v.is_empty()) {
        let mut rows = Vec::new();
        for id in ids.iter().filter_map(Value::as_str) {
            if let Some(a) = store::account(db, provider, id)? {
                rows.push(a)
            }
        }
        Ok(rows)
    } else {
        store::all(db, provider)
    }
}
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && std::path::Path::new(id)
            .file_name()
            .and_then(|n| n.to_str())
            == Some(id)
}
fn codex_home(home: &Path, id: &str) -> Result<std::path::PathBuf, api::Failure> {
    if !safe_id(id) {
        return Err(api::bad("Invalid account id"));
    }
    Ok(home.join("codex-accounts").join(id))
}
fn account_files(home:&Path,id:&str,create:bool)->Result<fs::File,api::Failure>{
    if !safe_id(id){return Err(api::bad("Invalid account id"))}
    let mut directory=crate::platform::open_dir_readonly(home).map_err(|e|api::bad(e.to_string()))?;
    for name in ["codex-accounts",id]{
        if create {
            match crate::platform::mkdirat_mode(&directory,name,0o700){Ok(())=>(),Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>(),Err(e)=>return Err(api::bad(e.to_string()))}
        }
        directory=crate::platform::openat_dir_nofollow(&directory,name).map_err(|e|api::bad(e.to_string()))?;
    }
    Ok(directory)
}
fn read_auth(home:&Path,id:&str)->Option<String>{
    let dir=account_files(home,id,false).ok()?;
    let mut file=crate::platform::openat_file_nofollow(&dir,"auth.json").ok()?;
    if !file.metadata().ok()?.is_file(){return None}
    let mut raw=String::new();
    file.read_to_string(&mut raw).ok()?;
    Some(raw)
}
fn portable(a: &Value, t: &Value, refresh: bool) -> Value {
    with_caps(json!({"id":a["id"],"label":a["label"],"email":a["email"],"access_token":t["accessToken"],"refresh_token":if refresh{t["refreshToken"].clone()}else{json!("")},"expires_at":a["expiresAt"],"status":a["status"],"cooldown_until":a["cooldownUntil"],"priority":a["priority"],"total_requests":a["totalRequests"],"last_used_at":a["lastUsedAt"],"created_at":a["createdAt"],"profile_json":a.get("profileData").filter(|v|!v.is_null()).map(Value::to_string),"granted_at":a["grantedAt"],"refresh_expires_at":a["refreshExpiresAt"],"reauth_required":i32::from(a["reauthRequired"]==true),"last_refresh_attempt_at":null}), a, "usage_caps")
}
/// A Claude backup row carries the Daily guard switch only when it is on (it is off unless set), so a backup of an
/// account that never used it stays as it was.
fn with_claude_guard(mut row: Value, a: &Value) -> Value {
    if super::daily_guard::enabled("claude", a) {
        row["daily_guard_enabled"] = json!(true);
    }
    row
}
/// An account's usage caps travel with it, under `key`, only when it has any: a backup without them stays as it was.
fn with_caps(mut row: Value, a: &Value, key: &str) -> Value {
    if a["usageCaps"].is_object() {
        row[key] = a["usageCaps"].clone();
    }
    row
}
/// The caps a backup row carries, applied onto `a` one window at a time: a value this account cannot take (a Fable cap
/// on a Codex row, 150) is skipped and the others still restored.
fn restore_caps(a: &mut Value, caps: &Value, fable_allowed: bool) {
    let Some(map) = caps.as_object() else { return };
    for (k, v) in map {
        let mut one = serde_json::Map::new();
        one.insert(k.clone(), v.clone());
        let _ = super::usage_caps::apply_patch(a, &Value::Object(one), fable_allowed);
    }
}
async fn refresh_selected(s: &Server, ids: Value) -> Result<(), api::Failure> {
    let home = s.home.clone();
    let ids = api::db(s.clone(), move |db| {
        let mut refreshable = Vec::new();
        for account in selected(db, "claude", &ids)? {
            let id = account["id"].as_str().unwrap_or_default();
            let tokens = store::tokens(db, &home, "claude", id)?.unwrap_or_default();
            if account["expiresAt"].is_number()
                && tokens["accessToken"]
                    .as_str()
                    .is_some_and(|v| v.starts_with("sk-ant-oat"))
            {
                refreshable.push(id.to_owned());
            }
        }
        Ok(refreshable)
    })
    .await?;
    for id in ids {
        let _ = super::oauth::refresh(s.clone(), id, false).await;
    }
    Ok(())
}
pub(super) async fn export(
    State(s): State<Server>,
    uri: OriginalUri,
    bytes: axum::body::Bytes,
) -> Response {
    let body = match request_body(&uri, &bytes) {
        Ok(body) => body,
        Err(refusal) => return refusal,
    };
    export_with(s, uri, body).await.unwrap_or_else(IntoResponse::into_response)
}
/// Both accounts families share this handler, and the reference words a bad body differently: the
/// Claude routes answer a 400 carrying the parse error, the Codex ones run on an empty object.
fn request_body(uri: &OriginalUri, bytes: &[u8]) -> Result<Value, Response> {
    if uri.0.path().starts_with("/api/codex-accounts/") {
        crate::body::parse::<crate::body::AsEmpty>(bytes)
    } else {
        crate::body::parse::<crate::body::Caught400>(bytes)
    }
}
async fn export_with(
    s: Server,
    uri: OriginalUri,
    body: Value,
) -> Result<Response, api::Failure> {
    guard(&s, &body).await?;
    let password = body["password"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("Password required"))?
        .to_owned();
    let provider = provider(&uri);
    if provider == "claude" && body["refreshBeforeExport"] == true { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        refresh_selected(&s, body["accountIds"].clone()).await?;
    }
    let home = s.home.clone();
    api::db(s,move|db|{
        let mut rows=Vec::new();
        for a in selected(db,provider,&body["accountIds"])?{
            let id=a["id"].as_str().unwrap_or_default();
            let t=store::tokens(db,&home,provider,id)?.unwrap_or_default();
            if provider=="claude"{rows.push(with_claude_guard(portable(&a,&t,body["includeRefreshToken"]==true),&a))}else{ // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
                rows.push(with_caps(json!({"id":id,"label":a["label"],"type":a["type"],"planType":a["planType"],"dailyGuardEnabled":a["dailyGuardEnabled"],"authJson":read_auth(&home,id),"creds":t}),&a,"usageCaps"));
            }
        }
        let (data,filename)=if provider=="claude"{(json!(rows),"ppm-accounts-backup.json")}else{(json!({"magic":"ppm-codex-accounts-backup","accounts":rows}),"ppm-codex-accounts-backup.json")}; // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        Ok(([(header::CONTENT_TYPE,"application/json".to_string()),(header::CONTENT_DISPOSITION,format!("attachment; filename={filename}"))],seal(&data,&password)?.to_string()).into_response())
    }).await
}
pub(super) async fn test_export(State(s): State<Server>, crate::body::Body(body, _): crate::body::Body<Value, crate::body::Caught400>) -> api::Reply {
    guard(&s, &body).await?;
    if body["accountIds"].as_array().is_none_or(Vec::is_empty) {
        return Err(api::bad("accountIds required"));
    }
    let ids=body["accountIds"].clone();
    let before_ids=ids.clone();
    let home=s.home.clone();
    let before=api::db(s.clone(),move|db|{
        let mut records=std::collections::HashMap::new();
        for a in selected(db,"claude",&before_ids)?{
            let id=a["id"].as_str().unwrap_or_default();
            let tokens=store::tokens(db,&home,"claude",id)?.unwrap_or_default();
            records.insert(id.to_owned(),(tokens["accessToken"].clone(),a["expiresAt"].clone()));
        }
        Ok(records)
    }).await?;
    refresh_selected(&s,ids.clone()).await?;
    let home = s.home.clone();
    api::db(s,move|db|{
        let mut rows=Vec::new();
        for a in selected(db,"claude",&ids)?{
            let t=store::tokens(db,&home,"claude",a["id"].as_str().unwrap_or_default())?.unwrap_or_default();
            let token=&t["accessToken"];
            let short=format!("{}...",token.as_str().unwrap_or_default().chars().take(20).collect::<String>());
            let Some((old,expiry))=before.get(a["id"].as_str().unwrap_or_default())else{continue};
            let old_short=format!("{}...",old.as_str().unwrap_or_default().chars().take(20).collect::<String>());
            rows.push(json!({"id":a["id"],"label":a["label"],"email":a["email"],"preExportToken":old_short,"preExportTokenFull":old,"exportedToken":short,"exportedTokenFull":token,"postExportToken":short,"postExportTokenFull":token,"preExportExpires":expiry,"exportedExpires":a["expiresAt"],"postExportExpires":a["expiresAt"],"tokenChanged":old!=token}));
        }
        Ok(api::ok(json!(rows)))
    }).await
}
pub(super) async fn import(
    State(s): State<Server>,
    uri: OriginalUri,
    bytes: axum::body::Bytes,
) -> Response {
    let body = match request_body(&uri, &bytes) {
        Ok(body) => body,
        Err(refusal) => return refusal,
    };
    import_with(s, uri, body).await.into_response()
}
async fn import_with(
    s: Server,
    uri: OriginalUri,
    body: Value,
) -> api::Reply {
    let data = body["data"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("Backup data required"))?
        .to_owned();
    let password = body["password"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("Password required"))?
        .to_owned();
    let provider = provider(&uri);
    let home = s.home.clone();
    let (mut answer,refresh_ids,usage_ids)=api::db(s.clone(),move |db|{
        let payload=open(&data,&password)?;
        let mut refresh_ids=Vec::new();
        let mut usage_ids=Vec::new();
        let mut imported=0;
        let mut skipped=0;
        if provider=="codex" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
            let rows=payload["accounts"].as_array().ok_or_else(||api::bad("Invalid codex backup format"))?;
            for row in rows{
                let id=row["id"].as_str().unwrap_or_default();
                if !safe_id(id) || row["type"].as_str().is_none() || store::account(db,provider,id)?.is_some(){skipped+=1;continue}
                let dir=codex_home(&home,id)?;
                let directory=account_files(&home,id,true)?;
                if let Some(raw)=row["authJson"].as_str().filter(|v|!v.is_empty()){
                    crate::platform::atomic_replace_file_at(&directory,"auth.json",raw.as_bytes(),Some(0o600),false).map_err(|e|api::bad(e.to_string()))?;
                }
                let a=json!({"id":id,"label":row["label"].as_str().filter(|v|!v.is_empty()).unwrap_or("Imported"),"type":row["type"],"home":dir,"planType":row["planType"],"dailyGuardEnabled":row["dailyGuardEnabled"]!=false,"status":"active","addedAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
                let mut a=a;restore_caps(&mut a,&row["usageCaps"],false);
                store::save(db,&home,provider,&a,&row["creds"])?;
                imported+=1;
            }
            return Ok((json!({"imported":imported,"skipped":skipped}),refresh_ids,usage_ids))
        }
        let rows=payload.as_array().ok_or_else(||api::bad("Invalid backup format"))?;
        for row in rows{
            let Some(id)=row["id"].as_str().filter(|v|!v.is_empty())else{continue};
            let Some(access)=row["access_token"].as_str().filter(|v|!v.is_empty())else{continue};
            let refresh=row["refresh_token"].as_str().unwrap_or_default();
            let existing=store::all(db,provider)?.into_iter().find(|a|a["id"]==id || (row["email"].is_string()&&a["email"]==row["email"]));
            let a=if let Some(mut a)=existing{
                if refresh.is_empty(){continue}
                a["expiresAt"]=row["expires_at"].clone();
                a["profileData"]=row["profile_json"].as_str().and_then(|v|serde_json::from_str::<Value>(v).ok()).unwrap_or(Value::Null);
                if a["status"]!="disabled"{a["status"]=json!("active")}
                a
            }else{
                json!({"id":id,"label":row["label"],"email":row["email"],"expiresAt":row["expires_at"],"status":match row["status"].as_str(){Some("cooldown")=>"cooldown",Some("disabled")=>"disabled",_=>"active"},"cooldownUntil":row["cooldown_until"],"priority":row["priority"].as_i64().unwrap_or(0),"totalRequests":row["total_requests"].as_i64().unwrap_or(0),"lastUsedAt":row["last_used_at"],"profileData":row["profile_json"].as_str().and_then(|v|serde_json::from_str::<Value>(v).ok()),"createdAt":chrono::Utc::now().timestamp(),"grantedAt":row["granted_at"],"refreshExpiresAt":row["refresh_expires_at"],"reauthRequired":false})
            };
            let mut a=a;restore_caps(&mut a,&row["usage_caps"],true);if row["daily_guard_enabled"]==true{a["dailyGuardEnabled"]=json!(true)}
            store::save(db,&home,provider,&a,&json!({"accessToken":access,"refreshToken":refresh}))?;
            if !refresh.is_empty() && a["status"]!="disabled"{refresh_ids.push(a["id"].as_str().unwrap_or_default().to_owned());}
            if a["status"]!="disabled" { usage_ids.push(a["id"].as_str().unwrap_or_default().to_owned()); }
            imported+=1;
        }
        Ok((json!({"imported":imported,"refreshed":0}),refresh_ids,usage_ids))
    }).await?;
    let mut refreshed = 0;
    for id in refresh_ids {
        if super::oauth::refresh(s.clone(), id, false).await.is_ok() {
            refreshed += 1
        }
    }
    refresh_imported_usage(s, usage_ids);
    if provider == "claude" { // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        answer["refreshed"] = json!(refreshed);
    }
    Ok(api::ok(answer))
}

/// Match TS import: answer once saved, then read enabled accounts in the background.
fn refresh_imported_usage(s: Server, ids: Vec<String>) {
    #[cfg(test)]
    let test_base=super::claude_usage::TEST_BASE.try_with(Clone::clone).ok();
    let reads=async move {
        for (index,id) in ids.into_iter().enumerate() {
            if index>0 { tokio::time::sleep(super::ACCOUNT_STAGGER).await; }
            let key=id.clone();
            let enabled=api::db(s.clone(),move |db| Ok(store::account(db,"claude",&key)?.is_some_and(|a|a["status"]!="disabled"))).await.unwrap_or(false);
            if !enabled { continue; }
            let _=super::claude_usage::sample(s.clone(),id).await;
            let _=s.events.send(json!({"type":"settings:changed","section":"accounts"}).to_string());
        }
    };
    #[cfg(test)]
    tokio::spawn(async move { if let Some(base)=test_base {super::claude_usage::TEST_BASE.scope(base,reads).await} else {reads.await} });
    #[cfg(not(test))]
    tokio::spawn(reads);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_node_ts_scrypt_aes_gcm_backup_vector_and_roundtrips() {
        // Generated by Node/Bun crypto.scryptSync(N=16384,r=8,p=1) + aes-256-gcm.
        let node_blob = r#"{"version":1,"kdf":"scrypt","salt":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff","iv":"0102030405060708090a0b0c","authTag":"18ea2858c5765e34a021749213063fd0","ciphertext":"g/UeL+3qMElNhRvLEkcVKg=="}"#;
        let decoded = open(node_blob, "test-backup-pw").expect("decrypt TS/Node backup");
        assert_eq!(decoded, json!([{ "id": "acc-1" }]));
        assert!(open(node_blob, "wrong-password").is_err());

        let payload = json!({ "accounts": [{ "id": "c1", "label": "Work" }] });
        let sealed = seal(&payload, "roundtrip-pw").unwrap();
        assert_eq!(sealed["version"], 1);
        assert_eq!(sealed["kdf"], "scrypt");
        let opened = open(&sealed.to_string(), "roundtrip-pw").unwrap();
        assert_eq!(opened, payload);
        assert!(open(&sealed.to_string(), "bad-pw").is_err());
    }
}

#[cfg(test)]
#[path="backup_usage_tests.rs"]
mod usage_tests;
