//! Read-only checks of the worker's capture and desktop code, run as the developer in their own
//! session (no SYSTEM, nothing installed, nothing sent anywhere, no input injected). Pictures stay
//! in memory. Ignored by default because they read the developer's screen:
//!
//!     cargo test --test user_session_probe -- --ignored --test-threads=1

#![cfg(windows)]

use ppm_console_host::surface::{classify, Observation, SurfaceKind};
use ppm_console_host::windows::capture::{capture_gdi, virtual_screen, Duplication};
use ppm_console_host::windows::desktop::DesktopFollower;
use ppm_console_host::windows::session::{console_session, session_locked};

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
    let frame = capture_gdi(None).expect("GDI capture");
    assert_eq!((frame.width as i32, frame.height as i32), (w, h));
    assert_eq!(frame.bgra.len(), (w * h * 4) as usize);
    let size = jpeg(&frame);
    println!("GDI {}x{} -> JPEG {} KB", frame.width, frame.height, size / 1024);
}

#[test]
#[ignore]
fn dxgi_duplicates_an_attached_output() {
    let mut dup = Duplication::open(None).expect("DuplicateOutput as a normal user on Default");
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
    let front = follower.foreground_owner().map(|w| w.image);
    let session = console_session().expect("a console session");
    let locked = session_locked(session);
    println!("front: {front:?}; console session {session}; Windows lock flag: {locked:?}");
    // An agent may run this while nobody is at the keyboard, so either answer is possible; what
    // must hold is that Windows answers at all. Measured 01/12/2026 on Windows 11: `Some(true)`
    // while LogonUI.exe ran in the console session (screen locked), i.e. 0 means locked there.
    assert!(locked.is_some(), "WTSSessionInfoEx should report the lock state");
    let kind = classify(&Observation {
        desktop: follower.name().map(str::to_string),
        secure_window_processes: vec![],
        user_signed_in: true,
        elevated_window: !elevated.is_empty(),
        foreground_image: front,
        session_locked: locked,
    });
    if locked == Some(true) {
        assert_eq!(kind, SurfaceKind::Lock, "a locked session is the lock screen");
    } else {
        assert!(matches!(kind, SurfaceKind::None | SurfaceKind::Elevated));
    }
}

