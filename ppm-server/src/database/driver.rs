//! Connections to a saved PostgreSQL / MySQL server and what the connection form's Test shows of them.
use super::{
    config::{Cfg, J},
    ssh_tunnel,
    tls::{self, Files, Verify},
    url::{self, Engine, Parse, Parts},
};
use std::{sync::Arc, time::Duration};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A failed call, in the words the pinned server shows: the driver's own message plus the code line for Details.
#[derive(Debug, Clone)]
pub(crate) struct DriverError {
    pub message: String,
    pub code_line: Option<String>,
    pub hint: Option<String>,
    /// The server's SQLSTATE, when it answered.
    pub sqlstate: Option<String>,
}
impl DriverError {
    pub(crate) fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), code_line: None, hint: None, sqlstate: None }
    }
}

pub(crate) enum Session {
    Pg(tokio_postgres::Client),
    My(mysql_async::Conn),
}

fn sqlstate_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "28P01" => "invalid_password",
        "28000" => "invalid_authorization_specification",
        "3D000" => "invalid_catalog_name",
        "42501" => "insufficient_privilege",
        "53300" => "too_many_connections",
        "57P03" => "cannot_connect_now",
        "08001" => "sqlclient_unable_to_establish_sqlconnection",
        "08006" => "connection_failure",
        _ => return None,
    })
}

pub(crate) fn mysql_code_name(errno: u16) -> Option<&'static str> {
    Some(match errno {
        1040 => "ER_CON_COUNT_ERROR",
        1044 => "ER_DBACCESS_DENIED_ERROR",
        1045 => "ER_ACCESS_DENIED_ERROR",
        1046 => "ER_NO_DB_ERROR",
        1048 => "ER_BAD_NULL_ERROR",
        1049 => "ER_BAD_DB_ERROR",
        1050 => "ER_TABLE_EXISTS_ERROR",
        1051 => "ER_BAD_TABLE_ERROR",
        1054 => "ER_BAD_FIELD_ERROR",
        1062 => "ER_DUP_ENTRY",
        1064 => "ER_PARSE_ERROR",
        1105 => "ER_UNKNOWN_ERROR",
        1130 => "ER_HOST_NOT_PRIVILEGED",
        1142 => "ER_TABLEACCESS_DENIED_ERROR",
        1146 => "ER_NO_SUCH_TABLE",
        1205 => "ER_LOCK_WAIT_TIMEOUT",
        1213 => "ER_LOCK_DEADLOCK",
        1251 => "ER_NOT_SUPPORTED_AUTH_MODE",
        1290 => "ER_OPTION_PREVENTS_STATEMENT",
        1317 => "ER_QUERY_INTERRUPTED",
        1406 => "ER_DATA_TOO_LONG",
        1451 => "ER_ROW_IS_REFERENCED_2",
        1452 => "ER_NO_REFERENCED_ROW_2",
        _ => return None,
    })
}

/// A Node-style name for a failed socket, so Details reads as the pinned server's does.
fn io_error(e: &std::io::Error, target: &str) -> DriverError {
    use std::io::ErrorKind::*;
    let (code, text) = match e.kind() {
        ConnectionRefused => ("ECONNREFUSED", format!("connect ECONNREFUSED {target}")),
        TimedOut => ("CONNECT_TIMEOUT", format!("write CONNECT_TIMEOUT {target}")),
        ConnectionReset => ("ECONNRESET", "read ECONNRESET".to_string()),
        NotFound => ("ENOENT", format!("connect ENOENT {target}")),
        _ if e.to_string().contains("lookup address") || e.to_string().contains("Name or service not known") => {
            ("ENOTFOUND", format!("getaddrinfo ENOTFOUND {}", target.rsplit_once(':').map_or(target, |t| t.0)))
        }
        _ => return DriverError::plain(e.to_string()),
    };
    DriverError { message: text, code_line: Some(format!("Code: {code}")), hint: None, sqlstate: None }
}

pub(crate) fn pg_error(e: &tokio_postgres::Error, target: &str) -> DriverError {
    if let Some(db) = e.as_db_error() {
        let code = db.code().code();
        return DriverError {
            message: db.message().to_string(),
            code_line: Some(format!("SQLSTATE {code}{}", sqlstate_name(code).map(|n| format!(" ({n})")).unwrap_or_default())),
            hint: None,
            sqlstate: Some(code.to_string()),
        };
    }
    if let Some(n) = tls::node_tls_error(e) {
        return DriverError { message: n.message, code_line: Some(format!("Code: {}", n.code)), hint: None, sqlstate: None };
    }
    if e.to_string().contains("TLS handshake") && std::iter::successors(std::error::Error::source(e), |s| s.source()).any(|s| s.to_string().contains("does not support TLS")) {
        return DriverError {
            message: "Client network socket disconnected before secure TLS connection was established".into(),
            code_line: Some("Code: ECONNRESET".into()),
            hint: None,
            sqlstate: None,
        };
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(s) = source {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            return io_error(io, target);
        }
        source = s.source();
    }
    DriverError::plain(e.to_string())
}

pub(crate) fn my_error(e: &mysql_async::Error, target: &str) -> DriverError {
    match e {
        mysql_async::Error::Server(s) => {
            let name = mysql_code_name(s.code);
            DriverError {
                message: s.message.clone(),
                code_line: Some(match name {
                    Some(n) => format!("{n} · errno {} · SQLSTATE {}", s.code, s.state),
                    None => format!("errno {} · SQLSTATE {}", s.code, s.state),
                }),
                hint: None,
                sqlstate: Some(s.state.clone()),
            }
        }
        mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer) => DriverError {
            message: "Server does not support secure connection".into(),
            code_line: Some("Code: HANDSHAKE_NO_SSL_SUPPORT".into()),
            hint: None,
            sqlstate: None,
        },
        other => {
            if let Some(n) = tls::node_tls_error(other) {
                return DriverError { message: n.message, code_line: Some("Code: HANDSHAKE_SSL_ERROR".into()), hint: None, sqlstate: None };
            }
            match other {
                mysql_async::Error::Io(mysql_async::IoError::Io(io)) => io_error(io, target),
                _ => DriverError::plain(other.to_string()),
            }
        }
    }
}

