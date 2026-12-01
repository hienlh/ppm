//! The real Media Foundation encoders on this machine, not a model of them: every output must be
//! one complete access unit (one picture, however many slices), key frames must carry SPS and PPS,
//! and a forced keyframe must arrive when asked. Runs as a normal user; nothing is installed.

#![cfg(windows)]

use ppm_console_host::annexb::{is_slice, nal_type, nal_units, pictures_in, NAL_IDR, NAL_PPS, NAL_SPS};
use ppm_console_host::nv12::bgra_to_nv12;
use ppm_console_host::windows::h264_mft::H264Encoder;
use std::time::Instant;

/// A moving gradient with a sharp block, so every frame differs and has detail to encode.
fn pattern(w: u32, h: u32, t: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let block = (x + t * 8) % w < 64 && y > h / 3 && y < h / 3 + 64;
            let (b, g, r) = if block { (255, 255, 255) } else { (((x + t) % 256) as u8, ((y * 2) % 256) as u8, ((x ^ y) % 256) as u8) };
            out.extend_from_slice(&[b, g, r, 255]);
        }
    }
    out
}

fn check_stream(enc: &mut H264Encoder, w: u32, h: u32, frames: u32) -> (u32, u32) {
    let (mut outputs, mut keys) = (0u32, 0u32);
    for t in 0..frames {
        let force = t == 0 || t == frames / 2;
        let got = enc.encode(&bgra_to_nv12(&pattern(w, h, t), w, h), force).expect("encode");
        for f in got {
            outputs += 1;
            assert_eq!(pictures_in(&f.data), 1, "{}: output {outputs} holds {} pictures", enc.name, pictures_in(&f.data));
            let units = nal_units(&f.data);
            assert!(units.iter().any(|n| is_slice(n)), "{}: an output with no slice", enc.name);
            if f.key {
                keys += 1;
                let types: Vec<u8> = units.iter().map(|n| nal_type(n)).collect();
                assert!(types.contains(&NAL_SPS) && types.contains(&NAL_PPS) && types.contains(&NAL_IDR), "{}: key frame without SPS/PPS/IDR: {types:?}", enc.name);
            }
        }
    }
    (outputs, keys)
}

#[test]
fn the_software_encoder_hands_over_whole_access_units_and_forced_keyframes() {
    let (w, h) = (640, 360);
    let mut enc = H264Encoder::open(w, h, 30, 1000, true).expect("Microsoft's software H.264 MFT");
    assert!(!enc.hardware);
    let (outputs, keys) = check_stream(&mut enc, w, h, 30);
    println!("{}: {outputs} outputs, {keys} key frames for 30 pictures", enc.name);
    assert!(outputs >= 28, "low-latency mode answers (nearly) every picture");
    assert!(keys >= 2, "the first picture and the forced one are key frames");
}

#[test]
fn the_preferred_encoder_works_and_reports_what_it_is() {
    let (w, h) = (1280, 720);
    let mut enc = H264Encoder::open(w, h, 30, 2000, false).expect("some H.264 MFT");
    let (outputs, keys) = check_stream(&mut enc, w, h, 30);
    println!("preferred encoder: {} (hardware: {}), {outputs} outputs, {keys} key frames", enc.name, enc.hardware);
    assert!(outputs >= 25 && keys >= 1);
}

#[test]
fn ten_eighty_p_thirty_fits_in_the_frame_time() {
    let (w, h) = (1920, 1080);
    let mut enc = H264Encoder::open(w, h, 30, 2073, false).expect("encoder");
    let pictures: Vec<Vec<u8>> = (0..10).map(|t| bgra_to_nv12(&pattern(w, h, t), w, h)).collect();
    let started = Instant::now();
    let mut outputs = 0;
    for t in 0..60 {
        outputs += enc.encode(&pictures[t % 10], t == 0).expect("encode").len();
    }
    let per_frame = started.elapsed().as_secs_f64() * 1000.0 / 60.0;
    println!("1080p on {} (hardware: {}): {per_frame:.1} ms a frame, {outputs} outputs", enc.name, enc.hardware);
    assert!(per_frame < 33.0, "encoding alone must keep up with 30 fps ({per_frame:.1} ms)");
}
