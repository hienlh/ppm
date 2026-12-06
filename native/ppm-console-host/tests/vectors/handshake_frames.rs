//! `handshake.json`, `frames.json`, `codes.json`, `media.json`, `relay.json`.

use super::{b64, fixed, hex};
use ppm_console_host::handshake::*;
use ppm_console_host::media_header::*;
use ppm_console_host::relay_framing::encode_record;
use ppm_console_host::sealed_frame::*;
use p256::ecdsa::SigningKey;
use p256::SecretKey;
use serde_json::{json, Value};

pub struct Keys {
    pub client_eph: SecretKey,
    pub service_eph: SecretKey,
    pub service_static: SecretKey,
    pub nonce: [u8; NONCE_LEN],
}

pub fn keys() -> Keys {
    let sk = |l: &str| SecretKey::from_slice(&fixed(l)).expect("fixed scalar is valid");
    Keys { client_eph: sk("client ephemeral"), service_eph: sk("service ephemeral"), service_static: sk("service static"), nonce: fixed("challenge nonce") }
}

pub fn pub_of(k: &SecretKey) -> [u8; POINT_LEN] {
    point_bytes(&k.public_key())
}

pub fn th_for(path: Path, k: &Keys) -> Hash {
    transcript_hash(path, &pub_of(&k.client_eph), &pub_of(&k.service_eph), &pub_of(&k.service_static), &k.nonce)
}

fn handshake_case(path: Path, k: &Keys) -> Value {
    let th = th_for(path, k);
    let sig = sign_transcript(&SigningKey::from(&k.service_static), &th);
    let shared = ecdh_shared(&k.client_eph, &k.service_eph.public_key());
    assert_eq!(shared, ecdh_shared(&k.service_eph, &k.client_eph.public_key()));
    let keys = derive_session_keys(&shared, &th);
    let hello = json!({"t":"hello","v":1,"path":path,"clientEph":b64(&pub_of(&k.client_eph))}).to_string();
    json!({
        "path": path,
        "clientEphPrivate": hex(&k.client_eph.to_bytes()),
        "serviceEphPrivate": hex(&k.service_eph.to_bytes()),
        "serviceStaticPrivate": hex(&k.service_static.to_bytes()),
        "clientEph": b64(&pub_of(&k.client_eph)),
        "serviceEph": b64(&pub_of(&k.service_eph)),
        "serviceStatic": b64(&pub_of(&k.service_static)),
        "nonce": b64(&k.nonce),
        "transcriptHash": hex(&th),
        "staticSig": b64(&sig),
        "authChallenge": b64(&auth_challenge(&th)),
        "enrollChallenge": b64(&enroll_challenge(&th)),
        "ecdhShared": hex(&shared),
        "keyClientToService": hex(&keys.client_to_service),
        "keyServiceToClient": hex(&keys.service_to_client),
        "helloFrame": hex(&plain_frame(&hello).unwrap()),
        "userHandle": b64(&user_handle(&pub_of(&k.service_static))),
    })
}

pub fn handshake() -> Value {
    let k = keys();
    json!({
        "about": "Byte-exact handshake. staticSig is RFC 6979 deterministic here; WebCrypto signs randomly, so the viewer only verifies it. Flipping any byte of transcriptHash must make staticSig fail.",
        "cases": [handshake_case(Path::Direct, &k), handshake_case(Path::Relay, &k)],
    })
}

fn video(seq: u32, key: bool, body: &[u8]) -> Vec<u8> {
    let h = VideoHeader { codec: VideoCodec::H264, flags: if key { VIDEO_FLAG_KEY | VIDEO_FLAG_RESET } else { 0 }, display: 0, seq, ts_us: 1_000_000 + seq as u64 * 33_333, width: 1920, height: 1080 };
    [&h.encode()[..], body].concat()
}

