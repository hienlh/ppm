//! `messages.json`: viewer messages the service accepts or refuses, and one example of every
//! message the service sends, exactly as it serializes them.

use ppm_console_host::handshake::Path;
use ppm_console_host::service_messages::*;
use ppm_console_host::viewer_messages::parse_viewer;
use serde_json::{json, Value};

const VIEWER_VALID: &[&str] = &[
    r#"{"t":"hello","v":1,"path":"direct","clientEph":"BAAA"}"#,
    r#"{"t":"hello","v":1,"path":"tunnel","clientEph":"BAAA"}"#,
    r#"{"t":"auth","credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","signature":"MEU"}"#,
    r#"{"t":"enroll-begin","codeProof":"cHJvb2Y"}"#,
    r#"{"t":"enroll-begin","codeProof":"cHJvb2Y","rpId":"ppm.example.com","origin":"https://ppm.example.com"}"#,
    r#"{"t":"enroll-finish","credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","alg":-7,"publicKey":"MFk","name":"Pixel 9"}"#,
    r#"{"t":"resume","ticketId":"dGlk","proof":"cHJvb2Y"}"#,
    r#"{"t":"input","e":{"k":"pointer","x":0.5,"y":1}}"#,
    r#"{"t":"input","e":{"k":"pointer","x":0,"y":0.25,"button":"middle","down":true}}"#,
    r#"{"t":"input","e":{"k":"wheel","dy":-120}}"#,
    r#"{"t":"input","e":{"k":"wheel","dy":0,"dx":40}}"#,
    r#"{"t":"input","e":{"k":"key","code":"KeyA","down":false}}"#,
    r#"{"t":"input","e":{"k":"text","text":"xin chào\n"}}"#,
    r#"{"t":"input","e":{"k":"release-all"}}"#,
    r#"{"t":"sas"}"#,
    r#"{"t":"lock"}"#,
    r#"{"t":"control","enabled":true}"#,
    r#"{"t":"quality","tier":"balanced"}"#,
    r#"{"t":"quality","percent":150,"fps":60}"#,
    r#"{"t":"display","id":"\\\\.\\DISPLAY2"}"#,
    r#"{"t":"audio","on":true}"#,
    r#"{"t":"clipboard","text":"hello"}"#,
    r#"{"t":"clipboard-pull"}"#,
    r#"{"t":"privacy","on":false}"#,
    r#"{"t":"cursor","on":false}"#,
    r#"{"t":"ack","seq":42}"#,
    r#"{"t":"keyframe"}"#,
    r#"{"t":"ping","n":7}"#,
    r#"{"t":"enroll-code-request"}"#,
    r#"{"t":"enroll-code-confirm","n":1,"credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","signature":"MEU"}"#,
    r#"{"t":"confirm-begin"}"#,
    r#"{"t":"confirm","n":1,"credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","signature":"MEU"}"#,
];

