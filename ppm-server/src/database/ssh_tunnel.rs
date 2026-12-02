//! SSH tunnels for saved server connections (the connection form's SSH Tunnel tab), with no TCP port opened on the PPM host.
//!
//! The pinned server hands the database driver the SSH channel itself rather than a forwarded local port, so nothing else
//! on a shared machine can ride the tunnel. PostgreSQL does the same here (`connect_raw` over the channel). mysql_async
//! cannot be given a stream, so MySQL gets a unix socket in a private (0700) directory that accepts exactly one
//! connection and is deleted the moment it has it.
//!
//! One SSH session per tunnel settings and database address, opened on first use and shared by every connection behind
//! it. It closes after a minute with no channel open, on Disconnect, and on an edit or delete of the connection.
//! Hosts are trusted on first use into `<data home>/ssh/known_hosts` (OpenSSH's own format); a changed key is refused
//! before any credential is sent.
use super::config::{self, Cfg, J};
use russh::{
    client::{self, Handle},
    keys::{self, ssh_key::PublicKey, HashAlg, PrivateKey, PrivateKeyWithHashAlg},
    ChannelOpenFailure, Disconnect,
};
use std::{
    collections::HashMap,
    future::Future,
    io,
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, LazyLock, Mutex,
    },
    task::{Context, Poll},
    time::Duration,
};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The SSH handshake and login, for each hop: a bastion has a budget of its own.
pub(crate) const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// The SSH server's own connect to the next hop, bounded as a direct connection's is.
pub(crate) const FORWARD_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_IDLE_CLOSE: Duration = Duration::from_secs(60);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_COUNT_MAX: usize = 3;
const DEFAULT_PORT: u16 = 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Auth,
    Agent,
    Key,
    HostKey,
    Timeout,
    Network,
    Forward,
    Config,
}

/// A tunnel failure in the pinned server's words, with what to do about it when there is something to say.
#[derive(Clone, Debug)]
pub(crate) struct SshError {
    pub kind: Kind,
    pub message: String,
    pub hint: Option<String>,
}
impl SshError {
    fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), hint: None }
    }
    fn hinted(kind: Kind, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self { kind, message: message.into(), hint: Some(hint.into()) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Auth {
    Password,
    Agent,
    KeyFile,
}

#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub bastion: String,
    pub auth: Auth,
    pub password: String,
    pub passphrase: String,
    pub key_file: String,
    /// What identifies these settings (secrets included, never printed): a changed password gets a new session.
    fingerprint: String,
}

/// Where the database is, as the SSH server sees it.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub host: String,
    pub port: u16,
}

/// One SSH server a tunnel went through, with the host key it showed (`ssh` in a Test result).
#[derive(Clone, Debug)]
pub(crate) struct SshHop {
    pub host: String,
    pub fingerprint: String,
    pub first_seen: bool,
}

impl Settings {
    /// The tunnel settings of a saved config, or None when the tunnel is off.
    pub(crate) fn of(cfg: &Cfg) -> Option<Settings> {
        let J::Obj(o) = cfg.get("ssh")? else { return None };
        let field = |k: &str| o.iter().find(|(n, _)| n == k).map(|(_, v)| v);
        if field("enabled") != Some(&J::Bool(true)) {
            return None;
        }
        let text = |k: &str| field(k).and_then(J::as_str).unwrap_or("").to_string();
        let auth = match field("auth").and_then(J::as_str) {
            Some("agent") => Auth::Agent,
            Some("keyFile") => Auth::KeyFile,
            _ => Auth::Password,
        };
        let port = match field("port") {
            Some(J::Num(n)) => n.as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(DEFAULT_PORT),
            _ => DEFAULT_PORT,
        };
        Some(Settings {
            host: text("host").trim().to_string(),
            port,
            user: text("user").trim().to_string(),
            bastion: text("bastionHost").trim().to_string(),
            auth,
            password: text("password"),
            passphrase: text("passphrase"),
            key_file: text("keyFile").trim().to_string(),
            fingerprint: J::Obj(o.clone()).to_value().to_string(),
        })
    }
}

/// The user `ssh` would log in as when none is given; empty when the process cannot tell.
pub(crate) fn local_user() -> String {
    for name in ["USER", "LOGNAME"] {
        if let Some(v) = std::env::var(name).ok().filter(|v| !v.is_empty()) {
            return v;
        }
    }
    #[cfg(windows)]
    if let Some(v) = std::env::var("USERNAME").ok().filter(|v| !v.is_empty()) {
        return v;
    }
    #[cfg(unix)]
    {
        let uid = crate::platform::current_uid()
            .map(|u| u.to_string())
            .unwrap_or_default();
        if !uid.is_empty() {
            return std::fs::read_to_string("/etc/passwd")
                .ok()
                .and_then(|t| {
                    t.lines().find_map(|l| {
                        let f: Vec<&str> = l.split(':').collect();
                        (f.len() > 2 && f[2] == uid).then(|| f[0].to_string())
                    })
                })
                .unwrap_or_default();
        }
    }
    String::new()
}

/// Relative to the user's runtime directory: systemd's own agent unit, GNOME (gcr, then keyring), gpg-agent.
#[cfg(unix)]
const RUNTIME_SOCKETS: [&str; 4] = ["ssh-agent.socket", "gcr/ssh", "keyring/ssh", "gnupg/S.gpg-agent.ssh"];

