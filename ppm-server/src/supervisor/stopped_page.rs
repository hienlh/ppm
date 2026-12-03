//! Minimal HTTP server serving the "stopped" page while the server child is soft-stopped
//! (`b22b8718:src/services/supervisor-stopped-page.ts`).
//!
//! Binds an OS-assigned loopback port and writes it to `<home>/.server-port` so the edge forwarder
//! routes the public port here while the server is down.
use crate::supervisor::state::server_port_file;
use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

pub const STOPPED_HTML: &str = r#"<!DOCTYPE html>
<html><head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1">
  <title>PPM - Stopped</title>
  <style>
    body { font-family: system-ui; display: flex; justify-content: center;
           align-items: center; min-height: 100vh; margin: 0;
           background: #1a1a2e; color: #e0e0e0; }
    .card { text-align: center; padding: 2rem; }
    h1 { font-size: 1.5rem; margin-bottom: 0.5rem; }
    p { color: #888; font-size: 0.9rem; }
    .dot { display: inline-block; width: 10px; height: 10px;
           border-radius: 50%; background: #f59e0b; margin-right: 8px; }
  </style>
</head><body>
  <div class="card">
    <h1><span class="dot"></span>PPM Server Stopped</h1>
    <p>The server is stopped but the supervisor is still running.</p>
    <p>Use <code>ppm start</code> or Cloud dashboard to restart.</p>
  </div>
</body></html>"#;

pub struct StoppedPageHandle {
    pub port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

async fn handle_any(uri: axum::http::Uri) -> Response {
    if uri.path() == "/api/health" {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"status":"stopped"}"#,
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html")],
        STOPPED_HTML,
    )
        .into_response()
}

impl StoppedPageHandle {
    pub async fn start(home: &Path, port: u16, host: &str) -> std::io::Result<Self> {
        let ip: IpAddr = match host {
            "localhost" => IpAddr::V4(Ipv4Addr::LOCALHOST),
            other => other.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        };
        let listener = TcpListener::bind(SocketAddr::new(ip, port)).await?;
        let bound_port = listener.local_addr()?.port();
        let _ = fs::write(server_port_file(home), bound_port.to_string());

        let app = Router::new().fallback(handle_any);
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Ok(Self {
            port: bound_port,
            shutdown_tx: Some(tx),
            task: Some(task),
        })
    }

    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }
    }
}

impl Drop for StoppedPageHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn http_get(port: u16, path: &str) -> String {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).await.unwrap();
        buf
    }

    #[tokio::test]
    async fn stopped_page_publishes_port_and_answers_health_and_html() {
        let dir = tempfile::tempdir().unwrap();
        let handle = StoppedPageHandle::start(dir.path(), 0, "127.0.0.1").await.unwrap();
        assert!(handle.port > 0);
        let written: u16 = fs::read_to_string(server_port_file(dir.path()))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(written, handle.port);

        let health = http_get(handle.port, "/api/health").await;
        assert!(health.starts_with("HTTP/1.1 503"));
        assert!(health.contains(r#"{"status":"stopped"}"#));

        let root = http_get(handle.port, "/").await;
        assert!(root.starts_with("HTTP/1.1 200"));
        assert!(root.contains("PPM Server Stopped"));
        assert!(root.ends_with(STOPPED_HTML));

        handle.stop().await;
    }
}
