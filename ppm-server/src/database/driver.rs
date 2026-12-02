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

async fn connect_my(t: &Target, address: &str, readonly: bool) -> Result<mysql_async::Conn, DriverError> {
    let p = &t.parts;
    let mut b = mysql_async::OptsBuilder::default();
    let tls_hostname_override: Option<String> = if let Some(ssh) = &t.ssh {
        let target = t.ssh_target();
        #[cfg(unix)]
        {
            // mysql_async cannot be handed a stream: it dials a private unix socket that takes this one connection into the tunnel,
            // and is told the socket is forwarded, so it negotiates TLS and protects the password as it would over TCP. The host
            // stays the database's own: it is the name a certificate is checked against, never the tunnel's.
            let socket = ssh_tunnel::socket_bridge(ssh, &target).await.map_err(ssh_error)?;
            b = b
                .ip_or_hostname(target.host)
                .tcp_port(target.port)
                .socket(Some(socket.to_string_lossy().into_owned()))
                .socket_forwarded(true);
            None
        }
        #[cfg(not(unix))]
        {
            // Windows has no Unix domain socket transport in mysql_async: forward this single connection over an
            // ephemeral loopback TCP listener closed immediately on accept, and override TLS hostname verification
            // to the remote database's own host rather than 127.0.0.1.
            let local_port = ssh_tunnel::tcp_bridge(ssh, &target).await.map_err(ssh_error)?;
            b = b.ip_or_hostname("127.0.0.1").tcp_port(local_port);
            Some(target.host)
        }
    } else if p.socket.is_empty() {
        b = b
            .ip_or_hostname(if p.host.is_empty() { "localhost".to_string() } else { p.host.clone() })
            .tcp_port(p.port.unwrap_or(3306));
        None
    } else {
        #[cfg(unix)]
        {
            b = b.socket(Some(p.socket.clone()));
            None
        }
        #[cfg(not(unix))]
        {
            return Err(DriverError::plain(
                "MySQL Unix domain socket paths are not supported on Windows",
            ));
        }
    };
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
        let ssl_opts = mysql_async::SslOpts::default()
            .with_rustls_config(Some(Arc::new(config)))
            .with_danger_tls_hostname_override(tls_hostname_override);
        b = b.ssl_opts(Some(ssl_opts));
    }
    let mut init = vec!["SET NAMES utf8mb4".to_string()];
    if readonly {
        init.push("SET SESSION TRANSACTION READ ONLY".into());
    }
    // mysql2 connects with FOUND_ROWS: an UPDATE counts the rows it matched, not only the ones it changed.
    let opts: mysql_async::Opts = b.init(init).client_found_rows(true).into();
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