/// A failure to read the SSL tab's files, worded and coded the way the pinned server's is.
fn tls_config_error(engine: &Engine, message: String) -> DriverError {
    let code = matches!(message.as_str(), tls::NO_PEM_BLOCK | tls::BAD_DECRYPT).then(|| if *engine == Engine::Postgres { "Code: ERR_BORINGSSL" } else { "Code: HANDSHAKE_SSL_ERROR" });
    DriverError { message, code_line: code.map(String::from), hint: None, sqlstate: None }
}

/// The hint Details puts first for the failures whose message does not say what to try (the pinned server's `errorHint`).
fn add_hint(mut e: DriverError) -> DriverError {
    let m = e.message.to_lowercase();
    if e.code_line.as_deref() == Some("Code: HANDSHAKE_NO_SSL_SUPPORT") || m.contains("before secure tls connection was established") {
        e.hint = Some("The server does not accept an encrypted connection. Turn off SSL for this connection, or enable SSL on the server.".into());
    } else if ["self signed certificate", "self-signed certificate", "unable to verify the first certificate", "unable to get local issuer certificate", "certificate has expired", "does not match certificate's altnames"]
        .iter()
        .any(|p| m.contains(p))
    {
        e.hint = Some("The server's certificate was not accepted. Connect without verifying it, or give PPM the certificate of the authority that signed it.".into());
    }
    e
}

pub(crate) struct Target {
    pub parts: Parts,
    pub engine: Engine,
    pub files: Files,
    /// The SSH tunnel the connection goes through, when its tab turns one on.
    pub ssh: Option<ssh_tunnel::Settings>,
}

/// A tunnel failure in the pinned server's words: its hint goes first in Details, and it has no code line.
pub(crate) fn ssh_error(e: ssh_tunnel::SshError) -> DriverError {
    DriverError { message: e.message, code_line: None, hint: e.hint, sqlstate: None }
}
impl Target {
    pub(crate) fn of(cfg: &Cfg) -> Result<Self, DriverError> {
        let raw = cfg.text("connectionString").ok_or_else(|| DriverError::plain("Missing connectionString"))?;
        let engine = cfg.engine().ok_or_else(|| DriverError::plain("Unknown connection type"))?;
        let parts = match url::parse(raw) {
            Parse::Url(p) => p,
            Parse::Error(e) => {
                let word = if engine == Engine::Postgres { "Postgres" } else { "MySQL" };
                return Err(DriverError::plain(format!("Invalid {word} connection string ({e}) — expected {}://user:password@host/database", engine.name())));
            }
            _ => return Err(DriverError::plain("Invalid connection string")),
        };
        let tls_on = url::ssl_flags(&parts).0;
        let files = match cfg.get("ssl") {
            Some(J::Obj(o)) if tls_on => {
                let pick = |k: &str| o.iter().find(|(n, _)| n == k).and_then(|(_, v)| v.as_str()).filter(|s| !s.is_empty()).map(String::from);
                Files { ca: pick("ca"), cert: pick("cert"), key: pick("key"), key_password: pick("keyPassword") }
            }
            _ => Files::default(),
        };
        Ok(Self { parts, engine, files, ssh: ssh_tunnel::Settings::of(cfg) })
    }
    /// The database's address as the SSH server sees it: the URL's own host and port.
    pub(crate) fn ssh_target(&self) -> ssh_tunnel::Target {
        ssh_tunnel::Target { host: if self.parts.host.is_empty() { "localhost".into() } else { self.parts.host.clone() }, port: self.parts.port.unwrap_or(self.engine.default_port()) }
    }
    pub(crate) fn address(&self) -> String {
        if !self.parts.socket.is_empty() {
            return self.parts.socket.clone();
        }
        format!("{}:{}", if self.parts.host.is_empty() { "localhost" } else { &self.parts.host }, self.parts.port.unwrap_or(self.engine.default_port()))
    }
}

/// The libpq spellings of `sslmode`: (use TLS, TLS is required, verification).
fn pg_ssl(value: &str) -> Result<Option<(bool, Verify)>, DriverError> {
    Ok(match value.to_lowercase().as_str() {
        "disable" | "false" | "0" => None,
        "allow" | "prefer" => Some((false, Verify::None)),
        "require" | "no-verify" | "true" | "1" => Some((true, Verify::None)),
        "verify-full" => Some((true, Verify::Full)),
        "verify-ca" => Some((true, Verify::Chain)),
        _ => return Err(DriverError::plain(format!("Unknown sslmode \"{value}\" — use disable, prefer, require, verify-ca or verify-full"))),
    })
}

fn my_ssl(value: &str, name: &str) -> Result<Option<Verify>, DriverError> {
    Ok(match value.to_lowercase().as_str() {
        // mysql2 has no "TLS when the server offers it": PREFERRED connects in plain text, as it does.
        "disable" | "disabled" | "false" | "0" | "prefer" | "preferred" => None,
        "require" | "required" | "no-verify" | "true" | "1" => Some(Verify::None),
        "verify-full" | "verify-identity" | "verify_identity" => Some(Verify::Full),
        "verify-ca" | "verify_ca" => Some(Verify::Chain),
        _ => return Err(DriverError::plain(format!("Unknown {name} \"{value}\" — use disabled, required, verify_ca or verify_identity"))),
    })
}

