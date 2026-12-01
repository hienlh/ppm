//! Runs the real `dev` binary and drives both doors from outside, the way the viewer and PPM do:
//! the direct port over a WebSocket, the relay over the named pipe. Ignored by default because it
//! opens a loopback port and a pipe:
//!
//!     cargo test --test dev_mode_smoke -- --ignored --nocapture

#![cfg(windows)]

#[allow(dead_code)] // Shared helper: each test file uses part of it.
mod viewer_side;

use ppm_console_host::frame_link::FrameLink;
use ppm_console_host::handshake::*;
use ppm_console_host::relay_framing::{read_record, write_record};
use ppm_console_host::annexb::{nal_type, nal_units, pictures_in, NAL_IDR, NAL_PPS, NAL_SPS};
use ppm_console_host::sealed_frame::{KIND_CONTROL, KIND_VIDEO};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use viewer_side::*;

struct Dev {
    child: Child,
    stdin: ChildStdin,
    events: Receiver<Value>,
}

impl Dev {
    fn start(port: u16, pipe: &str, surface: &str) -> (Self, Value) {
        let state = std::env::temp_dir().join(format!("ppm-ch-dev-{port}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let mut child = Command::new(env!("CARGO_BIN_EXE_ppm-console-host-spike"))
            .args(["dev", "--state", state.to_str().unwrap(), "--port", &port.to_string(), "--pipe", pipe, "--surface", surface])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the dev binary");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                println!("dev> {line}");
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    let _ = tx.send(v);
                }
            }
        });
        let mut dev = Self { child, stdin, events: rx };
        let ready = dev.wait("ready");
        (dev, ready)
    }

    fn wait(&mut self, event: &str) -> Value {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if let Ok(v) = self.events.recv_timeout(Duration::from_millis(200)) {
                if v["event"] == event {
                    return v;
                }
            }
        }
        panic!("no {event} event from the dev binary");
    }

    fn command(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The direct port: a WebSocket client.
struct WsClient(tungstenite::WebSocket<std::net::TcpStream>);

impl FrameLink for WsClient {
    fn send(&mut self, frame: &[u8]) -> std::io::Result<()> {
        self.0.send(tungstenite::Message::binary(frame.to_vec())).map_err(std::io::Error::other)
    }
    fn recv(&mut self, wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        let _ = self.0.get_ref().set_read_timeout(Some(wait));
        match self.0.read() {
            Ok(tungstenite::Message::Binary(b)) => Ok(Some(b.to_vec())),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(std::io::Error::other(e)),
        }
    }
}

/// The relay: the pipe, one record per frame, as PPM's relay writes them.
struct PipeClient(std::fs::File);

impl FrameLink for PipeClient {
    fn send(&mut self, frame: &[u8]) -> std::io::Result<()> {
        write_record(&mut self.0, frame)
    }
    fn recv(&mut self, _wait: Duration) -> std::io::Result<Option<Vec<u8>>> {
        read_record(&mut self.0, 4 * 1024 * 1024).map(Some)
    }
}

fn next(link: &mut dyn FrameLink, v: &mut Viewer, t: &str) -> Value {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(200)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_CONTROL {
                let m: Value = serde_json::from_slice(&pt).unwrap();
                if m["t"] == t {
                    return m;
                }
            }
        }
    }
    panic!("no {t}");
}

fn next_video(link: &mut dyn FrameLink, v: &mut Viewer) -> (u8, u8, Vec<u8>) {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(f) = link.recv(Duration::from_millis(200)).unwrap() {
            let (kind, pt) = v.open_any(&f);
            if kind == KIND_VIDEO {
                return (pt[0], pt[1], pt[24..].to_vec());
            }
        }
    }
    panic!("no video");
}

fn enroll(link: &mut dyn FrameLink, v: &mut Viewer, auth: &Authenticator, code: &str, rp: &str, origin: &str) -> Value {
    link.send(&v.hello()).unwrap();
    let c = link.recv(Duration::from_secs(10)).unwrap().unwrap();
    v.on_challenge(&c).unwrap();
    let th = v.th();
    let code = normalize_code(code).unwrap();
    let mut begin = json!({"t":"enroll-begin","codeProof":b64(&code_client_proof(&code_key(&code, &th), &th))});
    if v.path == Path::Relay {
        begin["rpId"] = json!(rp);
        begin["origin"] = json!(origin);
    }
    link.send(&v.seal(&begin)).unwrap();
    next(link, v, "enroll-options");
    link.send(&v.seal(&auth.register(&th, rp, origin))).unwrap();
    next(link, v, "session")
}