/// This PC's real monitors, listed as PPM's viewer lists them, and the primary captured alone by
/// its rectangle (GDI) and by its device name (DXGI). Read-only.
#[test]
#[ignore]
fn this_pcs_displays_are_listed_and_each_is_captured_on_its_own() {
    let displays = ppm_console_host::windows::capture::list_displays();
    for d in &displays {
        println!("{} ({}) primary={} at {},{} {}x{}", d.id, d.label, d.primary, d.x, d.y, d.width, d.height);
    }
    assert!(!displays.is_empty(), "a desktop session has at least one monitor");
    assert!(displays[0].primary, "the primary first");
    assert!(displays.iter().all(|d| d.id.starts_with(r"\\.\DISPLAY")));
    for d in &displays {
        let f = capture_gdi(Some((d.x, d.y, d.width, d.height))).expect("GDI capture of one display");
        assert_eq!((f.left, f.top, f.width, f.height), (d.x, d.y, d.width, d.height));
    }
    let mut dup = Duplication::open(Some(&displays[0].id)).expect("DuplicateOutput of the primary by name");
    let frame = (0..20).find_map(|_| dup.next(100).ok().flatten());
    if let Some(f) = frame {
        assert_eq!((f.width, f.height), (displays[0].width, displays[0].height), "DXGI gives the primary's own size");
    }
    assert!(Duplication::open(Some(r"\\.\DISPLAY99")).is_err(), "an output that does not exist");
}
/// The pointer's shape as Windows reports it, decoded and drawn into a GDI picture (which does not
/// contain the pointer by itself). Prints the shape's kind; nothing leaves the process.
#[test]
#[ignore]
fn the_pointer_shape_is_read_and_drawn() {
    use ppm_console_host::cursor_overlay::CursorPixels;
    let mut reader = ppm_console_host::windows::cursor::CursorReader::default();
    let (x, y, shape) = reader.current().expect("a pointer is shown in the developer's session");
    let kind = match &shape.pixels {
        CursorPixels::Alpha(_) => "alpha",
        CursorPixels::Mask { .. } => "mask",
    };
    println!("pointer at ({x}, {y}): {}x{} {kind}, hot spot ({}, {})", shape.width, shape.height, shape.hot_x, shape.hot_y);
    assert!(shape.width >= 8 && shape.height >= 8, "a real cursor, not an empty bitmap");
    let shape = shape.clone();
    let mut frame = capture_gdi(None).expect("GDI capture");
    let before = frame.bgra.clone();
    shape.draw(&mut frame.bgra, frame.width, frame.height, x - frame.left, y - frame.top);
    let changed = frame.bgra.chunks_exact(4).zip(before.chunks_exact(4)).filter(|(a, b)| a != b).count();
    println!("{changed} pixels changed by the pointer");
    assert!(changed > 0, "the pointer shows up in the picture");
}
/// The privacy curtain stays out of both captures. A small curtain in a corner of the primary
/// display, up for under a second, so the developer's screen is barely touched; local input is not
/// blocked here.
#[test]
#[ignore]
fn the_privacy_curtain_is_left_out_of_the_capture() {
    use ppm_console_host::windows::privacy::Curtain;
    let rect = (0, 0, 200, 200);
    let black = |f: &ppm_console_host::windows::capture::Frame| {
        f.bgra.chunks_exact(4).filter(|p| p[0] < 8 && p[1] < 8 && p[2] < 8).count() as f64 / (f.width * f.height) as f64
    };
    let before = capture_gdi(Some((0, 0, 200, 200))).expect("GDI capture");
    // Duplication opened first: its first picture comes at once, later ones only on a change.
    let mut dup = Duplication::open(None).expect("DXGI");
    let _ = dup.next(500);
    let curtain = Curtain::raise(rect).expect("curtain up and excluded from capture");
    std::thread::sleep(std::time::Duration::from_millis(400));
    let gdi = capture_gdi(Some((0, 0, 200, 200))).expect("GDI capture");
    println!("black share: before {:.2}, GDI with curtain {:.2}", black(&before), black(&gdi));
    // A fresh duplication hands out the whole desktop as it is now, curtain included if it shows.
    drop(dup);
    let mut dup = Duplication::open(None).expect("DXGI");
    let mut dxgi = None;
    for _ in 0..30 {
        if let Some(f) = dup.next(100).expect("AcquireNextFrame") {
            dxgi = Some(f);
            break;
        }
    }
    drop(curtain);
    assert!(black(&gdi) < 0.95, "GDI saw the curtain");
    match dxgi {
        Some(f) => {
            let corner: Vec<u8> = (0..200usize).flat_map(|y| f.bgra[y * f.width as usize * 4..y * f.width as usize * 4 + 800].to_vec()).collect();
            let c = ppm_console_host::windows::capture::Frame { left: 0, top: 0, width: 200, height: 200, bgra: corner };
            println!("DXGI with curtain {:.2}", black(&c));
            assert!(black(&c) < 0.95, "DXGI saw the curtain");
        }
        None => println!("DXGI handed out no picture in 3 s (a still screen); not judged"),
    }
}
/// The loopback capture opens the default output device and reports its format; packets only
/// come while something plays. Counts packets, keeps nothing.
#[test]
#[ignore]
fn the_speakers_can_be_captured_by_loopback() {
    use std::sync::{Arc, Mutex};
    let packets = Arc::new(Mutex::new(0usize));
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let (p, l) = (packets.clone(), logs.clone());
    let capture = ppm_console_host::windows::audio_capture::AudioCapture::start(
        Box::new(move |pkt| {
            assert!(!pkt.is_empty() && pkt[0] >> 3 == 31, "CELT fullband 20 ms");
            *p.lock().unwrap() += 1;
        }),
        Box::new(move |line| l.lock().unwrap().push(line.to_string())),
    );
    // Something must play for loopback to hand anything out: two seconds of digital silence,
    // which keeps the device running without a sound in the room.
    play_silence(std::time::Duration::from_secs(2));
    drop(capture);
    let logs = logs.lock().unwrap();
    println!("{} packets in 2 s; log: {:?}", packets.lock().unwrap(), *logs);
    assert!(logs.iter().any(|l| l.starts_with("sound capture: ") && l.contains("Hz")), "the device opened");
    assert!(*packets.lock().unwrap() >= 50, "about one packet per 20 ms while the device plays");
}
/// Plays zeros on the default output device for `d`.
fn play_silence(d: std::time::Duration) {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let dev = e.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).unwrap();
        let fmt = client.GetMixFormat().unwrap();
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, fmt, None).unwrap();
        let render: IAudioRenderClient = client.GetService().unwrap();
        let size = client.GetBufferSize().unwrap();
        client.Start().unwrap();
        let end = std::time::Instant::now() + d;
        while std::time::Instant::now() < end {
            let free = size - client.GetCurrentPadding().unwrap();
            if free > 0 {
                let _ = render.GetBuffer(free).unwrap();
                render.ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32).unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        client.Stop().unwrap();
        CoTaskMemFree(Some(fmt as *const _));
    }
}