#[cfg(unix)]
fn is_socket(p: &std::path::Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(p).is_ok_and(|m| m.file_type().is_socket())
}

/// The agent socket (Unix) or named pipe (Windows) to authenticate with, or None when the host has none.
/// `SSH_AUTH_SOCK` is not enough on Linux: a PPM started by its service unit gets none even while the desktop
/// beside it has an agent.
pub(crate) fn find_agent() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        if let Some(given) = std::env::var_os("SSH_AUTH_SOCK")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        {
            if is_socket(&given) {
                return Some(given);
            }
        }
        let mut dirs: Vec<PathBuf> = vec![];
        if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
            dirs.push(d.into());
        }
        if let Some(uid) = crate::platform::current_uid() {
            let own = PathBuf::from(format!("/run/user/{uid}"));
            if !dirs.contains(&own) {
                dirs.push(own);
            }
        }
        dirs.iter()
            .flat_map(|d| RUNTIME_SOCKETS.iter().map(move |n| d.join(n)))
            .find(|p| is_socket(p))
    }
    #[cfg(windows)]
    {
        const ERROR_PIPE_BUSY: i32 = 231;
        let pipe_exists = |p: &std::path::Path| -> bool {
            match std::fs::metadata(p) {
                Ok(_) => true,
                Err(e) => e.raw_os_error() == Some(ERROR_PIPE_BUSY),
            }
        };
        if let Some(given) = std::env::var_os("SSH_AUTH_SOCK")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        {
            if pipe_exists(&given) {
                return Some(given);
            }
        }
        let default_pipe = PathBuf::from(r"\\.\pipe\openssh-ssh-agent");
        pipe_exists(&default_pipe).then_some(default_pipe)
    }
}

// ---- known hosts --------------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) enum HostKeyCheck {
    Known(String),
    Added(String),
    Changed { fingerprint: String, recorded: Vec<String>, lines: Vec<usize> },
}
impl HostKeyCheck {
    fn fingerprint(&self) -> &str {
        match self {
            Self::Known(f) | Self::Added(f) => f,
            Self::Changed { fingerprint, .. } => fingerprint,
        }
    }
}

pub(crate) fn known_hosts_path() -> io::Result<PathBuf> {
    let home = crate::storage::data_home().map_err(|e| io::Error::other(e.to_string()))?;
    Ok(home.join("ssh").join("known_hosts"))
}

/// How OpenSSH names a host in `known_hosts`: bare on port 22, `[host]:port` on any other.
fn known_host_name(host: &str, port: u16) -> String {
    let name = host.to_lowercase();
    if port == DEFAULT_PORT { name } else { format!("[{name}]:{port}") }
}

fn fingerprint_of(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// Fingerprint of a recorded base64 blob, `SHA256:…` as `ssh-keygen -l` prints it.
fn fingerprint_of_blob(blob: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let bytes = base64::engine::general_purpose::STANDARD.decode(blob).unwrap_or_default();
    let sum = Sha256::digest(bytes);
    format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(sum))
}

/// Check the key `host:port` showed against the file, recording it when the host is new. Hashed names and `@` lines are
/// OpenSSH's; PPM writes neither and reads neither.
pub(crate) fn check_host_key(file: &std::path::Path, host: &str, port: u16, key: &PublicKey) -> io::Result<HostKeyCheck> {
    use base64::Engine;
    use std::io::Write;
    let name = known_host_name(host, port);
    let fingerprint = fingerprint_of(key);
    let blob = base64::engine::general_purpose::STANDARD.encode(key.to_bytes().map_err(|e| io::Error::other(e.to_string()))?);
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut recorded: Vec<(String, usize)> = vec![];
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(names), Some(_), Some(k)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if names.split(',').any(|n| n.to_lowercase() == name) {
            recorded.push((k.to_string(), index + 1));
        }
    }
    if recorded.iter().any(|(k, _)| *k == blob) {
        return Ok(HostKeyCheck::Known(fingerprint));
    }
    if !recorded.is_empty() {
        return Ok(HostKeyCheck::Changed {
            fingerprint,
            recorded: recorded.iter().map(|(k, _)| fingerprint_of_blob(k)).collect(),
            lines: recorded.iter().map(|(_, l)| *l).collect(),
        });
    }
    if let Some(dir) = file.parent() {
        crate::platform::create_dir_all_private_0700(dir)?;
    }
    let mut out = crate::platform::open_append_create_private_0600(file)?;
    writeln!(out, "{name} {} {blob}", key.algorithm().as_str())?;
    Ok(HostKeyCheck::Added(fingerprint))
}

// ---- one hop ------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Hop {
    host: String,
    port: u16,
    user: String,
}

fn hops_of(s: &Settings) -> Result<Vec<Hop>, SshError> {
    if s.host.is_empty() {
        return Err(SshError::new(Kind::Config, "Enter the SSH host."));
    }
    let user = if s.user.is_empty() { local_user() } else { s.user.clone() };
    if user.is_empty() {
        return Err(SshError::new(Kind::Config, "Enter the SSH login: PPM cannot tell which user it runs as."));
    }
    let server = Hop { host: s.host.clone(), port: s.port, user: user.clone() };
    if s.bastion.is_empty() {
        return Ok(vec![server]);
    }
    let (b_user, b_host, b_port) = config::parse_ssh_address(&s.bastion).map_err(|e| SshError::new(Kind::Config, e))?;
    Ok(vec![Hop { host: b_host, port: b_port as u16, user: if b_user.is_empty() { user } else { b_user } }, server])
}

