mod import;
mod storage;
use axum::{routing::get, Json, Router};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddrV4};

#[tokio::main]
async fn main() -> storage::Result<()> {
    let home = storage::data_home()?;
    if std::env::args().nth(1).as_deref() == Some("import-snapshot") {
        let backups = std::path::PathBuf::from(std::env::var_os("HOME").ok_or("HOME required")?)
            .join(".ppm-backups");
        println!("Imported {} projects", import::newest(&backups, &home)?);
        return Ok(());
    }
    let port: u16 = std::env::var("PPM_RS_PORT")
        .unwrap_or_else(|_| "8291".into())
        .parse()?;
    if port == 0 || port % 2 == 0 || [3210, 8080, 8081].contains(&port) {
        return Err("choose a free odd scratch port".into());
    }
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let listener = tokio::net::TcpListener::bind(address).await?;
    let app = Router::new().route("/api/health", get(health));
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> Json<Value> {
    Json(json!({"ok":true,"data":{"status":"running","instanceId":std::process::id().to_string()}}))
}
