//! The admin door: issues enrollment codes, reopens a locked path, lists and removes passkeys
//! (`list-passkeys`, `remove-passkey`) and sets up or removes the tunnel door (`set-tunnel`,
//! `clear-tunnel`), nothing a normal user may ask for. Kept apart from
//! the control pipe (which every signed-in user may open to turn the service off) so that pipe's
//! narrow list stays narrow.
//!
//! Two locks, either one enough on its own:
//! - the DACL lets only SYSTEM and Administrators open it, and a non-elevated admin's token carries
//!   Administrators as deny-only, so Windows itself refuses everyone else;
//! - before answering, the service impersonates the client and requires both Administrators
//!   membership and an elevated token. If PPM could ask without a UAC prompt, so could anything
//!   else running as the user.
//!
//! Codes go back to the calling process only, never to a file and never to the log. Tunnel
//! credentials go to their protected file only, never to the log or the reply.

use super::pipes::{create_server_sized, wait_for_client, Direction};
use crate::expiry::unix_now_ms;
use crate::gatekeeper::Gatekeeper;
use super::tunnel_files::TunnelFiles;
use crate::handshake::{format_code, Path};
use crate::handshake_server::TunnelDoor;
use crate::tunnel_config::TunnelSettings;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, GetTokenInformation, RevertToSelf, TokenElevation,
    WinBuiltinAdministratorsSid, PSID, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Pipes::{ImpersonateNamedPipeClient, PeekNamedPipe};
use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

pub const ADMIN_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-admin";
pub const SDDL_ADMIN: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";
/// Room for `set-tunnel`, whose request carries cloudflared's credentials file.
const MAX_REQUEST: usize = 8192;
const HELP: &str = "commands: {\"cmd\":\"enroll-code\"|\"reopen\",\"path\":\"direct|relay|tunnel\"} (enroll-code relay also takes \"ppmOrigin\": PPM's https address, for the QR link), {\"cmd\":\"list-passkeys\"}, {\"cmd\":\"remove-passkey\",\"id\"}, {\"cmd\":\"set-tunnel\",\"hostname\",\"tunnelId\",\"ppmOrigins\",\"full\",\"credentials\"}, {\"cmd\":\"clear-tunnel\"}";

