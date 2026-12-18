//! What PPM tells its own UI about the Console Host (`console-host-status.ts`): the service's `hello`
//! and `status` answers on the control pipe, reduced to the fields PPM shows. Nothing from those
//! answers is passed on as-is: each field is type-checked, strings are length-capped and the address
//! must look like the service's own HTTPS origin.
//!
//! A service that was switched off stops, so its pipe disappears: from here "off" and "not installed"
//! look the same, and both send Remote Desktop down the old path.
use super::console_host_pipe::{control_request, ControlResult, Pipes, CONTROL_TIMEOUT};
use serde_json::{json, Map, Value};
use std::time::Duration;

type Obj = Map<String, Value>;

/// A non-empty string of at most `max` UTF-16 units (`str`).
fn text(v: Option<&Value>, max: usize) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty() && s.encode_utf16().count() <= max)
}

fn flag(v: Option<&Value>) -> Option<bool> {
    v.and_then(Value::as_bool)
}

/// `Number.isSafeInteger(v) && v >= 0`.
fn whole(v: Option<&Value>) -> Option<u64> {
    let n = v?.as_f64()?;
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as u64)
}

fn object(v: Option<&Value>) -> Option<&Obj> {
    v.and_then(Value::as_object)
}

/// Only `https://<host>:<port>` with no path, so the UI never frames something else (`safeDirectOrigin`).
pub(crate) fn safe_direct_origin(v: Option<&Value>) -> Option<String> {
    let s = text(v, 300)?;
    let u = url::Url::parse(s).ok()?;
    let bare = u.scheme() == "https"
        && u.username().is_empty()
        && u.password().is_none()
        && matches!(u.path(), "/" | "")
        && u.query().is_none_or(str::is_empty)
        && u.fragment().is_none_or(str::is_empty)
        && u.host_str().is_some();
    bare.then(|| u.origin().ascii_serialization())
}

/// A DNS name only (letters, digits, dots, hyphens), so it can be shown and linked safely (`safeHostname`).
pub(crate) fn safe_hostname(v: Option<&Value>) -> Option<String> {
    let s = text(v, 253)?.to_lowercase();
    let labels: Vec<&str> = s.split('.').collect();
    let (tld, rest) = labels.split_last()?;
    if rest.is_empty() || !(2..=63).contains(&tld.len()) || !tld.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    rest.iter().all(|l| label_ok(l)).then_some(s)
}

/// Turns the two answers into what the UI shows (`reduceStatus`).
pub(crate) fn reduce_status(hello: &Obj, status: &Obj) -> Value {
    let direct = object(status.get("direct"));
    let relay = object(status.get("relay"));
    let session = object(status.get("session"));
    let lockout = object(status.get("lockout"));
    let tunnel = object(status.get("tunnel"));
    let mut out = json!({ "supported": true, "service": "on" });
    let o = out.as_object_mut().expect("object");
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            o.insert(k.to_owned(), v);
        }
    };
    put("coreVersion", text(hello.get("coreVersion"), 64).map(Value::from));
    put("uiVersion", text(hello.get("uiVersion"), 64).map(Value::from));
    put("protocolVersion", whole(hello.get("protocolVersion")).map(Value::from));
    put(
        "relayEnabled",
        flag(relay.and_then(|r| r.get("enabled"))).or_else(|| flag(hello.get("relay"))).map(Value::from),
    );
    put("directOrigin", safe_direct_origin(direct.and_then(|d| d.get("url"))).map(Value::from));
    put("directListening", flag(direct.and_then(|d| d.get("listening"))).map(Value::from));
    put(
        "mode",
        status.get("mode").and_then(Value::as_str).filter(|m| matches!(*m, "test" | "real")).map(Value::from),
    );
    put("expiresAt", whole(status.get("expiresAt")).map(Value::from));
    let session_path = session.and_then(|s| s.get("path")).and_then(Value::as_str).filter(|p| matches!(*p, "direct" | "relay"));
    let session_since = whole(session.and_then(|s| s.get("since")));
    put("session", session_path.zip(session_since).map(|(path, since)| json!({ "path": path, "since": since })));
    let tunnel_host = safe_hostname(tunnel.and_then(|t| t.get("hostname")));
    let tunnel_rights = tunnel.and_then(|t| t.get("rights")).and_then(Value::as_str).filter(|r| matches!(*r, "user" | "full"));
    put("tunnel", tunnel_host.zip(tunnel_rights).map(|(hostname, rights)| json!({ "hostname": hostname, "rights": rights })));
    // Absent from a service older than the admin-unlock setting: the UI reads that as "passkey only".
    put("adminUnlock", super::console_host_admin_unlock::state_from(status.get("adminUnlock")));
    // A service that caps its relay says so; an older one's relay had full rights.
    put("relayRights", relay.and_then(|r| r.get("rights")).and_then(Value::as_str).filter(|r| *r == "user").map(Value::from));
    let lock_direct = flag(lockout.and_then(|l| l.get("direct")));
    let lock_relay = flag(lockout.and_then(|l| l.get("relay")));
    let lock_tunnel = flag(lockout.and_then(|l| l.get("tunnel")));
    put(
        "lockout",
        lock_direct.zip(lock_relay).map(|(direct, relay)| {
            let mut l = json!({ "direct": direct, "relay": relay });
            if let Some(t) = lock_tunnel {
                l["tunnel"] = Value::from(t);
            }
            l
        }),
    );
    out
}