/// The route for the log and the Test's details: logins and hosts, never a credential.
pub(crate) fn route_label(s: &Settings, target: &Target) -> String {
    let route = match hops_of(s) {
        Ok(h) => {
            let named: Vec<String> = h.iter().map(|h| format!("{}@{}:{}", h.user.split(':').next().unwrap_or(""), h.host, h.port)).collect();
            if named.len() > 1 { format!("{} via {}", named[1], named[0]) } else { named[0].clone() }
        }
        Err(_) => format!("{}:{}", s.host, s.port),
    };
    format!("{route} → {}:{}", target.host, target.port)
}

/// The host key check a hop's handler made, so a refused login can say why.
type Seen = Arc<Mutex<Option<HostKeyCheck>>>;

struct HopHandler {
    host: String,
    port: u16,
    seen: Seen,
    /// The reason text the SSH server gave when it last refused to open a channel (`Connection refused`).
    failure: Arc<Mutex<String>>,
}
/// One logged-in hop and where its channel refusals are recorded.
struct Hopped {
    handle: Handle<HopHandler>,
    failure: Arc<Mutex<String>>,
}
impl client::Handler for HopHandler {
    type Error = russh::Error;
    async fn channel_open_failure(&mut self, _channel: russh::ChannelId, _reason: ChannelOpenFailure, description: &str, _language: &str, _session: &mut client::Session) -> Result<(), Self::Error> {
        *self.failure.lock().unwrap() = description.to_string();
        Ok(())
    }
    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        let file = known_hosts_path().map_err(russh::Error::from)?;
        let check = check_host_key(&file, &self.host, self.port, key).map_err(russh::Error::from)?;
        let accept = !matches!(check, HostKeyCheck::Changed { .. });
        *self.seen.lock().unwrap() = Some(check);
        Ok(accept)
    }
}

fn client_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        keepalive_interval: Some(KEEPALIVE_INTERVAL),
        keepalive_max: KEEPALIVE_COUNT_MAX,
        // Idle is the registry's call (a minute with no channel), not the protocol's.
        inactivity_timeout: None,
        ..Default::default()
    })
}

fn io_failure(e: &io::Error, hop: &Hop) -> SshError {
    use io::ErrorKind::*;
    let at = format!("{}:{}", hop.host, hop.port);
    let text = e.to_string();
    if matches!(e.kind(), ConnectionRefused) {
        return SshError::hinted(Kind::Network, format!("Nothing accepts SSH connections at {at} (ECONNREFUSED)."), "Check the SSH port, and that the SSH server is running.");
    }
    if text.contains("lookup address") || text.contains("Name or service not known") || text.contains("Temporary failure in name resolution") {
        let code = if text.contains("Temporary failure") { "EAI_AGAIN" } else { "ENOTFOUND" };
        return SshError::hinted(Kind::Network, format!("Cannot find the SSH host {} ({code}).", hop.host), "Check the host name on the SSH Tunnel tab.");
    }
    SshError::new(Kind::Network, format!("Cannot reach the SSH server {at}: {text}"))
}

fn hostkey_changed(hop: &Hop, check: &HostKeyCheck) -> SshError {
    let HostKeyCheck::Changed { fingerprint, recorded, lines } = check else { unreachable!() };
    let file = known_hosts_path().map(|p| p.display().to_string()).unwrap_or_else(|_| "PPM's known_hosts".into());
    let where_ = format!("{file}, line{} {}", if lines.len() > 1 { "s" } else { "" }, lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join(", "));
    SshError::hinted(
        Kind::HostKey,
        format!("The SSH server {}:{} showed a different host key ({fingerprint}) from the one PPM recorded ({}).", hop.host, hop.port, recorded.join(", ")),
        format!("Someone may be in the middle, or the server was reinstalled. Only if you know it was reinstalled, delete {where_} and connect again."),
    )
}

fn hop_error(e: russh::Error, hop: &Hop, seen: &Seen) -> SshError {
    if let Some(c @ HostKeyCheck::Changed { .. }) = &*seen.lock().unwrap() {
        return hostkey_changed(hop, c);
    }
    let at = format!("{}:{}", hop.host, hop.port);
    match e {
        russh::Error::IO(io) => io_failure(&io, hop),
        other => SshError::new(Kind::Network, format!("The SSH connection to {at} failed: {other}")),
    }
}

fn auth_refused(hop: &Hop, s: &Settings) -> SshError {
    let how = match s.auth {
        Auth::Password => "the password",
        Auth::Agent => "the keys in the SSH agent",
        Auth::KeyFile => "the key file",
    };
    SshError::hinted(
        Kind::Auth,
        format!("The SSH server {}:{} refused {}'s login with {how}.", hop.host, hop.port, hop.user),
        "Check the login and the credentials on the SSH Tunnel tab.",
    )
}