/// Whether the client of `pipe` is an administrator running elevated. Must be called after a read:
/// Windows lets a pipe server impersonate only once the client has written.
fn client_is_elevated_admin(pipe: &File) -> Result<bool, String> {
    unsafe {
        ImpersonateNamedPipeClient(HANDLE(pipe.as_raw_handle())).map_err(|e| format!("impersonate: {e}"))?;
        let mut token = HANDLE::default();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
        let _ = RevertToSelf();
        opened.map_err(|e| format!("client token: {e}"))?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let elevated = GetTokenInformation(token, TokenElevation, Some((&mut elevation as *mut TOKEN_ELEVATION).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok()
            && elevation.TokenIsElevated != 0;
        let mut sid = [0u8; 68];
        let mut sid_len = sid.len() as u32;
        let mut member = BOOL(0);
        let is_admin = CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(PSID(sid.as_mut_ptr().cast())), &mut sid_len).is_ok()
            && CheckTokenMembership(Some(token), PSID(sid.as_mut_ptr().cast()), &mut member).is_ok()
            && member.as_bool();
        let _ = CloseHandle(token);
        Ok(elevated && is_admin)
    }
}

/// Whether this process runs with an elevated token.
pub fn this_process_is_elevated() -> bool {
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, Some((&mut e as *mut TOKEN_ELEVATION).cast()), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

/// One request line within 2 s, or nothing.
fn read_request(pipe: &mut File) -> Option<String> {
    let until = Instant::now() + Duration::from_secs(2);
    let mut buf = Vec::new();
    while Instant::now() < until && buf.len() < MAX_REQUEST {
        let mut avail = 0u32;
        unsafe { PeekNamedPipe(HANDLE(pipe.as_raw_handle()), None, 0, None, Some(&mut avail), None) }.ok()?;
        if avail == 0 {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        let mut chunk = vec![0u8; (avail as usize).min(MAX_REQUEST - buf.len())];
        let n = pipe.read(&mut chunk).ok()?;
        buf.extend_from_slice(&chunk[..n]);
        if buf.contains(&b'\n') {
            break;
        }
    }
    let line = buf.split(|b| *b == b'\n').next()?;
    String::from_utf8(line.to_vec()).ok()
}

/// What one request gets back. `None` from the check means it could not be made: refused too.
pub fn answer(request: &str, caller_ok: Result<bool, String>, gate: &Gatekeeper, tunnel: Option<&TunnelFiles>, log: &dyn Fn(&str)) -> String {
    let refuse = |why: &str| serde_json::json!({"ok": false, "error": why}).to_string();
    let Some(v) = serde_json::from_str::<serde_json::Value>(request).ok() else { return refuse(HELP) };
    let cmd = v["cmd"].as_str().unwrap_or("").to_string();
    if !["enroll-code", "reopen", "list-passkeys", "remove-passkey", "set-tunnel", "clear-tunnel", "bind-ppm-owner", "clear-ppm-owner"].contains(&cmd.as_str()) {
        return refuse(HELP);
    }
    match caller_ok {
        Ok(true) => {}
        Ok(false) => {
            log("admin pipe: refused a caller that is not an elevated administrator");
            return refuse("only an elevated administrator may use the admin pipe");
        }
        Err(e) => {
            log(&format!("admin pipe: could not check the caller: {e}"));
            return refuse("could not check the caller");
        }
    }
    if cmd == "bind-ppm-owner" || cmd == "clear-ppm-owner" {
        let key = if cmd == "bind-ppm-owner" {
            let Some(key) = v["publicKey"].as_str() else { return refuse("publicKey is required") };
            if v["allPasskeys"] != true { return refuse("explicit allPasskeys consent is required") }
            Some(key)
        } else { None };
        return match gate.bind_ppm_owner(key) {
            Ok(()) => serde_json::json!({"ok": true, "ownerBound": key.is_some()}).to_string(),
            Err(e) => refuse(&e),
        };
    }
    if cmd == "set-tunnel" || cmd == "clear-tunnel" {
        let Some(files) = tunnel else { return refuse("the tunnel door cannot be set up in this mode") };
        return tunnel_command(&cmd, &v, files, gate, log);
    }
    // The list never carries a key; a removal ends the session that passkey opened.
    if cmd == "list-passkeys" {
        return serde_json::json!({"ok": true, "passkeys": gate.passkeys()}).to_string();
    }
    if cmd == "remove-passkey" {
        let Some(id) = v["id"].as_str() else { return refuse("remove-passkey needs id: the short id list-passkeys shows") };
        return match gate.remove_passkey(id, log) {
            Ok((removed, ended)) => serde_json::json!({"ok": true, "removed": removed, "endedSession": ended}).to_string(),
            Err(e) => refuse(&e),
        };
    }
    let path = match v["path"].as_str() {
        Some("direct") => Path::Direct,
        Some("relay") => Path::Relay,
        Some("tunnel") => Path::Tunnel,
        _ => return refuse(HELP),
    };
    if cmd == "reopen" {
        gate.reopen(path, log);
        return serde_json::json!({"ok": true, "path": path, "reopened": true}).to_string();
    }
    // Checked before anything is issued: a refused address leaves no live code behind.
    let ppm_origin = match (path, v["ppmOrigin"].as_str()) {
        (Path::Relay, Some(o)) => match crate::enroll_codes::ppm_link_origin(o) {
            Ok(o) => Some(o),
            Err(e) => return refuse(&format!("ppmOrigin: {e}")),
        },
        (_, Some(_)) => return refuse("ppmOrigin is only for relay codes"),
        _ => None,
    };
    let code = gate.issue_code(path, unix_now_ms());
    log(&format!("admin pipe: issued a {path:?} enrollment code"));
    let mut reply = serde_json::json!({"ok": true, "path": path, "code": format_code(&code.code), "expiresAt": code.expires_at_ms});
    if let Some(link) = gate.enroll_link(path, &code.code, ppm_origin.as_deref()) {
        reply["link"] = link.into();
    }
    reply.to_string()
}

/// `set-tunnel` and `clear-tunnel`, for an elevated administrator already checked.
fn tunnel_command(cmd: &str, v: &serde_json::Value, files: &TunnelFiles, gate: &Gatekeeper, log: &dyn Fn(&str)) -> String {
    let refuse = |why: &str| serde_json::json!({"ok": false, "error": why}).to_string();
    if cmd == "clear-tunnel" {
        let change = gate.set_tunnel(None, log);
        return match files.clear() {
            Ok(()) => {
                log(&format!("admin pipe: the tunnel door was removed (open session ended: {}, passkeys removed: {})", change.ended_session, change.removed_passkeys));
                serde_json::json!({"ok": true, "tunnel": null, "endedSession": change.ended_session, "removedPasskeys": change.removed_passkeys}).to_string()
            }
            Err(e) => refuse(&e),
        };
    }
    let settings: TunnelSettings = match serde_json::from_value(v.clone()) {
        Ok(s) => s,
        Err(_) => return refuse("set-tunnel needs hostname, tunnelId and ppmOrigins (full is optional)"),
    };
    let Some(credentials) = v["credentials"].as_str() else { return refuse("set-tunnel needs the credentials file's contents") };
    if let Err(e) = files.save(&settings, credentials.as_bytes()) {
        return refuse(&e);
    }
    let origin = settings.origin();
    let change = gate.set_tunnel(Some(TunnelDoor { rp_id: settings.hostname.clone(), origin, full: settings.full, ppm_origins: settings.ppm_origins.clone() }), log);
    let rights = if settings.full { "full rights" } else { "the signed-in user's rights" };
    log(&format!("admin pipe: the tunnel door is now {} with {rights} (open session ended: {}, passkeys removed: {})", settings.hostname, change.ended_session, change.removed_passkeys));
    serde_json::json!({"ok": true, "hostname": settings.hostname, "full": settings.full, "endedSession": change.ended_session, "removedPasskeys": change.removed_passkeys}).to_string()
}

fn handle(mut pipe: File, gate: &Gatekeeper, tunnel: Option<&TunnelFiles>, log: &dyn Fn(&str)) {
    let Some(request) = read_request(&mut pipe) else { return };
    let caller = client_is_elevated_admin(&pipe);
    let reply = answer(&request, caller, gate, tunnel, log);
    let _ = pipe.write_all(format!("{reply}\n").as_bytes());
    let _ = pipe.flush();
}

/// Serve the admin pipe until the process ends. A name already taken means someone else holds it:
/// never serve under it.
pub fn serve(name: &str, sddl: &str, gate: Arc<Gatekeeper>, tunnel: Option<Arc<TunnelFiles>>, log: Arc<dyn Fn(&str) + Send + Sync>) {
    let mut first = true;
    loop {
        let pipe = match create_server_sized(name, sddl, Direction::Duplex, first, 4, 4096) {
            Ok(p) => p,
            Err(e) if first => {
                log(&format!("admin pipe: {e}; enrollment codes can only come from the installer"));
                return;
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        first = false;
        if wait_for_client(&pipe).is_err() {
            continue;
        }
        let (gate, log, tunnel) = (gate.clone(), log.clone(), tunnel.clone());
        std::thread::spawn(move || handle(pipe, &gate, tunnel.as_deref(), &*log));
    }
}

/// Client side, for `ppm-console-host.exe enroll-code|reopen <direct|relay|tunnel>` in an elevated shell.
pub fn request(name: &str, cmd: &str, path: &str) -> Result<String, String> {
    request_json(name, &serde_json::json!({"cmd": cmd, "path": path}))
}

/// Client side: one request line, one reply line.
pub fn request_json(name: &str, req: &serde_json::Value) -> Result<String, String> {
    let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(name).map_err(|e| format!("open the admin pipe (elevated shell? service running?): {e}"))?;
    pipe.write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    let mut buf = [0u8; 512];
    while !reply.contains('\n') {
        let n = pipe.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        reply.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    Ok(reply.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique(name: &str) -> String {
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        format!(r"\\.\pipe\ppm-console-host-test-{name}-{hex}")
    }

    fn gate() -> Arc<Gatekeeper> {
        gate_with(Default::default())
    }

    fn gate_with(credentials: crate::credential_store::CredentialStore) -> Arc<Gatekeeper> {
        use crate::handshake_server::ServiceIdentity;
        let identity = ServiceIdentity {
            static_key: p256::ecdsa::SigningKey::from_slice(&[9u8; 32]).unwrap(),
            direct_rp_id: "r".into(),
            direct_origin: "https://r".into(),
            machine_name: "T".into(),
            core_version: "0".into(),
            relay_enabled: true,
            allow_localhost_relay: false,
            tunnel: None,
        };
        Arc::new(Gatekeeper::new(identity, credentials, Default::default(), None, Box::new(|b: &mut [u8]| getrandom::getrandom(b).unwrap())))
    }

    fn elevated() -> bool {
        std::fs::read_dir(r"C:\Windows\System32\config\systemprofile").is_ok()
    }

    #[test]
    fn windows_itself_keeps_a_normal_user_out_of_the_admin_pipe() {
        if elevated() {
            return;
        }
        let name = unique("admin-dacl");
        let _server = create_server_sized(&name, SDDL_ADMIN, Direction::Duplex, true, 4, 4096).unwrap();
        let open = std::fs::OpenOptions::new().read(true).write(true).open(&name);
        assert_eq!(open.err().and_then(|e| e.raw_os_error()), Some(5), "access denied for a non-elevated user");
    }

    #[test]
    fn the_impersonation_check_refuses_a_normal_user_even_past_the_dacl() {
        if elevated() {
            return;
        }
        // An open DACL, so only the second lock stands between this test's user and a code.
        let name = unique("admin-open");
        let first = create_server_sized(&name, "D:P(A;;GA;;;WD)", Direction::Duplex, true, 4, 4096).unwrap();
        let g = gate();
        let g2 = g.clone();
        std::thread::spawn(move || {
            wait_for_client(&first).unwrap();
            handle(first, &g2, None, &|_| {});
        });
        std::thread::sleep(Duration::from_millis(100));
        let reply: serde_json::Value = serde_json::from_str(&request(&name, "enroll-code", "relay").unwrap()).unwrap();
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(reply.get("code").is_none());
    }

    #[test]
    fn a_relay_code_comes_with_a_link_to_the_ppm_address_given() {
        let g = gate();
        // No address and no relay passkey yet: a code, no link.
        let bare: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"enroll-code","path":"relay"}"#, Ok(true), &g, None, &|_| {})).unwrap();
        assert_eq!(bare["ok"], true);
        assert!(bare.get("link").is_none(), "{bare}");
        let with: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"enroll-code","path":"relay","ppmOrigin":"https://pc.example.com/"}"#, Ok(true), &g, None, &|_| {})).unwrap();
        let code: String = with["code"].as_str().unwrap().chars().filter(|c| *c != '-').collect();
        assert_eq!(with["link"].as_str(), Some(format!("https://pc.example.com/?consoleHostEnrol=relay#code={code}").as_str()));
        // A quick tunnel or plain HTTP is refused before any code exists.
        for bad in [r#"{"cmd":"enroll-code","path":"relay","ppmOrigin":"https://x.trycloudflare.com"}"#, r#"{"cmd":"enroll-code","path":"relay","ppmOrigin":"http://pc.example.com"}"#, r#"{"cmd":"enroll-code","path":"direct","ppmOrigin":"https://pc.example.com"}"#] {
            let r: serde_json::Value = serde_json::from_str(&answer(bad, Ok(true), &g, None, &|_| {})).unwrap();
            assert_eq!(r["ok"], false, "{bad}");
            assert!(r.get("code").is_none());
        }
        // The direct page is the service's own: its link needs no address.
        let direct: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"enroll-code","path":"direct"}"#, Ok(true), &g, None, &|_| {})).unwrap();
        assert!(direct["link"].as_str().is_none_or(|l| l.starts_with("https://r/#code=")), "{direct}");
    }

    #[test]
    fn answers_issue_codes_only_for_an_elevated_admin_and_only_for_the_one_command() {
        let g = gate();
        let ok: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"enroll-code","path":"relay"}"#, Ok(true), &g, None, &|_| {})).unwrap();
        assert_eq!((ok["ok"].as_bool(), ok["path"].as_str()), (Some(true), Some("relay")));
        assert_eq!(ok["code"].as_str().unwrap().len(), 14, "XXXX-XXXX-XXXX");
        let no: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"enroll-code","path":"relay"}"#, Ok(false), &g, None, &|_| {})).unwrap();
        assert_eq!(no["ok"], false);
        let broken: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"enroll-code","path":"relay"}"#, Err("x".into()), &g, None, &|_| {})).unwrap();
        assert_eq!(broken["ok"], false);
        let other: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"off","path":"relay"}"#, Ok(true), &g, None, &|_| {})).unwrap();
        assert_eq!(other["ok"], false);
        let reopen: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"reopen","path":"direct"}"#, Ok(true), &g, None, &|_| {})).unwrap();
        assert_eq!(reopen["reopened"], true);
        let reopen_no: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"reopen","path":"direct"}"#, Ok(false), &g, None, &|_| {})).unwrap();
        assert_eq!(reopen_no["ok"], false, "reopening needs an elevated administrator too");
    }

    /// The list shows each passkey's door, short id, name and dates, never its key or its whole id;
    /// both commands are an elevated administrator's only.
    #[test]
    fn passkeys_are_listed_without_keys_and_removed_only_by_an_elevated_admin() {
        use crate::webauthn_verify::Credential;
        let cred = |id: &str, path, at| Credential {
            id: id.into(),
            path,
            rp_id: "pc.example.com".into(),
            origin: "https://pc.example.com".into(),
            alg: -7,
            public_key: "PUBLICKEYBYTES".into(),
            sign_count: 3, backup_eligible: None,
            enrolled_at: at,
            name: Some("Test phone".into()),
            last_used_at: Some(at + 5),
        };
        let store = crate::credential_store::CredentialStore { credentials: vec![cred("abcdefgh-relay-one", Path::Relay, 200), cred("zyxwvuts-direct-one", Path::Direct, 100)], ..Default::default() };
        let g = gate_with(store);
        let ask = |req: &str, ok: bool| -> serde_json::Value { serde_json::from_str(&answer(req, Ok(ok), &g, None, &|_| {})).unwrap() };

        let text = answer(r#"{"cmd":"list-passkeys"}"#, Ok(true), &g, None, &|_| {});
        assert!(!text.contains("PUBLICKEYBYTES") && !text.contains("abcdefgh-relay-one"), "no key, no whole id: {text}");
        let list = ask(r#"{"cmd":"list-passkeys"}"#, true);
        assert_eq!(list["passkeys"].as_array().unwrap().len(), 2);
        assert_eq!(list["passkeys"][0], serde_json::json!({"path": "direct", "id": "zyxwvuts", "name": "Test phone", "enrolledAt": 100, "lastUsedAt": 105, "origin": "https://pc.example.com"}), "oldest first");
        assert_eq!(ask(r#"{"cmd":"list-passkeys"}"#, false)["ok"], false, "a normal user sees no list");

        assert_eq!(ask(r#"{"cmd":"remove-passkey","id":"abcdefgh"}"#, false)["ok"], false, "a normal user removes nothing");
        assert_eq!(ask(r#"{"cmd":"remove-passkey","id":"abc"}"#, true)["ok"], false, "too short to be sure which one");
        assert_eq!(ask(r#"{"cmd":"remove-passkey","id":"nomatch1"}"#, true)["ok"], false);
        assert_eq!(ask(r#"{"cmd":"remove-passkey"}"#, true)["ok"], false);
        assert_eq!(g.passkeys().len(), 2, "nothing removed so far");
        let removed = ask(r#"{"cmd":"remove-passkey","id":"abcdefgh"}"#, true);
        assert_eq!((removed["ok"].as_bool(), removed["removed"]["path"].as_str(), removed["endedSession"].as_bool()), (Some(true), Some("relay"), Some(false)));
        assert_eq!(g.passkeys().iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["zyxwvuts"]);
        assert_eq!(ask(r#"{"cmd":"remove-passkey","id":"abcdefgh"}"#, true)["ok"], false, "gone");
    }

    #[test]
    fn set_tunnel_saves_the_door_and_never_echoes_the_credentials() {
        let g = gate();
        let mut n = [0u8; 8];
        getrandom::getrandom(&mut n).unwrap();
        let hex: String = n.iter().map(|b| format!("{b:02x}")).collect();
        let product = std::env::temp_dir().join(format!("ppm-console-host-admin-tunnel-{hex}"));
        std::fs::create_dir_all(&product).unwrap();
        let files = TunnelFiles { dir: product.join("tunnel"), product_dir: product.clone(), hardened: false };
        let secret = "s".repeat(44);
        let creds = format!(r#"{{"AccountTag":"acct","TunnelSecret":"{secret}","TunnelID":"0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b"}}"#);
        let req = serde_json::json!({"cmd":"set-tunnel","hostname":"console.example.com","tunnelId":"0f2b6a8e-3c4d-4e5f-8a9b-0c1d2e3f4a5b","ppmOrigins":["https://ppm.example.com"],"credentials":creds}).to_string();
        let logged = std::sync::Mutex::new(String::new());
        let log = |l: &str| logged.lock().unwrap().push_str(l);
        let no = answer(&req, Ok(false), &g, Some(&files), &log);
        assert!(no.contains("\"ok\":false") && !files.dir.exists(), "{no}");
        let reply = answer(&req, Ok(true), &g, Some(&files), &log);
        let r: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!((r["ok"].as_bool(), r["hostname"].as_str(), r["full"].as_bool()), (Some(true), Some("console.example.com"), Some(false)));
        assert!(!reply.contains(&secret) && !logged.lock().unwrap().contains(&secret), "the secret stays in its file");
        assert!(logged.lock().unwrap().contains("signed-in user's rights"));
        assert_eq!(files.load().unwrap().unwrap().hostname, "console.example.com");
        let cleared: serde_json::Value = serde_json::from_str(&answer(r#"{"cmd":"clear-tunnel"}"#, Ok(true), &g, Some(&files), &log)).unwrap();
        assert_eq!(cleared["ok"], true);
        assert!(!files.dir.exists());
        let _ = std::fs::remove_dir_all(&product);
    }
}