#[test]
#[ignore]
fn the_dev_binary_serves_both_doors() {
    let pipe = format!(r"\\.\pipe\ppm-console-host-relay-smoke-{}", std::process::id());
    let (mut dev, ready) = Dev::start(9471, &pipe, "desktop");
    let origin = ready["origin"].as_str().unwrap().to_string();
    assert_eq!(origin, "http://localhost:9471");

    // Direct port: enroll, turn control on, click; the click is reported, not injected.
    let mut req = tungstenite::client::IntoClientRequest::into_client_request("ws://localhost:9471/ws").unwrap();
    req.headers_mut().insert("Origin", origin.parse().unwrap());
    let tcp = std::net::TcpStream::connect(("127.0.0.1", 9471)).unwrap();
    let (ws, _) = tungstenite::client(req, tcp).expect("WebSocket upgrade");
    let mut direct = WsClient(ws);
    let mut v = Viewer::new(Path::Direct, 1);
    let session = enroll(&mut direct, &mut v, &Authenticator::new(1), ready["directCode"].as_str().unwrap(), "localhost", &origin);
    assert_eq!(session["caps"]["confirm"], false);
    // The test pattern arrives as real H.264: a key frame first, one complete access unit with
    // SPS and PPS, then deltas.
    assert_eq!(session["caps"]["codecs"], json!(["h264", "jpeg"]));
    let (codec, flags, au) = next_video(&mut direct, &mut v);
    assert_eq!((codec, flags & 0x01), (2, 0x01), "H.264, key frame first");
    let types: Vec<u8> = nal_units(&au).iter().map(|n| nal_type(n)).collect();
    assert!(types.contains(&NAL_SPS) && types.contains(&NAL_PPS) && types.contains(&NAL_IDR), "{types:?}");
    assert_eq!(pictures_in(&au), 1);
    let (codec, flags, au) = next_video(&mut direct, &mut v);
    assert_eq!((codec, flags & 0x01, pictures_in(&au)), (2, 0, 1), "then a delta");
    direct.send(&v.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut direct, &mut v, "control");
    direct.send(&v.seal(&json!({"t":"input","e":{"k":"pointer","x":0.5,"y":0.5,"button":"left","down":true}}))).unwrap();
    let input = dev.wait("input");
    assert_eq!((input["kind"].as_str(), input["surface"].as_str()), (Some("button"), Some("desktop")));

    // Relay: enroll on http://localhost, then a click on UAC needs a fingerprint first.
    let file = std::fs::OpenOptions::new().read(true).write(true).open(&pipe).expect("open the dev relay pipe");
    let mut relay = PipeClient(file);
    let mut rv = Viewer::new(Path::Relay, 2);
    let mut rauth = Authenticator::new(2);
    let ppm_origin = "http://localhost:8099";
    let rsession = enroll(&mut relay, &mut rv, &rauth, ready["relayCode"].as_str().unwrap(), "localhost", ppm_origin);
    assert_eq!(rsession["caps"]["confirm"], true);
    assert_eq!(next(&mut direct, &mut v, "bye")["reason"], "replaced", "one session at a time");
    dev.command("surface uac");
    relay.send(&rv.seal(&json!({"t":"control","enabled":true}))).unwrap();
    next(&mut relay, &mut rv, "control");
    relay.send(&rv.seal(&json!({"t":"input","e":{"k":"pointer","x":0.5,"y":0.5,"button":"left","down":true}}))).unwrap();
    assert_eq!(next(&mut relay, &mut rv, "blocked")["reason"], "needs-confirm");
    relay.send(&rv.seal(&json!({"t":"confirm-begin"}))).unwrap();
    let c = next(&mut relay, &mut rv, "confirm-challenge");
    assert_eq!(c["surface"], "uac");
    let sid: [u8; 16] = unb64(rsession["sessionId"].as_str().unwrap()).try_into().unwrap();
    let nonce: [u8; 32] = unb64(c["nonce"].as_str().unwrap()).try_into().unwrap();
    let n = c["n"].as_u64().unwrap() as u32;
    let mut a = rauth.assert_challenge(&confirm_challenge(&rv.th(), &sid, 3, n, &nonce), "localhost", ppm_origin);
    a["t"] = json!("confirm");
    a["n"] = json!(n);
    relay.send(&rv.seal(&a)).unwrap();
    next(&mut relay, &mut rv, "confirmed");
    relay.send(&rv.seal(&json!({"t":"input","e":{"k":"pointer","x":0.5,"y":0.5,"button":"left","down":true}}))).unwrap();
    // The replaced direct session let go of everything when it ended; skip that release.
    let input = loop {
        let e = dev.wait("input");
        if e["kind"] != "release-all" {
            break e;
        }
    };
    assert_eq!((input["kind"].as_str(), input["surface"].as_str()), (Some("button"), Some("uac")));
}
