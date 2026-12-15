//! `ppm-console-host.exe dev`: the whole protocol on a developer's PC, as a normal user, for
//! the viewer's and PPM's end-to-end tests. Nothing here is installed or privileged:
//! - the direct port listens on loopback only, plain HTTP on `localhost` by default (a secure
//!   context, so WebAuthn and WebCrypto work) or TLS with `--cert`/`--key`;
//! - the relay pipe has a test name a normal user may create, and checks the client is the same user;
//! - the screen is a test pattern or the developer's own desktop, and input is printed as JSON,
//!   never injected.
//! One JSON line per event on stdout (`ready`, `code`, `input`, `sas`, `log`); commands on stdin:
//! `surface <kind>`, `code <direct|relay>`, `quit`.

use super::capture::capture_gdi;
use super::relay_pipe::{self, ClientCheck, RelayPipeConfig, SDDL_DEV_RELAY};
use super::ws_link::{TimedStream, WsLink};
use crate::credential_store::{load_or_create_static_key, CredentialStore};
use crate::dev_screen::{test_pattern, DevScreen, FrameSource};
use crate::expiry::unix_now_ms;
use crate::gatekeeper::{Gatekeeper, StateFiles};
use crate::handshake::{format_code, Path};
use crate::handshake_server::ServiceIdentity;
use crate::http;
use crate::path_lockout::Lockouts;
use crate::session_loop;
use crate::surface::SurfaceKind;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::{BufRead, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const DEV_PIPE: &str = r"\\.\pipe\ppm-console-host-relay-dev";

struct Options {
    port: u16,
    state: PathBuf,
    ui: Option<PathBuf>,
    pipe: String,
    tls: Option<(PathBuf, PathBuf)>,
    desktop: bool,
    surface: SurfaceKind,
    /// False: JPEG only, for a viewer that does not decode H.264 yet.
    h264: bool,
    owner_public_key: Option<String>,
    control_pipe: Option<String>,
}

fn surface_named(s: &str) -> Option<SurfaceKind> {
    Some(match s {
        "desktop" => SurfaceKind::None,
        "login" => SurfaceKind::Login,
        "lock" => SurfaceKind::Lock,
        "uac" => SurfaceKind::Uac,
        "elevated" => SurfaceKind::Elevated,
        "secure" => SurfaceKind::Secure,
        "unknown" => SurfaceKind::Unknown,
        _ => return None,
    })
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options { port: 9444, state: PathBuf::new(), ui: None, pipe: DEV_PIPE.into(), tls: None, desktop: false, surface: SurfaceKind::None, h264: true, owner_public_key: None, control_pipe: None };
    let (mut cert, mut key) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--port" => o.port = val()?.parse().map_err(|_| "--port must be a number")?,
            "--state" => o.state = PathBuf::from(val()?),
            "--ui" => o.ui = Some(PathBuf::from(val()?)),
            "--pipe" => o.pipe = val()?,
            "--owner-public-key" => o.owner_public_key = Some(val()?),
            "--control-pipe" => o.control_pipe = Some(val()?),
            "--cert" => cert = Some(PathBuf::from(val()?)),
            "--key" => key = Some(PathBuf::from(val()?)),
            "--screen" => o.desktop = match val()?.as_str() { "desktop" => true, "synthetic" => false, other => return Err(format!("--screen {other}")) },
            "--surface" => o.surface = surface_named(&val()?).ok_or("unknown --surface")?,
            "--codec" => o.h264 = match val()?.as_str() { "h264" => true, "jpeg" => false, other => return Err(format!("--codec {other}")) },
            other => return Err(format!("unknown option {other}")),
        }
    }
    if o.state.as_os_str().is_empty() {
        return Err("--state <empty folder for test passkeys and keys> is required".into());
    }
    if o.pipe.to_ascii_lowercase().contains("protectedprefix") || o.control_pipe.as_ref().is_some_and(|p| p.to_ascii_lowercase().contains("protectedprefix")) {
        return Err("the developer mode cannot use a ProtectedPrefix pipe name".into());
    }
    o.tls = match (cert, key) {
        (Some(c), Some(k)) => Some((c, k)),
        (None, None) => None,
        _ => return Err("--cert and --key go together".into()),
    };
    Ok(o)
}

fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn desktop_frames() -> FrameSource {
    Box::new(|_, _| {
        let f = capture_gdi(None).ok()?;
        Some((f.bgra, f.width, f.height))
    })
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

/// A file of the viewer package for `url_path`, refusing anything that could leave the folder.
fn ui_file(ui: &std::path::Path, url_path: &str) -> Option<(Vec<u8>, &'static str)> {
    let rel = url_path.split('?').next()?.trim_start_matches('/');
    let rel = match rel {
        "" => "index.html",
        "embed" => "embed.html",
        r => r,
    };
    if rel.split('/').any(|seg| seg.is_empty() || seg == ".." || seg == "." || seg.contains('\\') || seg.contains(':')) {
        return None;
    }
    let file = ui.join(rel);
    let found = std::fs::read(&file).ok().or_else(|| (rel == "embed.html").then(|| std::fs::read(ui.join("index.html")).ok()).flatten())?;
    Some((found, content_type(rel)))
}

fn handle<S: TimedStream>(mut s: S, opts: &Options, origin: &str, gate: &Gatekeeper, screen: &DevScreen) {
    let Ok(head) = http::read_head(&mut s) else { return };
    if head.method == "GET" && head.path == "/ws" && head.is_websocket_upgrade() {
        if !http::origin_allowed(&head, origin) {
            return reply(&mut s, "403 Forbidden", "text/plain", b"origin");
        }
        let accept = tungstenite::handshake::derive_accept_key(head.header("sec-websocket-key").unwrap_or("").as_bytes());
        if s.write_all(&http::switching_protocols(&accept)).and_then(|_| s.flush()).is_err() {
            return;
        }
        let mut link = WsLink::new(s);
        let clock = unix_now_ms;
        let log = |l: &str| emit(&format!(r#"{{"event":"log","line":{}}}"#, serde_json::to_string(l).unwrap_or_default()));
        if let Some(grant) = gate.admit(&mut link, Path::Direct, Some("dev-node"), &clock, &log) {
            let reason = session_loop::run(&mut link, grant, gate, screen, &clock, &|| false, &log);
            log(&format!("direct session ended: {reason:?}"));
        }
        link.close();
        return;
    }
    match (head.method.as_str(), opts.ui.as_deref().and_then(|ui| ui_file(ui, &head.path))) {
        ("GET", Some((body, ctype))) => reply(&mut s, "200 OK", ctype, &body),
        _ => reply(&mut s, "404 Not Found", "text/plain", b"not found"),
    }
}

fn reply(s: &mut impl Write, status: &str, ctype: &str, body: &[u8]) {
    let _ = s.write_all(&http::response(status, ctype, body));
    let _ = s.flush();
}

fn tls_config(cert: &std::path::Path, key: &std::path::Path) -> Result<Arc<ServerConfig>, String> {
    let certs = CertificateDer::pem_file_iter(cert).map_err(|e| format!("{}: {e:?}", cert.display()))?.collect::<Result<Vec<_>, _>>().map_err(|e| format!("{e:?}"))?;
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e:?}", key.display()))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| e.to_string())?.with_no_client_auth().with_single_cert(certs, key).map_err(|e| e.to_string())?;
    Ok(Arc::new(config))
}

pub fn run(args: &[String]) -> i32 {
    // An elevated developer mode could be pointed at the installed state folder and write a
    // localhost passkey into it; it is a normal user's tool only.
    if super::admin_pipe::this_process_is_elevated() {
        eprintln!("dev: refusing to run elevated; start it from a normal shell");
        return 2;
    }
    let opts = match parse(args) {
        Ok(o) => Arc::new(o),
        Err(e) => {
            eprintln!("dev: {e}\nusage: dev --state <dir> [--port 9444] [--ui <dir>] [--pipe <name>] [--cert <pem> --key <pem>] [--screen synthetic|desktop] [--surface desktop|login|lock|uac|elevated|secure] [--codec h264|jpeg]");
            return 2;
        }
    };
    let tls = match &opts.tls {
        Some((c, k)) => match tls_config(c, k) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("dev: TLS: {e}");
                return 2;
            }
        },
        None => None,
    };
    let origin = format!("{}://localhost:{}", if tls.is_some() { "https" } else { "http" }, opts.port);
    let files = StateFiles { credentials: opts.state.join("credentials.json"), lockouts: opts.state.join("lockout.json") };
    let built = (|| {
        let credentials = CredentialStore::load(&files.credentials)?;
        let static_key = load_or_create_static_key(&opts.state.join("service-static.key"), |b| getrandom::getrandom(b).expect("system randomness"))?;
        Ok::<_, String>((credentials, static_key))
    })();
    let (credentials, static_key) = match built {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dev: state: {e}");
            return 2;
        }
    };
    let lockouts = Lockouts::load(&files.lockouts);
    let identity = ServiceIdentity { static_key, direct_rp_id: "localhost".into(), direct_origin: origin.clone(), machine_name: "DEV".into(), core_version: env!("CARGO_PKG_VERSION").into(), relay_enabled: true, allow_localhost_relay: true, tunnel: None };
    let gate = Arc::new(Gatekeeper::new(identity, credentials, lockouts, Some(files), Box::new(|b: &mut [u8]| getrandom::getrandom(b).expect("system randomness"))));
    if let Some(key) = &opts.owner_public_key {
        if gate.bind_ppm_owner(Some(key)).is_err() { eprintln!("dev: owner binding failed"); return 2; }
    }
    if let Some(name) = opts.control_pipe.clone() {
        // Synthetic dev service only; production always uses the protected service pipe.
        let first = match super::pipes::bind_control(&name, SDDL_DEV_RELAY) {
            Ok(p) => p, Err(e) => { eprintln!("dev: control: {e}"); return 2; }
        };
        let g = gate.clone();
        std::thread::spawn(move || super::pipes::serve_control(first, &name, SDDL_DEV_RELAY,
            crate::lifecycle::StopSignal::new(), Arc::new(move |line| crate::control_api::Answer::Reply(
                g.owner_control(line, unix_now_ms()).unwrap_or_else(|| r#"{"ok":false,"error":"unknown command"}"#.into()))),
            Arc::new(|_, _, _| r#"{"ok":false}"#.into()), |_| {}));
    }
    let source = if opts.desktop { desktop_frames() } else { Box::new(test_pattern) as FrameSource };
    let open_h264 = opts.h264.then(super::h264_mft::opener);
    let screen = Arc::new(DevScreen::new(opts.surface, source, Box::new(|l: &str| emit(l)), open_h264));
    let listener = match TcpListener::bind(("127.0.0.1", opts.port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("dev: bind 127.0.0.1:{}: {e}", opts.port);
            return 2;
        }
    };
    let relay_cfg = RelayPipeConfig { name: opts.pipe.clone(), sddl: SDDL_DEV_RELAY.into(), check: ClientCheck::SameUserAsService };
    let (g, sc) = (gate.clone(), screen.clone());
    std::thread::spawn(move || {
        relay_pipe::serve(relay_cfg, g, sc, Arc::new(unix_now_ms), Arc::new(|| false), Arc::new(|l: &str| emit(&format!(r#"{{"event":"log","line":{}}}"#, serde_json::to_string(l).unwrap_or_default()))))
    });
    let now = unix_now_ms();
    let (direct, relay) = (gate.issue_code(Path::Direct, now), gate.issue_code(Path::Relay, now));
    emit(&serde_json::json!({
        "event": "ready", "origin": origin, "rpId": "localhost", "port": opts.port, "pipe": opts.pipe,
        "directCode": format_code(&direct.code), "relayCode": format_code(&relay.code), "codeExpiresAt": direct.expires_at_ms,
    }).to_string());
    let (g, sc) = (gate.clone(), screen.clone());
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let mut words = line.split_whitespace();
            match (words.next(), words.next()) {
                (Some("surface"), Some(k)) => match surface_named(k) {
                    Some(kind) => sc.set_surface(kind),
                    None => emit(r#"{"event":"error","line":"unknown surface"}"#),
                },
                (Some("code"), Some(p @ ("direct" | "relay"))) => {
                    let path = if p == "direct" { Path::Direct } else { Path::Relay };
                    let c = g.issue_code(path, unix_now_ms());
                    emit(&serde_json::json!({"event": "code", "path": p, "code": format_code(&c.code), "expiresAt": c.expires_at_ms}).to_string());
                }
                (Some("quit"), _) => std::process::exit(0),
                _ => emit(r#"{"event":"error","line":"commands: surface <kind> | code <direct|relay> | quit"}"#),
            }
        }
        // stdin closed: the test that started us is gone.
        std::process::exit(0);
    });
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (opts, origin, gate, screen, tls) = (opts.clone(), origin.clone(), gate.clone(), screen.clone(), tls.clone());
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            match tls {
                Some(t) => {
                    let Ok(conn) = ServerConnection::new(t) else { return };
                    handle(StreamOwned::new(conn, stream), &opts, &origin, &gate, &screen);
                }
                None => handle::<TcpStream>(stream, &opts, &origin, &gate, &screen),
            }
        });
    }
    0
}
