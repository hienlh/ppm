//! The viewer's "Show desktop" message: what reaches the host, and what the viewer is told, without
//! ever minimising a real window (the backend here only counts calls).
use super::*;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};

struct CountingBackend {
    available: bool,
    input: bool,
    outcome: Result<(), String>,
    calls: AtomicU32,
}

impl CountingBackend {
    fn new(available: bool, input: bool, outcome: Result<(), String>) -> Arc<Self> {
        Arc::new(Self { available, input, outcome, calls: AtomicU32::new(0) })
    }
    fn calls(&self) -> u32 {
        self.calls.load(AtomicOrdering::SeqCst)
    }
}

impl HostBackend for CountingBackend {
    fn show_desktop_available(&self) -> bool { self.available }
    fn show_desktop(&self) -> Result<(), String> {
        self.calls.fetch_add(1, AtomicOrdering::SeqCst);
        self.outcome.clone()
    }
    fn input_available(&self) -> bool { self.input }
    fn detect_session(&self) -> Option<LinuxSession> { panic!("not used") }
    fn probe_x11(&self, _: &str) -> host::X11Probe { panic!("not used") }
    fn list_displays(&self) -> Vec<RemoteDisplay> { panic!("not used") }
    fn uinput_writable(&self) -> bool { panic!("not used") }
    fn probe_gst_elements(&self) -> backend::BoxFuture<'_, backend::GstElements> { panic!("not used") }
    fn start_wayland_portal(&self, _: &std::path::Path, _: bool) -> backend::BoxFuture<'_, Result<PortalHandle, String>> { panic!("not used") }
    fn inject_pointer(&self, _: f64, _: f64, _: Option<&str>, _: Option<bool>, _: Option<&RemoteDisplay>) -> Result<(), String> { panic!("not used") }
    fn inject_wheel(&self, _: f64) -> Result<(), String> { panic!("not used") }
    fn inject_key(&self, _: &str, _: bool) -> Result<bool, String> { panic!("not used") }
    fn inject_text(&self, _: &str) -> Result<bool, String> { panic!("not used") }
    fn release_all_modifiers(&self) -> Result<(), String> { Ok(()) }
    fn release_input(&self) {}
    fn engage_privacy(&self) -> Result<PrivacyGuard, String> { panic!("not used") }
    fn list_resolutions(&self) -> host::HostResolutions { panic!("not used") }
    fn set_resolution(&self, _: &str) -> backend::SetResolutionResult { panic!("not used") }
}

/// A session over `backend` whose control messages can be read back.
fn session_over(backend: Arc<CountingBackend>) -> (Arc<RemoteDesktopSession>, mpsc::UnboundedReceiver<OutboundControl>) {
    let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
    let (frame_tx, _frame_rx) = mpsc::channel(2);
    let ws = RemoteDesktopSocketHandle {
        ctrl_tx,
        frame_tx,
        queued_bytes: Arc::new(AtomicUsize::new(0)),
        closed: Arc::new(AtomicBool::new(false)),
    };
    let mut session = tests::test_session(ws, 0);
    Arc::get_mut(&mut session).unwrap().backend = backend;
    (session, ctrl_rx)
}

fn next_message(rx: &mut mpsc::UnboundedReceiver<OutboundControl>) -> Option<Value> {
    match rx.try_recv() {
        Ok(OutboundControl::Text(t)) => Some(serde_json::from_str(&t).unwrap()),
        _ => None,
    }
}

const ASK: &str = r#"{"type":"showDesktop"}"#;

#[tokio::test]
async fn a_host_that_can_minimise_does_it_once_and_says_so() {
    let backend = CountingBackend::new(true, true, Ok(()));
    let (session, mut rx) = session_over(backend.clone());
    session.handle_message(ASK).await;
    assert_eq!(backend.calls(), 1);
    assert_eq!(next_message(&mut rx), Some(json!({ "type": "showDesktop", "ok": true })));
}

#[tokio::test]
async fn a_host_without_the_feature_is_never_asked_and_the_viewer_is_told_why() {
    let backend = CountingBackend::new(false, true, Ok(()));
    let (session, mut rx) = session_over(backend.clone());
    session.handle_message(ASK).await;
    assert_eq!(backend.calls(), 0);
    let reply = next_message(&mut rx).expect("the viewer always gets an answer");
    assert_eq!((reply["type"].clone(), reply["ok"].clone()), (json!("showDesktop"), json!(false)));
    assert!(reply["error"].as_str().unwrap().contains("not available"));
}

#[tokio::test]
async fn without_input_rights_on_the_host_nothing_is_minimised() {
    let backend = CountingBackend::new(true, false, Ok(()));
    let (session, mut rx) = session_over(backend.clone());
    session.handle_message(ASK).await;
    assert_eq!(backend.calls(), 0);
    assert_eq!(next_message(&mut rx).unwrap()["ok"], false);
}

#[tokio::test]
async fn a_failure_on_the_host_reaches_the_viewer_in_its_own_words() {
    let backend = CountingBackend::new(true, true, Err("The taskbar is not running on this PC.".into()));
    let (session, mut rx) = session_over(backend.clone());
    session.handle_message(ASK).await;
    assert_eq!(backend.calls(), 1);
    assert_eq!(
        next_message(&mut rx),
        Some(json!({ "type": "showDesktop", "ok": false, "error": "The taskbar is not running on this PC." }))
    );
}

#[tokio::test]
async fn a_closed_session_minimises_nothing_and_answers_nobody() {
    let backend = CountingBackend::new(true, true, Ok(()));
    let (session, mut rx) = session_over(backend.clone());
    session.close("test");
    while rx.try_recv().is_ok() {}
    session.handle_message(ASK).await;
    assert_eq!(backend.calls(), 0);
    assert_eq!(next_message(&mut rx), None);
}

#[tokio::test]
async fn the_hub_knows_whether_someone_is_watching() {
    let hub = RemoteDesktopSessionHub::default();
    assert!(!hub.has_open_session());
    let (session, _rx) = session_over(CountingBackend::new(true, true, Ok(())));
    *hub.active.lock().unwrap() = Some(session.clone());
    assert!(hub.has_open_session());
    session.close("test");
    assert!(!hub.has_open_session());
}