/// `readonly`: the server itself refuses writes on the session (`default_transaction_read_only`, `SET SESSION TRANSACTION READ ONLY`).
pub(crate) async fn connect(cfg: &Cfg, readonly: bool) -> Result<Session, DriverError> {
    let t = Target::of(cfg)?;
    let address = t.address();
    if t.engine == Engine::Postgres {
        connect_pg(&t, &address, readonly).await.map(|(client, _)| Session::Pg(client))
    } else {
        connect_my(&t, &address, readonly).await.map(Session::My)
    }
}

/// What the server said beside an answer: a PostgreSQL notice (`RAISE NOTICE`), with its level and SQLSTATE.
#[derive(Clone, Debug)]
pub(crate) struct Notice {
    pub severity: String,
    pub message: String,
    pub code: String,
}
pub(crate) type Notices = std::sync::Arc<std::sync::Mutex<Vec<Notice>>>;

/// Stops the statement a PostgreSQL session is running, from another task, over a connection of its own.
#[derive(Clone)]
pub(crate) enum Canceller {
    Plain(tokio_postgres::CancelToken),
    Tls(tokio_postgres::CancelToken, tokio_postgres_rustls::MakeRustlsConnect),
    /// Through the SSH tunnel: the cancel request is one more channel to the same database address.
    Ssh(tokio_postgres::CancelToken, Option<tokio_postgres_rustls::MakeRustlsConnect>, ssh_tunnel::Settings, ssh_tunnel::Target),
}
impl Canceller {
    pub(crate) async fn cancel(&self) {
        match self {
            Canceller::Plain(t) => {
                let _ = t.cancel_query(tokio_postgres::NoTls).await;
            }
            Canceller::Tls(t, c) => {
                let _ = t.cancel_query(c.clone()).await;
            }
            Canceller::Ssh(t, tls, settings, target) => {
                let Ok(stream) = ssh_tunnel::open(settings, target).await else { return };
                let _ = match tls {
                    Some(c) => match tokio_postgres::tls::MakeTlsConnect::<ssh_tunnel::TunnelStream>::make_tls_connect(&mut c.clone(), &target.host) {
                        Ok(connect) => t.cancel_query_raw(stream, connect).await,
                        Err(_) => return,
                    },
                    None => t.cancel_query_raw(stream, tokio_postgres::tls::NoTls).await,
                };
            }
        }
    }
}

pub(crate) struct PgExtras {
    pub notices: Notices,
    pub cancel: Canceller,
}

