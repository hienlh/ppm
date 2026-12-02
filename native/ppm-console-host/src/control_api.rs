//! The control pipe's narrow API (PROTOCOL.md section 5): one JSON line in, one JSON line out.
//! Any signed-in user may ask, so nothing here controls the machine or reveals a secret: `hello`
//! and `status` describe the service, `off` stops it, and `stage-ui` / `stage-core` hand it a
//! folder holding a package signed with a release key (`signed_package`), read as the user who
//! asked.

use crate::handshake::Path;
use serde::Deserialize;
use serde_json::json;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MIN_PROTOCOL: u32 = 1;
/// A request longer than this is not read to the end.
pub const MAX_REQUEST_BYTES: usize = 4096;

/// What `status` reports, gathered by the service at the moment of asking.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub core_version: String,
    pub ui_version: Option<String>,
    pub real: bool,
    /// Unix ms; test installs only.
    pub expires_at_ms: Option<u64>,
    pub run_ends_at_ms: Option<u64>,
    pub direct_listening: bool,
    /// `https://<name>:<port>` once Tailscale answered.
    pub direct_url: Option<String>,
    pub relay_enabled: bool,
    pub relay_pipe: String,
    pub session: Option<(Path, u64)>,
    pub locked_direct: bool,
    pub locked_relay: bool,
    /// The tunnel door's hostname and whether it has full rights, when one is set up.
    pub tunnel: Option<(String, bool)>,
    pub locked_tunnel: bool,
    /// Enrolled passkeys per door: direct, relay, tunnel. A count that grows unexpectedly is the
    /// sign of a passkey nobody meant to add; the list itself is the admin pipe's.
    pub passkeys: [usize; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageKind {
    Ui,
    Core,
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Reply(String),
    /// Reply, then stop the service.
    ReplyThenStop(String),
    /// Install the signed package in `dir`; the service answers once it has.
    Stage { kind: StageKind, dir: String },
}

#[derive(Deserialize)]
struct Request {
    cmd: String,
    #[serde(default)]
    dir: Option<String>,
}

/// A local folder by drive letter: `X:\...`. No network or device paths (`\\server\share`,
/// `\\?\`), which the service would otherwise reach as the user who asked.
pub fn valid_stage_dir(dir: &str) -> bool {
    let b = dir.as_bytes();
    dir.len() >= 3 && dir.len() <= 1024 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' && !dir.contains('\0') && !dir.contains("\\\\") && !dir.split('\\').any(|s| s == "..")
}

fn path_name(p: Path) -> &'static str {
    match p {
        Path::Direct => "direct",
        Path::Relay => "relay",
        Path::Tunnel => "tunnel",
    }
}

fn error(e: &str) -> Answer {
    Answer::Reply(json!({"ok": false, "error": e}).to_string())
}