pub fn frames() -> Value {
    let k = keys();
    let th = th_for(Path::Relay, &k);
    let keys = derive_session_keys(&ecdh_shared(&k.client_eph, &k.service_eph.public_key()), &th);
    let mut c2s = Sealer::new(&keys.client_to_service);
    let mut s2c = Sealer::new(&keys.service_to_client);
    let mut out = Vec::new();
    let mut push = |dir: &str, s: &mut Sealer, kind: u8, pt: Vec<u8>| {
        let f = s.seal(kind, &pt).unwrap();
        out.push(json!({"direction": dir, "kind": kind, "plaintext": hex(&pt), "frame": hex(&f)}));
        f
    };
    let c0 = push("c2s", &mut c2s, KIND_CONTROL, br#"{"t":"ping","n":1}"#.to_vec());
    let c1 = push("c2s", &mut c2s, KIND_CONTROL, br#"{"t":"control","enabled":true}"#.to_vec());
    push("s2c", &mut s2c, KIND_CONTROL, br#"{"t":"pong","n":1}"#.to_vec());
    let s1 = push("s2c", &mut s2c, KIND_VIDEO, video(0, true, &[0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88]));
    let audio = AudioHeader { codec: AUDIO_CODEC_OPUS, channels: 2, seq: 0, ts_us: 20_000 }.encode();
    push("s2c", &mut s2c, KIND_AUDIO, [&audio[..], &[0xFC, 0xFF, 0xFE]].concat());
    let mut bad_tag = s1.clone();
    *bad_tag.last_mut().unwrap() ^= 0x01;
    let mut bad_kind = c1.clone();
    bad_kind[0] = KIND_VIDEO;
    json!({
        "about": "Relay-path keys from handshake.json. Each direction starts at counter 0 and must go up by exactly one. AAD is the kind byte; nonce is 4 zero bytes then the counter (u64 BE).",
        "keyClientToService": hex(&keys.client_to_service),
        "keyServiceToClient": hex(&keys.service_to_client),
        "valid": out,
        "invalid": [
            {"why": "tag altered", "direction": "s2c", "expectedCounter": 1, "frame": hex(&bad_tag)},
            {"why": "kind byte changed (it is the AAD)", "direction": "c2s", "expectedCounter": 1, "frame": hex(&bad_kind)},
            {"why": "counter repeated", "direction": "c2s", "expectedCounter": 1, "frame": hex(&c0)},
            {"why": "counter skipped", "direction": "c2s", "expectedCounter": 0, "frame": hex(&c1)},
        ],
    })
}

pub fn codes() -> Value {
    let k = keys();
    let th = th_for(Path::Relay, &k);
    let code = "7K3M9QXR2ABP";
    let ck = code_key(code, &th);
    let secret = fixed("resume ticket secret");
    let normal = |typed: &str| json!({"typed": typed, "normalized": normalize_code(typed)});
    json!({
        "about": "Enrollment code proofs and resume proofs, bound to the relay transcript of handshake.json.",
        "transcriptHash": hex(&th),
        "normalize": [normal("7k3m-9qxr-2abp"), normal(" 7K3M 9QXR 2ABP "), normal("7K3M-9QXR-2ABO"), normal("7K3M-9QXR-2AB"), normal("7K3M-9QXR-2ABU"), normal("7K3M-9QXR-2AB\u{0130}")],
        "code": code,
        "display": format_code(code),
        "codeKey": hex(&ck),
        "clientProof": b64(&code_client_proof(&ck, &th)),
        "serviceProof": b64(&code_service_proof(&ck, &th)),
        "resumeSecret": b64(&secret),
        "resumeProof": b64(&resume_proof(&secret, &th)),
    })
}

pub fn confirm() -> Value {
    let k = keys();
    let th = th_for(Path::Relay, &k);
    let session_id = [0x5au8; 16];
    let nonce = fixed("confirm nonce");
    let case = |surface: &str, byte: u8, n: u32| {
        json!({"surface": surface, "surfaceByte": byte, "n": n, "challenge": b64(&confirm_challenge(&th, &session_id, byte, n, &nonce))})
    };
    let code_case = |n: u32| json!({"n": n, "challenge": b64(&enroll_code_challenge(&th, &session_id, n, &nonce))});
    json!({
        "about": "Per-action confirmation on the relay: challenge = SHA-256(label || 0x00 || th || sessionId (16 bytes, base64url-decoded from session.sessionId) || surfaceByte || n (u32 BE) || nonce). th is the relay transcript of handshake.json. enrollCodeCases: the scan before a relay session is given an enrollment code, challenge = SHA-256(enroll-code-confirm label || 0x00 || th || sessionId || n (u32 BE) || nonce), with the same th, sessionId and nonce.",
        "transcriptHash": hex(&th),
        "sessionId": b64(&session_id),
        "nonce": b64(&nonce),
        "surfaceBytes": {"desktop": 0, "login": 1, "lock": 2, "uac": 3, "cad": 4, "elevated": 5, "secure": 6, "unknown": 7},
        "cases": [case("uac", 3, 1), case("lock", 2, 2), case("elevated", 5, 3), case("login", 1, 4)],
        "enrollCodeCases": [code_case(1), code_case(2), code_case(3)],
    })
}

pub fn quality_targets() -> Value {
    use ppm_console_host::quality::{base_bitrate_kbps, custom_ratio, target, Choice};
    let sizes = [(0u32, 0u32), (640, 480), (1280, 720), (1366, 768), (1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160), (1080, 2400)];
    let base: Vec<Value> = sizes.iter().map(|&(w, h)| json!({"width": w, "height": h, "baseKbps": base_bitrate_kbps(w, h)})).collect();
    let tiers: Vec<Value> = ["best", "balanced", "low"]
        .iter()
        .flat_map(|t| sizes[1..].iter().map(move |&(w, h)| (*t, w, h)))
        .map(|(t, w, h)| {
            let r = target(Choice::Tier(t), w, h);
            json!({"tier": t, "width": w, "height": h, "kbps": r.kbps, "fps": r.fps})
        })
        .collect();
    let custom: Vec<Value> = [(10u32, 30u32), (50, 30), (100, 60), (2000, 120), (5, 1), (100, 500)]
        .iter()
        .map(|&(p, f)| {
            let r = target(Choice::Custom { percent: p, fps: f }, 1920, 1080);
            json!({"percent": p, "fps": f, "width": 1920, "height": 1080, "ratio": custom_ratio(p), "kbps": r.kbps, "fpsUsed": r.fps})
        })
        .collect();
    json!({
        "about": "Targets computed from protocol/quality.json: base bitrate per size (nearest-pixel-count row scaled by the pixel ratio, never below 1), named tiers at the default 30 fps, and custom percent/fps (ratio = percent x 2 / 100, clamped; percent and fps clamped to the dialog's limits).",
        "base": base,
        "tiers": tiers,
        "custom": custom,
    })
}

pub fn media() -> Value {
    let v = VideoHeader { codec: VideoCodec::H264, flags: VIDEO_FLAG_KEY, display: 1, seq: 0x0102_0304, ts_us: 0x0001_0203_0405_0607, width: 2560, height: 1440 };
    let a = AudioHeader { codec: AUDIO_CODEC_OPUS, channels: 2, seq: 9, ts_us: 180_000 };
    json!({
        "about": "Big-endian headers at the front of a sealed video/audio plaintext.",
        "video": {"codec": "h264", "codecByte": 2, "key": true, "reset": false, "display": 1, "seq": 0x0102_0304u32, "tsUs": 0x0001_0203_0405_0607u64, "width": 2560, "height": 1440, "header": hex(&v.encode())},
        "audio": {"codec": "opus", "codecByte": 1, "channels": 2, "seq": 9, "tsUs": 180_000, "header": hex(&a.encode())},
    })
}

pub fn relay() -> Value {
    let hello = plain_frame(r#"{"t":"hello","v":1,"path":"relay","clientEph":"AA"}"#).unwrap();
    json!({
        "about": "One WebSocket message = one pipe record: u32 big-endian length, then the frame. Empty and over-4-MiB records are refused.",
        "maxRecord": ppm_console_host::relay_framing::MAX_RECORD,
        "records": [
            {"frame": hex(&hello), "record": hex(&encode_record(&hello).unwrap())},
            {"frame": "10", "record": hex(&encode_record(&[0x10]).unwrap())},
        ],
    })
}