/// Drives the connection and keeps its notices; ends when the connection does.
fn drive<S, T>(mut conn: tokio_postgres::Connection<S, T>, notices: Notices)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use futures_util::StreamExt;
    tokio::spawn(async move {
        let mut messages = futures_util::stream::poll_fn(move |cx| conn.poll_message(cx));
        while let Some(message) = messages.next().await {
            match message {
                Ok(tokio_postgres::AsyncMessage::Notice(n)) => {
                    if let Ok(mut heard) = notices.lock() {
                        heard.push(Notice { severity: n.severity().to_string(), message: n.message().to_string(), code: n.code().code().to_string() });
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
}

/// A PostgreSQL session, and what a Query tab run needs of it beside the client.
pub(crate) async fn connect_pg_session(cfg: &Cfg, readonly: bool) -> Result<(tokio_postgres::Client, PgExtras), DriverError> {
    let t = Target::of(cfg)?;
    if t.engine != Engine::Postgres {
        return Err(DriverError::plain("Not a PostgreSQL connection"));
    }
    let address = t.address();
    connect_pg(&t, &address, readonly).await
}

async fn connect_pg(t: &Target, address: &str, readonly: bool) -> Result<(tokio_postgres::Client, PgExtras), DriverError> {
    use tokio_postgres::config::SslMode;
    let p = &t.parts;
    let mut c = tokio_postgres::Config::new();
    if p.socket.is_empty() {
        c.host(if p.host.is_empty() { "localhost" } else { &p.host });
        c.port(p.port.unwrap_or(5432));
    } else {
        #[cfg(unix)]
        {
            c.host_path(&p.socket);
            c.port(p.port.unwrap_or(5432));
        }
        #[cfg(not(unix))]
        {
            return Err(DriverError::plain(
                "PostgreSQL Unix domain socket paths are not supported on Windows",
            ));
        }
    }
    if !p.user.is_empty() {
        c.user(&p.user);
    } else {
        c.user(
            &std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "postgres".into()),
        );
    }
    if !p.password.is_empty() {
        c.password(&p.password);
    }
    if !p.database.is_empty() {
        c.dbname(&p.database);
    }
    c.connect_timeout(CONNECT_TIMEOUT);
    let mut options = String::new();
    for (k, v) in &p.params {
        match k.as_str() {
            "application_name" => {
                c.application_name(v);
            }
            "options" => options = v.clone(),
            _ => (),
        }
    }
    if readonly {
        if !options.is_empty() {
            options.push(' ');
        }
        options.push_str("-c default_transaction_read_only=on");
    }
    if !options.is_empty() {
        c.options(&options);
    }
    let mode = match &p.ssl {
        Some((_, v)) => pg_ssl(v)?,
        None => None,
    };
    let notices: Notices = Default::default();
    let tunnel = t.ssh.clone().map(|s| (s, t.ssh_target()));
    let timed_out = || DriverError { message: format!("connect ETIMEDOUT {address}"), code_line: Some("Code: ETIMEDOUT".into()), hint: None, sqlstate: None };
    let extras = match mode {
        None if tunnel.is_some() => {
            let (settings, target) = tunnel.expect("checked");
            c.ssl_mode(SslMode::Disable);
            let stream = ssh_tunnel::open(&settings, &target).await.map_err(ssh_error)?;
            let (client, conn) = tokio::time::timeout(CONNECT_TIMEOUT, c.connect_raw(stream, tokio_postgres::NoTls))
                .await
                .map_err(|_| timed_out())?
                .map_err(|e| add_hint(pg_error(&e, address)))?;
            drive(conn, notices.clone());
            let cancel = Canceller::Ssh(client.cancel_token(), None, settings, target);
            (client, PgExtras { notices, cancel })
        }
        Some((required, verify)) if tunnel.is_some() => {
            let (settings, target) = tunnel.expect("checked");
            c.ssl_mode(if required { SslMode::Require } else { SslMode::Prefer });
            let config = tls::client_config(verify, &t.files).map_err(|m| tls_config_error(&t.engine, m))?;
            let connector = tokio_postgres_rustls::MakeRustlsConnect::new(config);
            let stream = ssh_tunnel::open(&settings, &target).await.map_err(ssh_error)?;
            // The certificate is checked against the database's own host, never the SSH server's.
            let name = tokio_postgres::tls::MakeTlsConnect::<ssh_tunnel::TunnelStream>::make_tls_connect(&mut connector.clone(), &target.host)
                .map_err(|e| DriverError::plain(e.to_string()))?;
            let (client, conn) = tokio::time::timeout(CONNECT_TIMEOUT, c.connect_raw(stream, name))
                .await
                .map_err(|_| timed_out())?
                .map_err(|e| add_hint(pg_error(&e, address)))?;
            drive(conn, notices.clone());
            let cancel = Canceller::Ssh(client.cancel_token(), Some(connector), settings, target);
            (client, PgExtras { notices, cancel })
        }
        None => {
            c.ssl_mode(SslMode::Disable);
            let (client, conn) = c.connect(tokio_postgres::NoTls).await.map_err(|e| add_hint(pg_error(&e, address)))?;
            drive(conn, notices.clone());
            let cancel = Canceller::Plain(client.cancel_token());
            (client, PgExtras { notices, cancel })
        }
        Some((required, verify)) => {
            c.ssl_mode(if required { SslMode::Require } else { SslMode::Prefer });
            let config = tls::client_config(verify, &t.files).map_err(|m| tls_config_error(&t.engine, m))?;
            let connector = tokio_postgres_rustls::MakeRustlsConnect::new(config);
            let (client, conn) = c.connect(connector.clone()).await.map_err(|e| add_hint(pg_error(&e, address)))?;
            drive(conn, notices.clone());
            let cancel = Canceller::Tls(client.cancel_token(), connector);
            (client, PgExtras { notices, cancel })
        }
    };
    Ok(extras)
}

pub(crate) async fn connect_my_session(cfg: &Cfg, readonly: bool) -> Result<mysql_async::Conn, DriverError> {
    let t = Target::of(cfg)?;
    if t.engine == Engine::Postgres {
        return Err(DriverError::plain("Not a MySQL connection"));
    }
    let address = t.address();
    connect_my(&t, &address, readonly).await
}

#[cfg(any(not(unix), test))]
async fn connect_my_with_stream<S>(
    opts: mysql_async::Opts,
    stream: S,
    address: &str,
) -> Result<mysql_async::Conn, DriverError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    match tokio::time::timeout(CONNECT_TIMEOUT, mysql_async::Conn::new_with_stream(opts, stream)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(add_hint(my_error(&e, address))),
        Err(_) => Err(DriverError {
            message: format!("connect ETIMEDOUT {address}"),
            code_line: Some("Code: ETIMEDOUT".into()),
            hint: None,
            sqlstate: None,
        }),
    }
}

async fn connect_my(t: &Target, address: &str, readonly: bool) -> Result<mysql_async::Conn, DriverError> {
    let p = &t.parts;
    let mut b = mysql_async::OptsBuilder::default();
    #[cfg(not(unix))]
    let mut ssh_stream: Option<ssh_tunnel::TunnelStream> = None;
    if let Some(ssh) = &t.ssh {
        let target = t.ssh_target();
        #[cfg(unix)]
        {
            // On Unix, dial a private 0700/0600 peer-UID-checked unix socket into the tunnel and mark it
            // forwarded so TLS and password protection match TCP. The host stays the database's own.
            let socket = ssh_tunnel::socket_bridge(ssh, &target).await.map_err(ssh_error)?;
            b = b
                .ip_or_hostname(target.host)
                .tcp_port(target.port)
                .socket(Some(socket.to_string_lossy().into_owned()))
                .socket_forwarded(true);
        }
        #[cfg(not(unix))]
        {
            // On Windows, hand the authenticated SSH TunnelStream directly to the vendored mysql_async
            // driver (`Conn::new_with_stream`) with zero local listening socket, so no other local process
            // can acquire the channel. `ip_or_hostname` stays the remote DB host for TLS SNI/VERIFY_IDENTITY.
            let stream = ssh_tunnel::open(ssh, &target).await.map_err(ssh_error)?;
            b = b
                .ip_or_hostname(target.host)
                .tcp_port(target.port)
                .prefer_socket(false);
            ssh_stream = Some(stream);
        }
    } else if p.socket.is_empty() {
        b = b
            .ip_or_hostname(if p.host.is_empty() { "localhost".to_string() } else { p.host.clone() })
            .tcp_port(p.port.unwrap_or(3306));
    } else {
        #[cfg(unix)]
        {
            b = b.socket(Some(p.socket.clone()));
        }
        #[cfg(not(unix))]
        {
            return Err(DriverError::plain(
                "MySQL Unix domain socket paths are not supported on Windows",
            ));
        }
    }
    if !p.user.is_empty() {
        b = b.user(Some(p.user.clone()));
    }
    if !p.password.is_empty() {
        b = b.pass(Some(p.password.clone()));
    }
    if !p.database.is_empty() {
        b = b.db_name(Some(p.database.clone()));
    }
    let mode = match &p.ssl {
        Some((name, v)) => my_ssl(v, name)?,
        None => None,
    };
    if let Some(verify) = mode {
        // The same verifier as PostgreSQL's (the vendored mysql_async takes a ready rustls config).
        let config = tls::client_config(verify, &t.files).map_err(|m| tls_config_error(&t.engine, m))?;
        let ssl_opts = mysql_async::SslOpts::default().with_rustls_config(Some(Arc::new(config)));
        b = b.ssl_opts(Some(ssl_opts));
    }
    let mut init = vec!["SET NAMES utf8mb4".to_string()];
    if readonly {
        init.push("SET SESSION TRANSACTION READ ONLY".into());
    }
    // mysql2 connects with FOUND_ROWS: an UPDATE counts the rows it matched, not only the ones it changed.
    let opts: mysql_async::Opts = b.init(init).client_found_rows(true).into();
    #[cfg(not(unix))]
    if let Some(stream) = ssh_stream {
        return connect_my_with_stream(opts, stream, address).await;
    }
    match tokio::time::timeout(CONNECT_TIMEOUT, mysql_async::Conn::new(opts)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(add_hint(my_error(&e, address))),
        Err(_) => Err(DriverError { message: format!("connect ETIMEDOUT {address}"), code_line: Some("Code: ETIMEDOUT".into()), hint: None, sqlstate: None }),
    }
}

pub(crate) struct Probe {
    pub version: String,
    pub databases: Vec<String>,
    /// `Some(None)`: plain text; `None`: the server would not say.
    pub tls: Option<Option<String>>,
}

const MYSQL_SYSTEM_SCHEMAS: [&str; 4] = ["information_schema", "mysql", "performance_schema", "sys"];

fn parse_server_version(text: &str) -> (bool, [u64; 3]) {
    let mariadb = text.to_lowercase().contains("mariadb");
    let stripped = text.strip_prefix("5.5.5-").unwrap_or(text);
    let mut out = [0u64; 3];
    for (i, piece) in stripped.split(|c: char| !c.is_ascii_digit()).take(3).enumerate() {
        out[i] = piece.parse().unwrap_or(0);
    }
    (mariadb, out)
}

/// One connection, closed again: the server's version and the databases the login can open.
pub(crate) async fn probe(cfg: &Cfg) -> Result<Probe, DriverError> {
    let target = Target::of(cfg)?;
    let address = target.address();
    match connect(cfg, false).await? {
        Session::Pg(client) => {
            let version: String = client
                .query_one("SELECT current_setting('server_version') AS version", &[])
                .await
                .map_err(|e| pg_error(&e, &address))?
                .get(0);
            let rows = client
                .query("SELECT datname FROM pg_catalog.pg_database WHERE NOT datistemplate AND datallowconn ORDER BY datname", &[])
                .await
                .map_err(|e| pg_error(&e, &address))?;
            let tls = match client.query_opt("SELECT ssl, version FROM pg_catalog.pg_stat_ssl WHERE pid = pg_backend_pid()", &[]).await {
                Ok(Some(row)) => Some(if row.get::<_, bool>(0) { Some(row.get::<_, Option<String>>(1).unwrap_or_else(|| "TLS".into())) } else { None }),
                _ => None,
            };
            Ok(Probe {
                version: format!("PostgreSQL {}", version.split(' ').next().unwrap_or("")),
                databases: rows.iter().map(|r| r.get::<_, String>(0)).collect(),
                tls,
            })
        }
        Session::My(mut conn) => {
            use mysql_async::prelude::Queryable;
            let version: Option<String> = conn.query_first("SELECT VERSION()").await.map_err(|e| my_error(&e, &address))?;
            let names: Vec<String> = conn.query("SHOW DATABASES").await.map_err(|e| my_error(&e, &address))?;
            let (mariadb, v) = parse_server_version(&version.unwrap_or_default());
            let tls = match conn.query_first::<(String, String), _>("SHOW SESSION STATUS LIKE 'Ssl_version'").await {
                Ok(Some((_, value))) => Some(if value.is_empty() { None } else { Some(value) }),
                Ok(None) => None,
                Err(_) => None,
            };
            let _ = conn.disconnect().await;
            Ok(Probe {
                version: format!("{} {}.{}.{}", if mariadb { "MariaDB" } else { "MySQL" }, v[0], v[1], v[2]),
                databases: names.into_iter().filter(|d| !d.is_empty() && !MYSQL_SYSTEM_SCHEMAS.contains(&d.as_str())).collect(),
                tls,
            })
        }
    }
}

pub(crate) struct TableInfo {
    pub schema: String,
    pub name: String,
    pub row_count: i64,
}

/// Every user table with its row count, as the sidebar lists them.
pub(crate) async fn list_tables(cfg: &Cfg, readonly: bool) -> Result<Vec<TableInfo>, DriverError> {
    let target = Target::of(cfg)?;
    let address = target.address();
    match connect(cfg, readonly).await? {
        Session::Pg(client) => {
            let rows = client
                .query(
                    "SELECT t.schemaname AS schema, t.tablename AS name, COALESCE(s.n_live_tup, 0)::int AS row_count \
                     FROM pg_tables t LEFT JOIN pg_stat_user_tables s ON t.schemaname = s.schemaname AND t.tablename = s.relname \
                     WHERE t.schemaname NOT IN ('pg_catalog', 'information_schema') ORDER BY t.schemaname, t.tablename",
                    &[],
                )
                .await
                .map_err(|e| pg_error(&e, &address))?;
            Ok(rows.iter().map(|r| TableInfo { schema: r.get(0), name: r.get(1), row_count: r.get::<_, i32>(2) as i64 }).collect())
        }
        Session::My(mut conn) => {
            use mysql_async::prelude::Queryable;
            let own: Option<String> = conn.query_first("SELECT DATABASE()").await.map_err(|e| my_error(&e, &address))?.flatten();
            let all = cfg.single_database_off();
            let scoped = match (&own, all) {
                (Some(db), false) => Some(db.clone()),
                _ => None,
            };
            let base = "SELECT TABLE_SCHEMA AS db, TABLE_NAME AS name, TABLE_ROWS AS row_estimate FROM information_schema.TABLES \
                        WHERE TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED') AND ";
            let rows: Vec<(String, String, Option<u64>)> = match scoped {
                Some(db) => conn.exec(format!("{base}TABLE_SCHEMA = ? ORDER BY 1, 2"), (db,)).await,
                None => conn.query(format!("{base}TABLE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys') ORDER BY 1, 2")).await,
            }
            .map_err(|e| my_error(&e, &address))?;
            let _ = conn.disconnect().await;
            Ok(rows.into_iter().map(|(schema, name, n)| TableInfo { schema, name, row_count: n.unwrap_or(0) as i64 }).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Throwaway EC P-256 self-signed server cert (SAN=DNS:db.internal.test, valid 2020-2120) for unit tests.
    const TEST_CERT_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBjzCCATWgAwIBAgIUdOabjzzqRV2MjcLNiP7omSQx9t0wCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQZGIuaW50ZXJuYWwudGVzdDAgFw0yMDAxMDEwMDAwMDBaGA8y
MTIwMDEwMTAwMDAwMFowGzEZMBcGA1UEAwwQZGIuaW50ZXJuYWwudGVzdDBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABPRt+k1Eneyt3+M+t5NO2XF/rGIOMLerWxWi
g7MSzR5cYblDn5dg/EvJdPL8BvMZDy2JT/6U/bcL+4yo/41tB0ijVTBTMBsGA1Ud
EQQUMBKCEGRiLmludGVybmFsLnRlc3QwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8B
Af8EBAMCAoQwEwYDVR0lBAwwCgYIKwYBBQUHAwEwCgYIKoZIzj0EAwIDSAAwRQIh
AOOzq4enlrx7vQ9oPLmdelUREJEvUBsXlEmDGlAJd4RHAiAjwQuZOriFCuYQmcNi
ObCEHkx/MNMQxby4t9tkepjNxA==
-----END CERTIFICATE-----";

    const TEST_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgE9344U/6jhU9Z1hw
eKQM2EkG9E95KpZP4pLqjtb+HCihRANCAAT0bfpNRJ3srd/jPreTTtlxf6xiDjC3
q1sVooOzEs0eXGG5Q5+XYPxLyXTy/AbzGQ8tiU/+lP23C/uMqP+NbQdI
-----END PRIVATE KEY-----";

    fn build_handshake_v10(plugin: &str, offer_ssl: bool) -> Vec<u8> {
        let mut cap_low: u16 = 0x0001 | 0x0002 | 0x0004 | 0x0200 | 0x2000 | 0x8000;
        if offer_ssl {
            cap_low |= 0x0800; // CLIENT_SSL
        }
        let cap_high: u16 = 0x0008; // CLIENT_PLUGIN_AUTH
        let mut p = Vec::new();
        p.push(10); // protocol version
        p.extend_from_slice(b"8.0.36-test\0");
        p.extend_from_slice(&1u32.to_le_bytes()); // conn id
        p.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]); // scramble part 1
        p.push(0); // filler
        p.extend_from_slice(&cap_low.to_le_bytes());
        p.push(45); // utf8mb4
        p.extend_from_slice(&0x0002u16.to_le_bytes()); // autocommit
        p.extend_from_slice(&cap_high.to_le_bytes());
        p.push(21); // auth_plugin_data_len
        p.extend_from_slice(&[0u8; 10]); // reserved
        p.extend_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 0]); // scramble part 2
        p.extend_from_slice(plugin.as_bytes());
        p.push(0);
        p
    }

    fn frame_mysql_packet(seq: u8, payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut out = Vec::with_capacity(4 + len);
        out.push((len & 0xff) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push(((len >> 16) & 0xff) as u8);
        out.push(seq);
        out.extend_from_slice(payload);
        out
    }

    fn ok_packet() -> Vec<u8> {
        vec![0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]
    }

    fn eof_packet() -> Vec<u8> {
        vec![0xfe, 0x00, 0x00, 0x02, 0x00]
    }

    fn col_def_packet(name: &str) -> Vec<u8> {
        let mut p = Vec::new();
        for s in ["def", "", "", "", name, name] {
            p.push(s.len() as u8);
            p.extend_from_slice(s.as_bytes());
        }
        p.push(0x0c); // length of fixed fields
        p.extend_from_slice(&45u16.to_le_bytes()); // charset
        p.extend_from_slice(&20u32.to_le_bytes()); // column length
        p.push(0x08); // MYSQL_TYPE_LONGLONG
        p.extend_from_slice(&0u16.to_le_bytes()); // flags
        p.push(0); // decimals
        p.extend_from_slice(&0u16.to_le_bytes()); // filler
        p
    }

    fn text_row_packet(vals: &[&str]) -> Vec<u8> {
        let mut p = Vec::new();
        for v in vals {
            p.push(v.len() as u8);
            p.extend_from_slice(v.as_bytes());
        }
        p
    }

    enum FakeServerStream {
        Plain(tokio::io::DuplexStream),
        Tls {
            io: tokio::io::DuplexStream,
            conn: rustls::ServerConnection,
            pending: Vec<u8>,
            pos: usize,
        },
    }

    impl FakeServerStream {
        async fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
            match self {
                Self::Plain(io) => {
                    io.write_all(data).await?;
                    io.flush().await
                }
                Self::Tls { io, conn, .. } => {
                    conn.writer().write_all(data)?;
                    Self::flush_tls(io, conn).await
                }
            }
        }

        async fn flush_tls(
            io: &mut tokio::io::DuplexStream,
            conn: &mut rustls::ServerConnection,
        ) -> std::io::Result<()> {
            let mut out = Vec::new();
            while conn.wants_write() {
                conn.write_tls(&mut out)?;
            }
            if !out.is_empty() {
                io.write_all(&out).await?;
                io.flush().await?;
            }
            Ok(())
        }

        async fn read_exact(&mut self, dst: &mut [u8]) -> std::io::Result<()> {
            match self {
                Self::Plain(io) => {
                    io.read_exact(dst).await?;
                    Ok(())
                }
                Self::Tls { io, conn, pending, pos } => {
                    let mut filled = 0;
                    while filled < dst.len() {
                        if *pos < pending.len() {
                            let take = (pending.len() - *pos).min(dst.len() - filled);
                            dst[filled..filled + take].copy_from_slice(&pending[*pos..*pos + take]);
                            *pos += take;
                            filled += take;
                            if *pos == pending.len() {
                                pending.clear();
                                *pos = 0;
                            }
                            continue;
                        }
                        Self::flush_tls(io, conn).await?;
                        let mut raw = [0u8; 4096];
                        let n = io.read(&mut raw).await?;
                        if n == 0 {
                            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"));
                        }
                        let mut slice = &raw[..n];
                        while !slice.is_empty() {
                            conn.read_tls(&mut slice)?;
                            conn.process_new_packets()
                                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                            let mut chunk = [0u8; 4096];
                            loop {
                                match conn.reader().read(&mut chunk) {
                                    Ok(0) => break,
                                    Ok(k) => pending.extend_from_slice(&chunk[..k]),
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                    Err(e) => return Err(e),
                                }
                            }
                        }
                        Self::flush_tls(io, conn).await?;
                    }
                    Ok(())
                }
            }
        }

        async fn upgrade_to_tls(self) -> std::io::Result<Self> {
            let Self::Plain(mut io) = self else { unreachable!() };
            let certs: Vec<_> = rustls_pemfile::certs(&mut TEST_CERT_PEM.as_bytes())
                .collect::<Result<_, _>>()?;
            let key = rustls_pemfile::private_key(&mut TEST_KEY_PEM.as_bytes())?
                .ok_or_else(|| std::io::Error::other("missing test key"))?;
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let cfg = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(std::io::Error::other)?
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .map_err(std::io::Error::other)?;
            let mut conn = rustls::ServerConnection::new(Arc::new(cfg))
                .map_err(std::io::Error::other)?;
            let mut pending = Vec::new();
            while conn.is_handshaking() {
                Self::flush_tls(&mut io, &mut conn).await?;
                if conn.wants_read() {
                    let mut raw = [0u8; 4096];
                    let n = io.read(&mut raw).await?;
                    if n == 0 {
                        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "tls eof"));
                    }
                    let mut slice = &raw[..n];
                    while !slice.is_empty() {
                        conn.read_tls(&mut slice)?;
                        conn.process_new_packets()
                            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                        let mut chunk = [0u8; 4096];
                        loop {
                            match conn.reader().read(&mut chunk) {
                                Ok(0) => break,
                                Ok(k) => pending.extend_from_slice(&chunk[..k]),
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(e) => return Err(e),
                            }
                        }
                    }
                }
            }
            Self::flush_tls(&mut io, &mut conn).await?;
            Ok(Self::Tls { io, conn, pending, pos: 0 })
        }

        async fn read_packet(&mut self) -> std::io::Result<(u8, Vec<u8>)> {
            let mut hdr = [0u8; 4];
            self.read_exact(&mut hdr).await?;
            let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
            let seq = hdr[3];
            let mut body = vec![0u8; len];
            self.read_exact(&mut body).await?;
            Ok((seq, body))
        }

        async fn write_packet(&mut self, seq: u8, payload: &[u8]) -> std::io::Result<()> {
            self.write_all(&frame_mysql_packet(seq, payload)).await
        }
    }

    async fn serve_fake_mysql(server_io: tokio::io::DuplexStream, expect_tls: bool) {
        let mut s = FakeServerStream::Plain(server_io);
        if s.write_packet(0, &build_handshake_v10("mysql_native_password", expect_tls))
            .await
            .is_err()
        {
            return;
        }
        if expect_tls {
            // Read SSLRequest packet, then upgrade the same in-memory stream to TLS.
            if s.read_packet().await.is_err() {
                return;
            }
            s = match s.upgrade_to_tls().await {
                Ok(upgraded) => upgraded,
                Err(_) => return,
            };
        }
        let Ok((seq, _handshake_resp)) = s.read_packet().await else { return };
        if s.write_packet(seq.wrapping_add(1), &ok_packet()).await.is_err() {
            return;
        }
        // Serve commands until COM_QUIT (0x01) or EOF.
        while let Ok((seq, body)) = s.read_packet().await {
            if body.is_empty() || body[0] == 0x01 {
                break;
            }
            if body[0] == 0x03 {
                let sql = String::from_utf8_lossy(&body[1..]).to_uppercase();
                let mut next = seq.wrapping_add(1);
                if sql.starts_with("SELECT ") {
                    let cols: Vec<(&str, &str)> = if sql.contains("@@MAX_ALLOWED_PACKET") {
                        vec![("@@max_allowed_packet", "16777216"), ("@@wait_timeout", "28800")]
                    } else {
                        vec![("v", "42")]
                    };
                    if s.write_packet(next, &[cols.len() as u8]).await.is_err() {
                        break;
                    }
                    next = next.wrapping_add(1);
                    for (name, _) in &cols {
                        if s.write_packet(next, &col_def_packet(name)).await.is_err() {
                            return;
                        }
                        next = next.wrapping_add(1);
                    }
                    if s.write_packet(next, &eof_packet()).await.is_err() {
                        break;
                    }
                    next = next.wrapping_add(1);
                    let vals: Vec<&str> = cols.iter().map(|(_, v)| *v).collect();
                    if s.write_packet(next, &text_row_packet(&vals)).await.is_err() {
                        break;
                    }
                    next = next.wrapping_add(1);
                    if s.write_packet(next, &eof_packet()).await.is_err() {
                        break;
                    }
                } else if s.write_packet(next, &ok_packet()).await.is_err() {
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn mysql_conn_new_with_stream_handshakes_directly_without_listener() {
        use mysql_async::prelude::Queryable;

        // Pre-connected in-memory duplex pair (same ownership model as russh::ChannelStream):
        // zero listening socket exists, so no unintended local process can acquire the channel.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(serve_fake_mysql(server_io, false));

        // Point ip_or_hostname/tcp_port at an unreachable port (1) to prove Conn::new_with_stream
        // never dials TCP and exclusively uses the caller-owned stream.
        let opts: mysql_async::Opts = mysql_async::OptsBuilder::default()
            .ip_or_hostname("127.0.0.1")
            .tcp_port(1)
            .prefer_socket(false)
            .user(Some("tester"))
            .init(vec!["SET NAMES utf8mb4".to_string()])
            .into();

        let mut conn = connect_my_with_stream(opts, client_io, "127.0.0.1:1")
            .await
            .expect("connect over caller-owned stream");
        let answer: Option<u64> = conn.query_first("SELECT 42").await.unwrap();
        assert_eq!(answer, Some(42));
        conn.disconnect().await.unwrap();
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn mysql_conn_new_with_stream_enforces_tls_and_remote_hostname_verification() {
        use mysql_async::prelude::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let ca_path = dir.path().join("ca.pem");
        std::fs::write(&ca_path, TEST_CERT_PEM).unwrap();
        let files = Files {
            ca: Some(ca_path.to_string_lossy().into_owned()),
            ..Default::default()
        };

        // Positive: matching remote hostname (`db.internal.test`) passes VERIFY_IDENTITY over Custom stream.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(serve_fake_mysql(server_io, true));
        let tls_cfg = tls::client_config(Verify::Full, &files).unwrap();
        let opts: mysql_async::Opts = mysql_async::OptsBuilder::default()
            .ip_or_hostname("db.internal.test")
            .tcp_port(3306)
            .prefer_socket(false)
            .user(Some("tester"))
            .ssl_opts(Some(
                mysql_async::SslOpts::default().with_rustls_config(Some(Arc::new(tls_cfg))),
            ))
            .init(vec!["SET NAMES utf8mb4".to_string()])
            .into();
        let mut conn = connect_my_with_stream(opts, client_io, "db.internal.test:3306")
            .await
            .expect("TLS VERIFY_IDENTITY over direct stream must succeed for matching host");
        let answer: Option<u64> = conn.query_first("SELECT 42").await.unwrap();
        assert_eq!(answer, Some(42));
        conn.disconnect().await.unwrap();
        srv.await.unwrap();

        // Negative: mismatched remote hostname must be rejected by VERIFY_IDENTITY.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(serve_fake_mysql(server_io, true));
        let tls_cfg = tls::client_config(Verify::Full, &files).unwrap();
        let opts: mysql_async::Opts = mysql_async::OptsBuilder::default()
            .ip_or_hostname("wrong.internal.test")
            .tcp_port(3306)
            .prefer_socket(false)
            .user(Some("tester"))
            .ssl_opts(Some(
                mysql_async::SslOpts::default().with_rustls_config(Some(Arc::new(tls_cfg))),
            ))
            .into();
        let err = connect_my_with_stream(opts, client_io, "wrong.internal.test:3306")
            .await
            .expect_err("TLS VERIFY_IDENTITY must reject mismatched hostname");
        assert!(
            err.message.to_lowercase().contains("altnames")
                || err.message.to_lowercase().contains("certificate"),
            "unexpected error: {err:?}"
        );
        let _ = srv.await;
    }

    #[tokio::test]
    async fn mysql_conn_new_with_stream_never_sends_cleartext_caching_sha2_password() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move {
            let mut s = FakeServerStream::Plain(server_io);
            s.write_packet(0, &build_handshake_v10("caching_sha2_password", false))
                .await
                .unwrap();
            let (seq, _resp) = s.read_packet().await.unwrap();
            // Ask client to perform full auth (`0x01 0x04`). On an unencrypted remote stream
            // (unlike a trusted local Unix socket), mysql_async MUST request the server's RSA
            // public key (`0x02`) and NEVER send the plaintext password.
            s.write_packet(seq.wrapping_add(1), &[0x01, 0x04])
                .await
                .unwrap();
            let (_seq2, auth_reply) = s.read_packet().await.unwrap();
            auth_reply
        });

        let opts: mysql_async::Opts = mysql_async::OptsBuilder::default()
            .ip_or_hostname("db.internal.test")
            .tcp_port(3306)
            .prefer_socket(false)
            .user(Some("tester"))
            .pass(Some("super-secret-pw"))
            .into();
        let _ = connect_my_with_stream(opts, client_io, "db.internal.test:3306").await;
        let auth_reply = srv.await.unwrap();
        assert_eq!(
            auth_reply,
            vec![0x02],
            "unencrypted Custom stream must request RSA public key, never send plaintext password"
        );
    }
}