/// Reads the key file the way the form's path means it (`~` is the PPM host's home) and opens it.
fn load_key(s: &Settings) -> Result<Arc<PrivateKey>, SshError> {
    if s.key_file.is_empty() {
        return Err(SshError::new(Kind::Key, "Pick the private key file."));
    }
    let full = match s.key_file.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest)).unwrap_or_else(|| s.key_file.clone().into()),
        None => s.key_file.clone().into(),
    };
    match std::fs::metadata(&full) {
        Ok(m) if m.is_dir() => return Err(SshError::new(Kind::Key, format!("Cannot read the SSH key file {}: that is a folder", s.key_file))),
        Ok(m) if !m.is_file() => return Err(SshError::new(Kind::Key, format!("Cannot read the SSH key file {}: that is not a regular file", s.key_file))),
        Ok(m) if m.len() > 2 * 1024 * 1024 => return Err(SshError::new(Kind::Key, format!("Cannot read the SSH key file {}: it is far too big for a key", s.key_file))),
        Ok(_) => {}
        Err(e) => {
            let why = match e.kind() {
                io::ErrorKind::NotFound => "no such file on the PPM host".to_string(),
                io::ErrorKind::PermissionDenied => "PPM is not allowed to read it".to_string(),
                _ => e.to_string(),
            };
            return Err(SshError::new(Kind::Key, format!("Cannot read the SSH key file {}: {why}", s.key_file)));
        }
    }
    let passphrase = (!s.passphrase.is_empty()).then_some(s.passphrase.as_str());
    keys::load_secret_key(&full, passphrase).map(Arc::new).map_err(|e| {
        let text = e.to_string();
        if matches!(e, keys::Error::KeyIsEncrypted) && passphrase.is_none() {
            SshError::hinted(Kind::Key, "The key file is protected by a passphrase.", "Enter it in Key file passphrase.")
        } else if matches!(e, keys::Error::KeyIsEncrypted) || (passphrase.is_some() && matches!(e, keys::Error::KeyIsCorrupt | keys::Error::SshKey(_) | keys::Error::Pad(_) | keys::Error::Unpad(_) | keys::Error::Decode(_))) {
            SshError { kind: Kind::Key, message: "The key file's passphrase is wrong.".into(), hint: passphrase.is_none().then(|| "Enter it in Key file passphrase.".into()) }
        } else if matches!(e, keys::Error::CouldNotReadKey) {
            SshError::hinted(Kind::Key, format!("{} is not a private key.", s.key_file), "A file ending in .pub is the public half; pick the one without it.")
        } else {
            SshError::new(Kind::Key, format!("Cannot use the key file {}: {text}", s.key_file))
        }
    })
}

async fn login(handle: &mut Handle<HopHandler>, hop: &Hop, s: &Settings) -> Result<(), SshError> {
    let refused = || auth_refused(hop, s);
    let broken = |e: russh::Error| SshError::new(Kind::Network, format!("The SSH connection to {}:{} failed: {e}", hop.host, hop.port));
    match s.auth {
        Auth::Password => {
            let r = handle.authenticate_password(hop.user.clone(), s.password.clone()).await.map_err(broken)?;
            let client::AuthResult::Failure { remaining_methods, .. } = r else { return Ok(()) };
            // Many servers turn plain password logins off and ask the same question through keyboard-interactive.
            if !remaining_methods.iter().any(|m| matches!(m, russh::MethodKind::KeyboardInteractive)) {
                return Err(refused());
            }
            let mut reply = handle.authenticate_keyboard_interactive_start(hop.user.clone(), None::<String>).await.map_err(broken)?;
            for _ in 0..4 {
                match reply {
                    client::KeyboardInteractiveAuthResponse::Success => return Ok(()),
                    client::KeyboardInteractiveAuthResponse::Failure { .. } => return Err(refused()),
                    client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let answers = prompts.iter().map(|_| s.password.clone()).collect();
                        reply = handle.authenticate_keyboard_interactive_respond(answers).await.map_err(broken)?;
                    }
                }
            }
            Err(refused())
        }
        Auth::KeyFile => {
            let key = load_key(s)?;
            let hash = match handle.best_supported_rsa_hash().await.map_err(broken)? {
                Some(h) => h,
                None => None,
            };
            let r = handle.authenticate_publickey(hop.user.clone(), PrivateKeyWithHashAlg::new(key, hash)).await.map_err(broken)?;
            if matches!(r, client::AuthResult::Success) { Ok(()) } else { Err(refused()) }
        }
        Auth::Agent => {
            let Some(socket) = find_agent() else {
                return Err(SshError::hinted(
                    Kind::Agent,
                    "No SSH agent found on the PPM host.",
                    "Start one there and add your key (ssh-add), or pick Key file and point it at the key.",
                ));
            };
            let agent_failed = |e: keys::Error| SshError::hinted(Kind::Agent, format!("The SSH agent failed: {e}"), "Check that the agent is running and holds a key (ssh-add -l).");
            #[cfg(unix)]
            let mut agent = keys::agent::client::AgentClient::connect_uds(&socket)
                .await
                .map_err(agent_failed)?;
            #[cfg(windows)]
            let mut agent = keys::agent::client::AgentClient::connect_named_pipe(&socket)
                .await
                .map_err(agent_failed)?;
            let identities = agent.request_identities().await.map_err(agent_failed)?;
            let hash = handle.best_supported_rsa_hash().await.map_err(broken)?.flatten();
            for identity in identities {
                let keys::agent::AgentIdentity::PublicKey { key, .. } = identity else { continue };
                let hash_alg = if key.algorithm().is_rsa() { hash } else { None };
                match handle.authenticate_publickey_with(hop.user.clone(), key, hash_alg, &mut agent).await {
                    Ok(client::AuthResult::Success) => return Ok(()),
                    Ok(_) | Err(_) => continue,
                }
            }
            Err(refused())
        }
    }
}

