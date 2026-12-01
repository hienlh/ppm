//! The committed files in `protocol/vectors/` must equal what the crate computes today. The
//! TypeScript viewer runs the same files, so a byte the two sides disagree on fails one of them.
//!
//! To regenerate after an intended protocol change: `PPM_WRITE_VECTORS=1 cargo test --test protocol_vectors`,
//! then review the diff and bump the protocol version if the change is not backward compatible.

mod vectors;

use ppm_console_host::handshake::*;
use ppm_console_host::sealed_frame::{Opener, KIND_PLAIN};
use serde_json::Value;
use std::path::PathBuf;
use vectors::{b64, unhex};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("protocol").join("vectors")
}

fn all() -> Vec<(&'static str, Value)> {
    vec![
        ("handshake.json", vectors::handshake_frames::handshake()),
        ("frames.json", vectors::handshake_frames::frames()),
        ("codes.json", vectors::handshake_frames::codes()),
        ("confirm.json", vectors::handshake_frames::confirm()),
        ("media.json", vectors::handshake_frames::media()),
        ("quality-targets.json", vectors::handshake_frames::quality_targets()),
        ("relay.json", vectors::handshake_frames::relay()),
        ("passkeys.json", vectors::passkeys::passkeys()),
        ("messages.json", vectors::messages::messages()),
        ("displays.json", vectors::displays::displays()),
    ]
}

#[test]
fn committed_vectors_match_the_crate() {
    let write = std::env::var("PPM_WRITE_VECTORS").as_deref() == Ok("1");
    for (name, value) in all() {
        let path = dir().join(name);
        if write {
            std::fs::create_dir_all(dir()).unwrap();
            std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e} (run with PPM_WRITE_VECTORS=1)", path.display()));
        let committed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(committed, value, "{name} differs from what the crate computes");
    }
}

fn load(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir().join(name)).unwrap()).unwrap()
}

#[test]
fn the_static_signature_binds_the_whole_transcript() {
    for case in load("handshake.json")["cases"].as_array().unwrap() {
        let th: Hash = unhex(case["transcriptHash"].as_str().unwrap()).try_into().unwrap();
        let pk = parse_point(&base64_decode(case["serviceStatic"].as_str().unwrap())).unwrap();
        let sig = base64_decode(case["staticSig"].as_str().unwrap());
        assert!(verify_transcript(&pk, &th, &sig));
        let mut other = th;
        other[0] ^= 1;
        assert!(!verify_transcript(&pk, &other, &sig), "a swapped key changes the transcript and breaks the signature");
        assert_eq!(unhex(case["helloFrame"].as_str().unwrap())[0], KIND_PLAIN);
    }
}

#[test]
fn invalid_frames_are_refused_at_the_expected_counter() {
    let f = load("frames.json");
    for bad in f["invalid"].as_array().unwrap() {
        let key_name = if bad["direction"] == "c2s" { "keyClientToService" } else { "keyServiceToClient" };
        let key: [u8; 32] = unhex(f[key_name].as_str().unwrap()).try_into().unwrap();
        let mut opener = Opener::new(&key);
        let target = bad["expectedCounter"].as_u64().unwrap();
        // Walk the opener up to the counter the bad frame is offered at, using the valid frames.
        for good in f["valid"].as_array().unwrap().iter().filter(|v| v["direction"] == bad["direction"]).take(target as usize) {
            opener.open(&unhex(good["frame"].as_str().unwrap())).unwrap();
        }
        assert!(opener.open(&unhex(bad["frame"].as_str().unwrap())).is_err(), "accepted: {}", bad["why"]);
    }
}

#[test]
fn only_the_good_passkey_cases_pass() {
    let p = load("passkeys.json");
    for list in ["assertions", "registrations"] {
        for case in p[list].as_array().unwrap() {
            let name = case["case"].as_str().unwrap();
            let ok = case["expect"].get("ok").is_some();
            assert_eq!(ok, name.starts_with("good"), "{list}: {name} -> {}", case["expect"]);
        }
    }
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    let v = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap();
    assert_eq!(b64(&v), s);
    v
}