/// `{ok:false, error}` from the service: its words are not shown, only that it refused.
fn refused(a: &Obj) -> bool {
    a.get("ok") != Some(&Value::Bool(true))
}

fn error(message: String) -> Value {
    json!({ "supported": true, "service": "error", "error": message })
}

/// Why a request failed, in words that never repeat what the service (or an impostor) sent.
fn failure_words(r: &ControlResult) -> String {
    match r {
        ControlResult::NotTheService(why) => format!("refused to use the pipe: {why}"),
        other => format!("the service did not answer ({})", other.reason()),
    }
}

/// `getConsoleHostStatus`: the service's status as the UI shows it, without the opening counters.
pub(crate) async fn get_status(pipes: &Pipes, timeout: Duration) -> Value {
    if !pipes.supported {
        return json!({ "supported": false, "service": "absent" });
    }
    let hello = match control_request(pipes, "hello", timeout).await {
        ControlResult::Answer(a) => a,
        ControlResult::Absent => return json!({ "supported": true, "service": "absent" }),
        other => return error(failure_words(&other)),
    };
    if refused(&hello) {
        return error("the service refused hello".into());
    }
    let status = match control_request(pipes, "status", timeout).await {
        ControlResult::Answer(a) => a,
        ControlResult::NotTheService(why) => return error(format!("refused to use the pipe: {why}")),
        other => return error(format!("the service did not report its status ({})", other.reason())),
    };
    if refused(&status) {
        return error("the service refused status".into());
    }
    reduce_status(&hello, &status)
}

/// The status of the service this process would talk to.
pub(crate) async fn current_status() -> Value {
    get_status(&super::console_host_pipe::pipes(), CONTROL_TIMEOUT).await
}