/// Log in to one hop, over `over` when it is reached through the previous one.
async fn connect_hop<S>(hop: &Hop, s: &Settings, stream: S, hops: &mut Vec<SshHop>) -> Result<Hopped, SshError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let seen: Seen = Default::default();
    let failure: Arc<Mutex<String>> = Default::default();
    let handler = HopHandler { host: hop.host.clone(), port: hop.port, seen: seen.clone(), failure: failure.clone() };
    let run = async {
        let mut handle = client::connect_stream(client_config(), stream, handler).await.map_err(|e| hop_error(e, hop, &seen))?;
        // Read here, before any credential is sent: a changed key never gets that far.
        if let Some(check) = seen.lock().unwrap().clone() {
            hops.push(SshHop { host: format!("{}:{}", hop.host, hop.port), fingerprint: check.fingerprint().to_string(), first_seen: matches!(check, HostKeyCheck::Added(_)) });
        }
        login(&mut handle, hop, s).await?;
        Ok(Hopped { handle, failure })
    };
    match tokio::time::timeout(READY_TIMEOUT, run).await {
        Ok(r) => r,
        Err(_) => Err(SshError::new(Kind::Timeout, format!("The SSH server {}:{} did not finish logging in within {} s.", hop.host, hop.port, READY_TIMEOUT.as_secs()))),
    }
}

async fn dial(hop: &Hop) -> Result<tokio::net::TcpStream, SshError> {
    let connect = tokio::net::TcpStream::connect((hop.host.as_str(), hop.port));
    match tokio::time::timeout(READY_TIMEOUT, connect).await {
        Ok(Ok(sock)) => {
            let _ = sock.set_nodelay(true);
            Ok(sock)
        }
        Ok(Err(e)) => Err(io_failure(&e, hop)),
        Err(_) => Err(SshError::new(Kind::Timeout, format!("The SSH server {}:{} did not finish logging in within {} s.", hop.host, hop.port, READY_TIMEOUT.as_secs()))),
    }
}

// ---- the registry -------------------------------------------------------------------------------------------------

struct Live {
    label: String,
    /// Bastion first; the last one carries the channels.
    handles: Vec<Hopped>,
    hops: Vec<SshHop>,
    channels: AtomicUsize,
    /// Bumped whenever a channel opens, so a pending idle close can tell it is stale.
    epoch: AtomicU64,
    closed: AtomicBool,
}

struct Slot {
    id: String,
    scope: String,
    fingerprint: String,
    live: tokio::sync::OnceCell<Arc<Live>>,
}

static SLOTS: LazyLock<Mutex<HashMap<String, Arc<Slot>>>> = LazyLock::new(Default::default);
static IDLE_CLOSE_MS: AtomicU64 = AtomicU64::new(DEFAULT_IDLE_CLOSE.as_millis() as u64);

tokio::task_local! {
    /// A Test's own scope: its tunnel is its own and is closed with it, so it never ends one a saved connection is using.
    static SCOPE: String;
}

pub(crate) async fn with_scope<F: Future>(scope: String, f: F) -> F::Output {
    SCOPE.scope(scope, f).await
}
fn current_scope() -> String {
    SCOPE.try_with(|s| s.clone()).unwrap_or_default()
}

fn slot_id(s: &Settings, scope: &str, target: &Target) -> String {
    format!("{}\n{}\n{}:{}", s.fingerprint, scope, target.host.to_lowercase(), target.port)
}

async fn end(live: &Live) {
    if live.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    // The server first: its connection runs inside the bastion's.
    for h in live.handles.iter().rev() {
        let _ = h.handle.disconnect(Disconnect::ByApplication, "", "en").await;
    }
}

/// Take the slot out of the registry (if it is still the one registered) and end its session.
async fn close_slot(slot: &Arc<Slot>) {
    {
        let mut slots = SLOTS.lock().unwrap();
        if slots.get(&slot.id).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            slots.remove(&slot.id);
        }
    }
    if let Some(live) = slot.live.get() {
        end(live).await;
    }
}