const VIEWER_INVALID: &[(&str, &str)] = &[
    (r#"{"t":"shell","cmd":"whoami"}"#, "not in the list"),
    (r#"{"t":"hello","v":1,"path":"lan","clientEph":"BAAA"}"#, "unknown path"),
    (r#"{"t":"hello","v":1,"path":"direct","clientEph":"BA+A"}"#, "standard base64, not base64url"),
    (r#"{"t":"auth","credId":"","authenticatorData":"YQ","clientDataJSON":"e30","signature":"MEU"}"#, "empty field"),
    (r#"{"t":"input","e":{"k":"pointer","x":1.5,"y":0}}"#, "outside the frame"),
    (r#"{"t":"input","e":{"k":"pointer","x":0,"y":0,"button":"left"}}"#, "button without down"),
    (r#"{"t":"input","e":{"k":"wheel","dy":1e9}}"#, "wheel out of range"),
    (r#"{"t":"input","e":{"k":"key","code":"Key A","down":true}}"#, "space in key code"),
    (r#"{"t":"input","e":{"k":"text","text":""}}"#, "empty text"),
    (r#"{"t":"input","e":{"k":"text","text":"\u0003"}}"#, "control character"),
    (r#"{"t":"input","e":{"k":"releaseAll"}}"#, "camelCase tag (kebab-case only)"),
    (r#"{"t":"sas","extra":1}"#, "unknown field"),
    (r#"{"t":"lock","extra":1}"#, "unknown field"),
    (r#"{"t":"quality","tier":"best","percent":50}"#, "both tier and percent"),
    (r#"{"t":"quality"}"#, "neither tier nor percent"),
    (r#"{"t":"quality","percent":5}"#, "percent below 10"),
    (r#"{"t":"quality","tier":"ultra"}"#, "unknown tier"),
    (r#"{"t":"display","id":""}"#, "empty display id"),
    (r#"{"t":"cursor"}"#, "cursor without on"),
    (r#"{"t":"enroll-finish","credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","alg":-7,"publicKey":"MFk","name":""}"#, "empty device name"),
    (r#"{"t":"confirm","n":1,"credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","signature":"ME+U"}"#, "standard base64 in a confirm"),
    (r#"{"t":"confirm-begin","surface":"uac"}"#, "the service picks the surface, not the viewer"),
    (r#"{"t":"enroll-code-confirm","n":1,"credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","signature":"ME+U"}"#, "standard base64 in an enroll-code-confirm"),
    (r#"{"t":"enroll-code-confirm","credId":"Y3JlZA","authenticatorData":"YQ","clientDataJSON":"e30","signature":"MEU"}"#, "an enroll-code-confirm without its challenge number"),
];

fn display() -> Display {
    Display { id: r"\\.\DISPLAY1".into(), label: "Generic Monitor".into(), primary: true, x: 0, y: 0, width: 1920, height: 1080 }
}

pub fn service_examples() -> Vec<ServiceMsg> {
    let q = QualityState { tier: Some("balanced"), percent: None, fps: 30 };
    vec![
        ServiceMsg::Challenge { v: 1, service_eph: "BAAA".into(), service_static: "BAAA".into(), static_sig: "c2ln".into(), nonce: "bm9uY2U".into(), rp_id: Some("hien-pc.tail1234.ts.net".into()), origin: Some("https://hien-pc.tail1234.ts.net:8444".into()), active: false, core_version: "1.0.0".into() },
        ServiceMsg::Challenge { v: 1, service_eph: "BAAA".into(), service_static: "BAAA".into(), static_sig: "c2ln".into(), nonce: "bm9uY2U".into(), rp_id: None, origin: None, active: true, core_version: "1.0.0".into() },
        ServiceMsg::Bye { reason: ByeReason::Busy },
        ServiceMsg::Bye { reason: ByeReason::NoConsoleUser },
        ServiceMsg::EnrollOptions { service_proof: "cHJvb2Y".into(), rp_id: "ppm.example.com".into(), rp_name: "PPM Console Host".into(), user_id: "dXNlcg".into(), user_name: "hien-pc".into(), user_display_name: "PPM Console Host on HIEN-PC".into(), algs: vec![-7, -8], timeout_ms: 120_000 },
        ServiceMsg::Enrolled { cred_id: "Y3JlZA".into() },
        ServiceMsg::Session { session_id: "c2Vzcw".into(), path: Path::Relay, passkey_id: "Y3JlZGlk".into(), capped: false, control: false, displays: vec![display()], display: 0, caps: Caps { codecs: vec!["h264", "jpeg"], audio: true, clipboard: true, privacy: true, sas: true, cursor: true, enroll_code: false, confirm: false, lock: true }, quality: q.clone(), expires_at: 1_764_576_000_000, core_version: "1.0.0".into(), ui_version: Some("1.0.0".into()) },
        ServiceMsg::Session { session_id: "dHVubg".into(), path: Path::Tunnel, passkey_id: "dHVubmVs".into(), capped: true, control: false, displays: vec![display()], display: 0, caps: Caps { codecs: vec!["h264"], audio: true, clipboard: true, privacy: true, sas: true, cursor: true, enroll_code: false, confirm: false, lock: true }, quality: q.clone(), expires_at: 1_764_576_000_000, core_version: "1.0.0".into(), ui_version: Some("1.0.0".into()) },
        ServiceMsg::Displays { displays: vec![display()], display: 0 },
        ServiceMsg::Surface { kind: Surface::Uac, desktop: Some("Winlogon".into()) },
        ServiceMsg::Blocked { reason: BlockedReason::NeedsDirect, surface: Surface::Elevated },
        ServiceMsg::Control { enabled: true },
        ServiceMsg::Quality(q),
        ServiceMsg::Audio { on: true },
        ServiceMsg::Privacy { on: false },
        ServiceMsg::Cursor { on: true },
        ServiceMsg::Clipboard { text: "hello".into() },
        ServiceMsg::Stats { fps: 29.5, kbps: 2400, encoder: "h264-mft-hardware".into(), width: 1920, height: 1080, queue_ms: 4, dropped: 0 },
        ServiceMsg::ResumeTicket { ticket_id: "dGlk".into(), secret: "c2VjcmV0".into(), expires_in_ms: 60_000 },
        ServiceMsg::EnrollCode { code: "7K3M-9QXR-2ABP".into(), path: Path::Relay, expires_at: 1_764_547_800_000 },
        ServiceMsg::Pong { n: 7 },
        ServiceMsg::EnrollCodeChallenge { n: 1, nonce: "bm9uY2U".into(), window_ms: 60_000 },
        ServiceMsg::ConfirmChallenge { n: 1, nonce: "bm9uY2U".into(), surface: Surface::Uac, window_ms: 10_000, process: None },
        ServiceMsg::ConfirmChallenge { n: 2, nonce: "bm9uY2U".into(), surface: Surface::Elevated, window_ms: 10_000, process: Some("taskmgr.exe".into()) },
        ServiceMsg::Confirmed { n: 1, surface: Surface::Uac, until_ms: 1_764_547_810_000 },
        ServiceMsg::Blocked { reason: BlockedReason::NeedsConfirm, surface: Surface::Lock },
    ]
}

pub fn messages() -> Value {
    for m in VIEWER_VALID {
        parse_viewer(m.as_bytes()).unwrap_or_else(|e| panic!("valid message refused: {m}: {e}"));
    }
    for (m, why) in VIEWER_INVALID {
        assert!(parse_viewer(m.as_bytes()).is_err(), "invalid message accepted ({why}): {m}");
    }
    let examples: Vec<Value> = service_examples().iter().map(|m| serde_json::from_str(&m.to_json()).unwrap()).collect();
    json!({
        "about": "viewerValid must parse, viewerInvalid must be refused (the service closes the connection). serviceExamples is the exact JSON shape of every service message.",
        "viewerValid": VIEWER_VALID,
        "viewerInvalid": VIEWER_INVALID.iter().map(|(m, why)| json!({"json": m, "why": why})).collect::<Vec<_>>(),
        "serviceExamples": examples,
    })
}