/// Answers one request line. `facts` is only called for `hello` and `status`.
pub fn answer(line: &str, facts: impl FnOnce() -> Facts) -> Answer {
    let line = line.trim();
    // The plain word `off` from earlier clients still turns the service off.
    if line == "off" {
        return Answer::ReplyThenStop(json!({"ok": true}).to_string());
    }
    let req: Request = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(_) => return error("not a request"),
    };
    match req.cmd.as_str() {
        "off" => Answer::ReplyThenStop(json!({"ok": true}).to_string()),
        "hello" => {
            let f = facts();
            let mut v = json!({"ok": true, "coreVersion": f.core_version, "protocolVersion": PROTOCOL_VERSION, "minProtocol": MIN_PROTOCOL, "relay": f.relay_enabled});
            if let Some(ui) = f.ui_version {
                v["uiVersion"] = json!(ui);
            }
            Answer::Reply(v.to_string())
        }
        "status" => {
            let f = facts();
            let session = f.session.map(|(p, since)| json!({"path": path_name(p), "since": since}));
            let mut v = json!({
                "ok": true,
                "mode": if f.real { "real" } else { "test" },
                "direct": {"listening": f.direct_listening, "url": f.direct_url},
                "relay": {"enabled": f.relay_enabled, "pipe": f.relay_pipe},
                "session": session,
                "tunnel": f.tunnel.as_ref().map(|(host, full)| json!({"hostname": host, "rights": if *full { "full" } else { "user" }})),
                "lockout": {"direct": f.locked_direct, "relay": f.locked_relay, "tunnel": f.locked_tunnel},
                "passkeys": {"direct": f.passkeys[0], "relay": f.passkeys[1], "tunnel": f.passkeys[2]},
            });
            if let Some(e) = f.expires_at_ms {
                v["expiresAt"] = json!(e);
            }
            if let Some(r) = f.run_ends_at_ms {
                v["runEndsAt"] = json!(r);
            }
            Answer::Reply(v.to_string())
        }
        "stage-ui" | "stage-core" => {
            let kind = if req.cmd == "stage-ui" { StageKind::Ui } else { StageKind::Core };
            match req.dir {
                Some(dir) if valid_stage_dir(&dir) => Answer::Stage { kind, dir },
                _ => error("stage needs dir: a local folder like C:\\...\\package"),
            }
        }
        _ => error("unknown command"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn facts() -> Facts {
        Facts {
            core_version: "0.1.0".into(),
            ui_version: None,
            real: true,
            expires_at_ms: None,
            run_ends_at_ms: None,
            direct_listening: true,
            direct_url: Some("https://hien-pc.tail1234.ts.net:8444".into()),
            relay_enabled: true,
            relay_pipe: r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay".into(),
            session: Some((Path::Relay, 1_700_000_000_000)),
            locked_direct: false,
            locked_relay: true,
            tunnel: Some(("console.example.com".into(), false)),
            locked_tunnel: false,
            passkeys: [2, 1, 0],
        }
    }

    fn reply(a: Answer) -> Value {
        match a {
            Answer::Reply(s) => serde_json::from_str(&s).unwrap(),
            Answer::ReplyThenStop(s) => panic!("stopped: {s}"),
            Answer::Stage { .. } => panic!("staged"),
        }
    }

    #[test]
    fn hello_and_status_describe_the_service_without_secrets() {
        let h = reply(answer(r#"{"cmd":"hello"}"#, facts));
        assert_eq!(h, json!({"ok": true, "coreVersion": "0.1.0", "protocolVersion": 1, "minProtocol": 1, "relay": true}));
        let s = reply(answer("{\"cmd\":\"status\"}\n", facts));
        assert_eq!(s["mode"], "real");
        assert_eq!(s["direct"], json!({"listening": true, "url": "https://hien-pc.tail1234.ts.net:8444"}));
        assert_eq!(s["session"], json!({"path": "relay", "since": 1_700_000_000_000u64}));
        assert_eq!(s["lockout"], json!({"direct": false, "relay": true, "tunnel": false}));
        assert_eq!(s["tunnel"], json!({"hostname": "console.example.com", "rights": "user"}));
        assert_eq!(s["passkeys"], json!({"direct": 2, "relay": 1, "tunnel": 0}), "counts only, never ids or keys");
        assert!(s.get("expiresAt").is_none() && s.get("runEndsAt").is_none(), "a real install has neither");
        let mut test = facts();
        test.real = false;
        test.expires_at_ms = Some(5);
        test.run_ends_at_ms = Some(4);
        test.ui_version = Some("1.2.0".into());
        test.session = None;
        let s = reply(answer(r#"{"cmd":"status"}"#, || test.clone()));
        assert_eq!((s["mode"].as_str(), s["expiresAt"].as_u64(), s["runEndsAt"].as_u64()), (Some("test"), Some(5), Some(4)));
        assert!(s["session"].is_null());
        assert_eq!(reply(answer(r#"{"cmd":"hello"}"#, || test))["uiVersion"], "1.2.0");
    }

    #[test]
    fn stage_commands_name_a_local_folder_and_nothing_else() {
        assert_eq!(answer(r#"{"cmd":"stage-ui","dir":"C:\\Users\\me\\AppData\\Local\\ppm\\ui-1.2.0"}"#, || panic!("no facts")), Answer::Stage { kind: StageKind::Ui, dir: r"C:\Users\me\AppData\Local\ppm\ui-1.2.0".into() });
        assert!(matches!(answer(r#"{"cmd":"stage-core","dir":"D:\\pkg"}"#, || panic!("no facts")), Answer::Stage { kind: StageKind::Core, .. }));
        for bad in [r"\\server\share\pkg", r"\\?\C:\pkg", r"C:pkg", r"C:\a\..\b", "relative\\pkg", ""] {
            assert!(!valid_stage_dir(bad), "{bad}");
        }
    }

    #[test]
    fn off_stops_in_both_spellings_and_nothing_else_does() {
        for line in [r#"{"cmd":"off"}"#, "off", " off\n"] {
            assert_eq!(answer(line, || panic!("no facts needed")), Answer::ReplyThenStop(r#"{"ok":true}"#.into()));
        }
        for line in [r#"{"cmd":"stage-ui"}"#, r#"{"cmd":"stage-ui","dir":"\\\\server\\share\\p"}"#, r#"{"cmd":"stage-core","dir":"C:\\a\\..\\b"}"#, r#"{"cmd":"enroll-code"}"#, r#"{"cmd":"reopen"}"#, "{}", "garbage", ""] {
            let v = reply(answer(line, || panic!("no facts needed")));
            assert_eq!(v["ok"], false, "{line}");
        }
    }
}