async fn open_session(s: &Settings, target: &Target) -> Result<Live, SshError> {
    let route = hops_of(s)?;
    let started = std::time::Instant::now();
    let mut handles: Vec<Hopped> = vec![];
    let mut hops: Vec<SshHop> = vec![];
    for hop in &route {
        let result = match handles.last() {
            None => match dial(hop).await {
                Ok(sock) => connect_hop(hop, s, sock, &mut hops).await,
                Err(e) => Err(e),
            },
            Some(through) => {
                through.failure.lock().unwrap().clear();
                let channel = match tokio::time::timeout(FORWARD_TIMEOUT, through.handle.channel_open_direct_tcpip(hop.host.clone(), hop.port as u32, "127.0.0.1", 0)).await {
                    Ok(Ok(c)) => c,
                    Ok(Err(e)) => {
                        let why = forward_reason(&e, &through.failure.lock().unwrap());
                        let err = SshError::new(Kind::Forward, format!("The bastion could not reach the SSH server {}:{}: {why}", hop.host, hop.port));
                        for h in handles.iter().rev() {
                            let _ = h.handle.disconnect(Disconnect::ByApplication, "", "en").await;
                        }
                        return Err(err);
                    }
                    Err(_) => {
                        for h in handles.iter().rev() {
                            let _ = h.handle.disconnect(Disconnect::ByApplication, "", "en").await;
                        }
                        return Err(SshError::new(Kind::Forward, format!("The bastion could not reach the SSH server {}:{}: no answer within {} s", hop.host, hop.port, FORWARD_TIMEOUT.as_secs())));
                    }
                };
                connect_hop(hop, s, channel.into_stream(), &mut hops).await
            }
        };
        match result {
            Ok(h) => handles.push(h),
            Err(e) => {
                for h in handles.iter().rev() {
                    let _ = h.handle.disconnect(Disconnect::ByApplication, "", "en").await;
                }
                return Err(e);
            }
        }
    }
    let label = route_label(s, target);
    eprintln!("[db] SSH tunnel up {label} in {}ms", started.elapsed().as_millis());
    Ok(Live { label, handles, hops, channels: AtomicUsize::new(0), epoch: AtomicU64::new(0), closed: AtomicBool::new(false) })
}

/// The reason in a channel open failure: the server's own words (`Connection refused`) when it sent any, else RFC 4254's code name.
/// OpenSSH describes a forward its own policy refuses (PermitOpen, AllowTcpForwarding) only as "open failed", which says less than the code.
fn forward_reason(e: &russh::Error, description: &str) -> String {
    let text = description.trim();
    if matches!(e, russh::Error::ChannelOpenFailure(_)) && !text.is_empty() && !(text == "open failed" && !matches!(e, russh::Error::ChannelOpenFailure(ChannelOpenFailure::Other { .. }))) {
        return text.to_string();
    }
    match e {
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited) => "administratively prohibited".into(),
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed) => "connect failed".into(),
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::UnknownChannelType) => "unknown channel type".into(),
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::ResourceShortage) => "resource shortage".into(),
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::Other { reason, .. }) if !reason.is_empty() => reason.clone(),
        other => other.to_string(),
    }
}

/// What to say when the SSH server did not open the connection to `target`.
fn forward_error(e: &russh::Error, description: &str, target: &Target) -> SshError {
    let reason = forward_reason(e, description);
    let at = format!("{}:{}", target.host, target.port);
    let often = "The database's host and port are as the SSH server sees them: often localhost.";
    if matches!(e, russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited)) || reason.to_lowercase().contains("prohibited") {
        return SshError::hinted(Kind::Forward, format!("The SSH server does not allow connections to {at} ({reason})."), "Port forwarding is off there (AllowTcpForwarding or PermitOpen in sshd_config).");
    }
    if reason.to_lowercase().contains("refused") || reason == "connect failed" {
        return SshError::hinted(Kind::Forward, format!("The SSH server reached {at}, but nothing accepts connections there ({reason})."), often);
    }
    SshError::hinted(Kind::Forward, format!("The SSH server could not connect to {at}: {reason}"), often)
}

/// One open channel to the database. Dropping it counts it out, and the last one out starts the idle clock.
pub(crate) struct TunnelStream {
    inner: russh::ChannelStream<client::Msg>,
    slot: Arc<Slot>,
    live: Arc<Live>,
}
impl Drop for TunnelStream {
    fn drop(&mut self) {
        if self.live.channels.fetch_sub(1, Ordering::SeqCst) != 1 || self.live.closed.load(Ordering::SeqCst) {
            return;
        }
        let epoch = self.live.epoch.load(Ordering::SeqCst);
        let (slot, live) = (self.slot.clone(), self.live.clone());
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(IDLE_CLOSE_MS.load(Ordering::Relaxed))).await;
            if live.channels.load(Ordering::SeqCst) == 0 && live.epoch.load(Ordering::SeqCst) == epoch && !live.closed.load(Ordering::SeqCst) {
                eprintln!("[db] SSH tunnel {} closed (idle {}s)", live.label, IDLE_CLOSE_MS.load(Ordering::Relaxed) / 1000);
                close_slot(&slot).await;
            }
        });
    }
}
impl AsyncRead for TunnelStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl AsyncWrite for TunnelStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// One connection to `target` through the tunnel `settings` name (a Test's scope, when it runs in one).
pub(crate) async fn open(settings: &Settings, target: &Target) -> Result<TunnelStream, SshError> {
    let scope = current_scope();
    let id = slot_id(settings, &scope, target);
    for attempt in 0..2 {
        let slot = {
            let mut slots = SLOTS.lock().unwrap();
            slots
                .entry(id.clone())
                .or_insert_with(|| Arc::new(Slot { id: id.clone(), scope: scope.clone(), fingerprint: settings.fingerprint.clone(), live: Default::default() }))
                .clone()
        };
        let live = match slot.live.get_or_try_init(|| async { open_session(settings, target).await.map(Arc::new) }).await {
            Ok(l) => l.clone(),
            Err(e) => {
                eprintln!("[db] SSH tunnel {} failed ({:?}): {}", route_label(settings, target), e.kind, e.message);
                close_slot(&slot).await;
                return Err(e);
            }
        };
        if live.closed.load(Ordering::SeqCst) || live.handles.last().is_none_or(|h| h.handle.is_closed()) {
            // The session died after it was looked up, before anything said so: log in again, once.
            close_slot(&slot).await;
            if attempt == 0 {
                continue;
            }
            return Err(SshError::new(Kind::Network, "The SSH tunnel was closed while it opened."));
        }
        live.channels.fetch_add(1, Ordering::SeqCst);
        live.epoch.fetch_add(1, Ordering::SeqCst);
        let hopped = live.handles.last().expect("a session has a hop");
        let handle = &hopped.handle;
        hopped.failure.lock().unwrap().clear();
        let opened = tokio::time::timeout(FORWARD_TIMEOUT, handle.channel_open_direct_tcpip(target.host.clone(), target.port as u32, "127.0.0.1", 0)).await;
        match opened {
            Ok(Ok(channel)) => return Ok(TunnelStream { inner: channel.into_stream(), slot, live }),
            Ok(Err(e)) => {
                live.channels.fetch_sub(1, Ordering::SeqCst);
                if handle.is_closed() && attempt == 0 {
                    close_slot(&slot).await;
                    continue;
                }
                let description = hopped.failure.lock().unwrap().clone();
                return Err(forward_error(&e, &description, target));
            }
            Err(_) => {
                live.channels.fetch_sub(1, Ordering::SeqCst);
                return Err(SshError::hinted(
                    Kind::Timeout,
                    format!("The SSH server did not reach {}:{} within {} s.", target.host, target.port, FORWARD_TIMEOUT.as_secs()),
                    "The database's host and port are as the SSH server sees it: often localhost. A firewall between the two may be dropping the connection.",
                ));
            }
        }
    }
    unreachable!("the second attempt returns")
}