/// Emergency off (`turnConsoleHostOff`). Anyone may ask for it; turning it back on needs an administrator.
pub(crate) async fn turn_off(pipes: &Pipes, timeout: Duration) -> Result<(), String> {
    if !pipes.supported {
        return Err("the service is not running".into());
    }
    match control_request(pipes, "off", timeout).await {
        ControlResult::Answer(a) if refused(&a) => Err("the service refused".into()),
        ControlResult::Answer(_) => Ok(()),
        ControlResult::Absent => Err("the service is not running".into()),
        other => Err(failure_words(&other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Obj {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn hello_and_status_become_what_settings_shows() {
        let hello = obj(json!({ "ok": true, "coreVersion": "1.0.0", "uiVersion": "1.0.3", "protocolVersion": 1, "minProtocol": 1, "relay": true }));
        let status = obj(json!({
            "ok": true, "mode": "test", "expiresAt": 1764633600000u64, "runEndsAt": null,
            "direct": { "listening": true, "url": "https://hien-pc.tail1.ts.net:8444" },
            "relay": { "enabled": true, "pipe": "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\ppm-console-host-relay" },
            "session": { "path": "relay", "since": 1764572400000u64 }, "lockout": { "direct": false, "relay": false },
        }));
        assert_eq!(
            reduce_status(&hello, &status),
            json!({
                "supported": true, "service": "on", "coreVersion": "1.0.0", "uiVersion": "1.0.3", "protocolVersion": 1, "relayEnabled": true,
                "directOrigin": "https://hien-pc.tail1.ts.net:8444", "directListening": true, "mode": "test", "expiresAt": 1764633600000u64,
                "session": { "path": "relay", "since": 1764572400000u64 }, "lockout": { "direct": false, "relay": false },
            })
        );
    }

    #[test]
    fn the_services_own_address_and_its_lockout_are_passed_on_read_only() {
        let e = Obj::new();
        let s = reduce_status(&e, &obj(json!({ "tunnel": { "hostname": "PC.Example.com", "rights": "user" }, "lockout": { "direct": false, "relay": false, "tunnel": true } })));
        assert_eq!(s["tunnel"], json!({ "hostname": "pc.example.com", "rights": "user" }));
        assert_eq!(s["lockout"], json!({ "direct": false, "relay": false, "tunnel": true }));
        assert!(reduce_status(&e, &obj(json!({ "tunnel": null }))).get("tunnel").is_none());
        assert!(reduce_status(&e, &obj(json!({ "tunnel": { "hostname": "evil.com/x", "rights": "user" } }))).get("tunnel").is_none());
        assert!(reduce_status(&e, &obj(json!({ "tunnel": { "hostname": "pc.example.com", "rights": "admin" } }))).get("tunnel").is_none());
        assert_eq!(reduce_status(&e, &obj(json!({ "lockout": { "direct": true, "relay": false } })))["lockout"], json!({ "direct": true, "relay": false }));
    }

    #[test]
    fn the_admin_unlock_state_and_the_capped_relay_are_passed_on_only_when_well_formed() {
        let e = Obj::new();
        let s = reduce_status(&e, &obj(json!({
            "relay": { "enabled": true, "rights": "user" },
            "adminUnlock": { "ceiling": "tailscale-device", "preference": "passkey", "effective": "passkey", "extra": 1 },
        })));
        assert_eq!(s["adminUnlock"], json!({ "ceiling": "tailscale-device", "preference": "passkey", "effective": "passkey" }));
        assert_eq!(s["relayRights"], "user");
        // An older service sends neither: the UI treats that as passkey only and a relay with full rights.
        let old = reduce_status(&e, &obj(json!({ "relay": { "enabled": true } })));
        assert!(old.get("adminUnlock").is_none() && old.get("relayRights").is_none());
        let bad = reduce_status(&e, &obj(json!({ "relay": { "rights": "root" }, "adminUnlock": { "ceiling": "x", "preference": "passkey", "effective": "passkey" } })));
        assert!(bad.get("adminUnlock").is_none() && bad.get("relayRights").is_none());
    }

    #[test]
    fn a_null_ui_version_and_no_session_are_simply_absent() {
        let s = reduce_status(
            &obj(json!({ "ok": true, "coreVersion": "1.0.0", "uiVersion": null })),
            &obj(json!({ "ok": true, "session": null, "direct": { "listening": false, "url": null } })),
        );
        assert!(s.get("uiVersion").is_none());
        assert!(s.get("session").is_none());
        assert!(s.get("directOrigin").is_none());
        assert_eq!(s["directListening"], false);
    }

    #[test]
    fn fields_of_the_wrong_type_or_size_are_dropped() {
        let s = reduce_status(
            &obj(json!({ "coreVersion": 7, "uiVersion": "x".repeat(65), "protocolVersion": 1.5, "relay": "yes" })),
            &obj(json!({ "mode": "forever", "relay": { "enabled": "yes" }, "session": { "path": "elsewhere", "since": 1 }, "lockout": { "direct": 1, "relay": true }, "expiresAt": -5 })),
        );
        for k in ["coreVersion", "uiVersion", "protocolVersion", "relayEnabled", "mode", "session", "lockout", "expiresAt"] {
            assert!(s.get(k).is_none(), "{k} should be dropped: {s}");
        }
    }

    #[test]
    fn only_a_bare_https_origin_is_accepted_as_the_services_address() {
        let o = |s: &str| safe_direct_origin(Some(&Value::from(s)));
        assert_eq!(o("https://hien-pc.tail1.ts.net:8444").as_deref(), Some("https://hien-pc.tail1.ts.net:8444"));
        assert_eq!(o("https://hien-pc.tail1.ts.net:8444/").as_deref(), Some("https://hien-pc.tail1.ts.net:8444"));
        for bad in ["http://hien-pc.tail1.ts.net:8444", "https://evil.example/path", "https://u:p@host:8444", "javascript:alert(1)", "https://h:8444/?q=1"] {
            assert_eq!(o(bad), None, "{bad}");
        }
    }

    #[test]
    fn host_names_are_dns_names_only() {
        let h = |s: &str| safe_hostname(Some(&Value::from(s)));
        assert_eq!(h("PC.Example.com").as_deref(), Some("pc.example.com"));
        for bad in ["localhost", "evil.com/x", "-a.example.com", "a-.example.com", "a.b.c1", "a..com", "ví.dụ.vn"] {
            assert_eq!(h(bad), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn status_and_off_through_a_stand_in_service() {
        use super::super::console_host_pipe::tests::{fake_control, stand_in};
        let hello = r#"{"ok":true,"coreVersion":"1.0.0","protocolVersion":1,"relay":true}"#.to_owned();
        let (_d, prefix, asked) = fake_control(vec![
            ("hello", Some(hello)),
            ("status", Some(r#"{"ok":true,"mode":"real","direct":{"listening":true,"url":"https://pc.tail.ts.net:8444"}}"#.into())),
            ("off", Some(r#"{"ok":true}"#.into())),
        ])
        .await;
        let p = stand_in(&prefix);
        let s = get_status(&p, CONTROL_TIMEOUT).await;
        assert_eq!(s["service"], "on");
        assert_eq!(s["directOrigin"], "https://pc.tail.ts.net:8444");
        assert_eq!(turn_off(&p, CONTROL_TIMEOUT).await, Ok(()));
        assert_eq!(*asked.lock().unwrap(), vec!["hello".to_owned(), "status".into(), "off".into()]);

        let dir = tempfile::tempdir().unwrap();
        let none = stand_in(&dir.path().join("none").to_string_lossy());
        assert_eq!(get_status(&none, CONTROL_TIMEOUT).await, json!({ "supported": true, "service": "absent" }));
        assert_eq!(turn_off(&none, CONTROL_TIMEOUT).await, Err("the service is not running".to_owned()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refusal_or_a_silence_is_an_error_without_the_services_words() {
        use super::super::console_host_pipe::tests::{fake_control, stand_in};
        let (_d, prefix, _) = fake_control(vec![("hello", Some(r#"{"ok":false,"error":"<b>anything</b>"}"#.into()))]).await;
        let s = get_status(&stand_in(&prefix), CONTROL_TIMEOUT).await;
        assert_eq!(s["service"], "error");
        assert!(!s["error"].as_str().unwrap().contains("anything"));
        let (_d2, prefix2, _) = fake_control(vec![("hello", None)]).await;
        let s = get_status(&stand_in(&prefix2), Duration::from_millis(200)).await;
        assert_eq!(s, json!({ "supported": true, "service": "error", "error": "the service did not answer (timeout)" }));
    }

    #[test]
    fn where_no_service_exists_status_is_unsupported() {
        let p = super::super::console_host_pipe::pipes_for(None, false, false);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(rt.block_on(get_status(&p, CONTROL_TIMEOUT)), json!({ "supported": false, "service": "absent" }));
        assert_eq!(rt.block_on(turn_off(&p, CONTROL_TIMEOUT)), Err("the service is not running".to_owned()));
    }
}
