//! Read-only checks of the worker's capture and desktop code, run as the developer in their own
//! session (no SYSTEM, nothing installed, nothing sent anywhere, no input injected). Pictures stay
//! in memory. Ignored by default because they read the developer's screen:
//!
//!     cargo test --test user_session_probe -- --ignored --test-threads=1

#![cfg(windows)]

use ppm_console_host::surface::{classify, Observation, SurfaceKind};
use ppm_console_host::windows::capture::{capture_gdi, virtual_screen, Duplication};
use ppm_console_host::windows::desktop::DesktopFollower;

fn jpeg(frame: &ppm_console_host::windows::capture::Frame) -> usize {
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 70)
        .encode(&frame.bgra, frame.width as u16, frame.height as u16, jpeg_encoder::ColorType::Bgra)
        .expect("encode");
    out.len()
}

#[test]
#[ignore]
fn gdi_captures_the_whole_virtual_screen() {
    let (_, _, w, h) = virtual_screen();
    let frame = capture_gdi().expect("GDI capture");
    assert_eq!((frame.width as i32, frame.height as i32), (w, h));
    assert_eq!(frame.bgra.len(), (w * h * 4) as usize);
    let size = jpeg(&frame);
    println!("GDI {}x{} -> JPEG {} KB", frame.width, frame.height, size / 1024);
}

#[test]
#[ignore]
fn dxgi_duplicates_an_attached_output() {
    let mut dup = Duplication::open().expect("DuplicateOutput as a normal user on Default");
    // The first acquire usually returns at once with the current picture.
    let mut frame = None;
    for _ in 0..20 {
        if let Some(f) = dup.next(100).expect("AcquireNextFrame") {
            frame = Some(f);
            break;
        }
    }
    let frame = frame.expect("a frame within 2 s");
    assert!(frame.width > 0 && frame.height > 0);
    println!("DXGI {}x{} at ({}, {}) -> JPEG {} KB", frame.width, frame.height, frame.left, frame.top, jpeg(&frame) / 1024);
}

#[test]
#[ignore]
fn a_normal_user_sees_the_default_desktop_and_never_a_served_surface_without_elevation() {
    let mut follower = DesktopFollower::new();
    follower.refresh();
    assert_eq!(follower.name(), Some("Default"));
    let windows = follower.visible_windows();
    assert!(!windows.is_empty(), "some visible window");
    let elevated: Vec<_> = windows.iter().filter(|w| w.is_elevated()).map(|w| w.image.clone()).collect();
    for w in &windows {
        println!("  {} rid={:?} rect={:?}", w.image, w.integrity, w.rect);
    }
    let unreadable = windows.iter().filter(|w| w.integrity.is_none()).count();
    println!("{} visible windows; elevated: {:?}; integrity unreadable for {unreadable}", windows.len(), elevated);
    let kind = classify(&Observation {
        desktop: follower.name().map(str::to_string),
        secure_window_processes: vec![],
        user_signed_in: true,
        elevated_window: !elevated.is_empty(),
    });
    assert!(matches!(kind, SurfaceKind::None | SurfaceKind::Elevated));
}