/// The SSH servers the live session of a scope went through, bastion first.
pub(crate) fn hops_in_scope(scope: &str) -> Option<Vec<SshHop>> {
    let slots = SLOTS.lock().unwrap();
    slots.values().filter(|s| s.scope == scope).find_map(|s| s.live.get().filter(|l| !l.closed.load(Ordering::SeqCst) && !l.hops.is_empty()).map(|l| l.hops.clone()))
}

/// End every session opened under a scope: a Test's, once it has answered.
pub(crate) async fn close_scope(scope: &str) {
    let slots: Vec<Arc<Slot>> = SLOTS.lock().unwrap().values().filter(|s| s.scope == scope).cloned().collect();
    for s in slots {
        close_slot(&s).await;
    }
}

/// End the sessions of a saved connection's tunnel (Disconnect, edit, delete). A Test's scoped ones are left alone.
pub(crate) async fn close_settings(settings: &Settings) {
    let slots: Vec<Arc<Slot>> = SLOTS.lock().unwrap().values().filter(|s| s.scope.is_empty() && s.fingerprint == settings.fingerprint).cloned().collect();
    for s in slots {
        if let Some(live) = s.live.get() {
            eprintln!("[db] SSH tunnel {} closed (disconnected)", live.label);
        }
        close_slot(&s).await;
    }
}

/// The same, from code that is not async (a route running on a blocking thread): the close happens in the background.
pub(crate) fn close_settings_later(settings: Settings) {
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        rt.spawn(async move { close_settings(&settings).await });
    }
}

/// End every session, a Test's included: the driver they ran on has been removed.
pub(crate) fn close_all_later() {
    let slots: Vec<Arc<Slot>> = SLOTS.lock().unwrap().values().cloned().collect();
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        rt.spawn(async move {
            for s in slots {
                close_slot(&s).await;
            }
        });
    }
}

/// The tunnel's lines under a failed Test's Details: who logs in where, and how.
pub(crate) fn detail_lines(cfg: &Cfg) -> Vec<String> {
    let Some(s) = Settings::of(cfg) else { return vec![] };
    let user = if s.user.is_empty() {
        format!("{} (the user PPM runs as)", Some(local_user()).filter(|u| !u.is_empty()).unwrap_or_else(|| "?".into()))
    } else {
        s.user.clone()
    };
    let how = match s.auth {
        Auth::Password => "password".to_string(),
        Auth::Agent => "SSH agent".to_string(),
        Auth::KeyFile => format!("key file {}", if s.key_file.is_empty() { "(none)" } else { &s.key_file }),
    };
    let mut lines = vec![format!("SSH: {user}@{}:{} with {how}", s.host, s.port)];
    if !s.bastion.is_empty() {
        let shown = match config::parse_ssh_address(&s.bastion) {
            Ok((b_user, host, port)) => {
                let who = if !b_user.is_empty() { b_user } else if !s.user.is_empty() { s.user.clone() } else { local_user() };
                format!("{who}@{host}:{port}")
            }
            Err(_) => s.bastion.clone(),
        };
        lines.push(format!("Bastion: {shown}"));
    }
    lines
}

/// How many sessions are open.
#[allow(dead_code)]
pub(crate) fn open_count() -> usize {
    SLOTS.lock().unwrap().len()
}

// ---- the MySQL bridge ---------------------------------------------------------------------------------------------

/// A unix socket in a private directory that carries exactly one connection into the tunnel, for a driver that cannot be
/// handed a stream. The vendored mysql_async is told the socket is forwarded (`socket_forwarded`): it then treats it like TCP,
/// negotiating TLS when configured and never sending the password as is over it, because the SSH server's own last leg to
/// the database is plain TCP. Only the owner of this process can reach the socket (a 0700 directory, a 0600 socket) and the
/// peer's uid is checked again on accept: a connection from anyone else is dropped and the wait goes on. The first accepted
/// connection is the only one: the directory is removed at once and the listener closed (or after 30 s without a peer).
#[cfg(unix)]
pub(crate) async fn socket_bridge(settings: &Settings, target: &Target) -> Result<PathBuf, SshError> {
    // The login first, so its failure is reported as the tunnel's, not as a driver that found nothing at the socket.
    let stream = open(settings, target).await?;
    let made = |e: io::Error| SshError::new(Kind::Network, format!("Cannot make the tunnel's socket: {e}"));
    let dir = tempfile::Builder::new().prefix("ppm-ssh-").tempdir().map_err(made)?;
    let owner = std::fs::metadata(dir.path()).map_err(made)?.uid();
    let path = dir.path().join("db.sock");
    let listener = tokio::net::UnixListener::bind(&path).map_err(made)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(made)?;
    tokio::spawn(async move {
        let mut stream = stream;
        let accepted = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let (local, _) = listener.accept().await.ok()?;
                if local.peer_cred().is_ok_and(|c| c.uid() == owner) {
                    return Some(local);
                }
            }
        })
        .await;
        drop(listener);
        drop(dir);
        if let Ok(Some(mut local)) = accepted {
            let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
        }
    });
    Ok(path)
}

/// One-shot loopback TCP bridge for non-Unix hosts (Windows), where `mysql_async` cannot dial a
/// Unix domain socket. Binds `127.0.0.1:0`, accepts at most ONE connection within `accept_timeout`,
/// drops the listener immediately on accept (or timeout) so no second local process can connect,
/// and copies bidirectionally into the SSH tunnel stream.
#[cfg(any(not(unix), test))]
async fn spawn_one_shot_tcp_bridge<S>(mut stream: S, accept_timeout: Duration) -> io::Result<u16>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        let accepted = tokio::time::timeout(accept_timeout, listener.accept()).await;
        // Close the listener immediately so no second connection can ride the tunnel.
        drop(listener);
        if let Ok(Ok((mut local, _))) = accepted {
            let _ = local.set_nodelay(true);
            let _ = tokio::io::copy_bidirectional(&mut local, &mut stream).await;
        }
    });
    Ok(port)
}

#[cfg(not(unix))]
pub(crate) async fn tcp_bridge(settings: &Settings, target: &Target) -> Result<u16, SshError> {
    // Authenticate the SSH hop first so SSH errors report as tunnel errors, not driver errors.
    let stream = open(settings, target).await?;
    let made = |e: io::Error| {
        SshError::new(
            Kind::Network,
            format!("Cannot make the tunnel's loopback bridge: {e}"),
        )
    };
    spawn_one_shot_tcp_bridge(stream, Duration::from_secs(30))
        .await
        .map_err(made)
}

/// Tests only: how long an unused session stays open.
#[allow(dead_code)]
pub(crate) fn set_idle_close_ms(ms: u64) {
    IDLE_CLOSE_MS.store(ms, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> PublicKey {
        PublicKey::from_openssh("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl test").unwrap()
    }

    #[test]
    fn host_key_is_trusted_on_first_use_then_held() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ssh").join("known_hosts");
        assert!(matches!(check_host_key(&file, "Example.com", 2222, &key()).unwrap(), HostKeyCheck::Added(_)));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("[example.com]:2222 ssh-ed25519 AAAAC3"), "{text}");
        assert!(matches!(check_host_key(&file, "example.com", 2222, &key()).unwrap(), HostKeyCheck::Known(_)));
        let other = PublicKey::from_openssh("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGdBkg3mVhDTAqGeUGxgjOrG0/HZqQ/gb3hmKm2m1ZUY x").unwrap();
        match check_host_key(&file, "example.com", 2222, &other).unwrap() {
            HostKeyCheck::Changed { lines, recorded, .. } => {
                assert_eq!(lines, vec![1]);
                assert_eq!(recorded, vec![fingerprint_of(&key())]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn port_22_is_written_bare() {
        assert_eq!(known_host_name("Host.Example", 22), "host.example");
        assert_eq!(known_host_name("host", 2200), "[host]:2200");
    }

    #[tokio::test]
    async fn tcp_bridge_forwards_one_connection_and_refuses_second() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (bridge_stream, mut remote) = tokio::io::duplex(1024);
        let port = spawn_one_shot_tcp_bridge(bridge_stream, Duration::from_secs(5))
            .await
            .unwrap();

        let mut client = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        client.write_all(b"hello-tunnel").await.unwrap();
        let mut received = [0u8; 12];
        remote.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"hello-tunnel");

        // While the first connection is still open, the listener must already be closed.
        let second = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await;
        assert!(second.is_err(), "second connection must be refused after first accept");

        remote.write_all(b"reply-ok").await.unwrap();
        let mut reply = [0u8; 8];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"reply-ok");
    }

    #[tokio::test]
    async fn tcp_bridge_closes_listener_after_accept_timeout() {
        let (bridge_stream, _remote) = tokio::io::duplex(64);
        let port = spawn_one_shot_tcp_bridge(bridge_stream, Duration::from_millis(50))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        let late = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await;
        assert!(late.is_err(), "listener must close when no client connects before timeout");
    }
}
