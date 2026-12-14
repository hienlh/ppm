//! Exercise the shared Windows/X11 input dispatcher without touching the host desktop.
use super::*;
use std::sync::mpsc as blocking;

struct GatedTextBackend {
    started: Notify,
    release: Mutex<blocking::Receiver<()>>,
    events: Mutex<Vec<String>>,
}

impl HostBackend for GatedTextBackend {
    fn input_available(&self) -> bool { true }
    fn inject_text(&self, text: &str) -> Result<bool, String> {
        self.events.lock().unwrap().push("text-start".into());
        self.started.notify_one();
        // A bounded wait also releases the blocking worker if an assertion panics.
        self.release.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        self.events.lock().unwrap().push(format!("text:{text}"));
        Ok(true)
    }
    fn inject_key(&self, code: &str, down: bool) -> Result<bool, String> {
        self.events.lock().unwrap().push(format!("key:{code}:{down}"));
        Ok(true)
    }
    fn detect_session(&self) -> Option<LinuxSession> { panic!("not used") }
    fn probe_x11(&self, _: &str) -> host::X11Probe { panic!("not used") }
    fn list_displays(&self) -> Vec<RemoteDisplay> { panic!("not used") }
    fn uinput_writable(&self) -> bool { panic!("not used") }
    fn probe_gst_elements(&self) -> backend::BoxFuture<'_, backend::GstElements> { panic!("not used") }
    fn start_wayland_portal(&self, _: &std::path::Path, _: bool) -> backend::BoxFuture<'_, Result<PortalHandle, String>> { panic!("not used") }
    fn inject_pointer(&self, _: f64, _: f64, _: Option<&str>, _: Option<bool>, _: Option<&RemoteDisplay>) -> Result<(), String> { panic!("not used") }
    fn inject_wheel(&self, _: f64) -> Result<(), String> { panic!("not used") }
    fn release_all_modifiers(&self) -> Result<(), String> { Ok(()) }
    fn release_input(&self) {}
    fn engage_privacy(&self) -> Result<PrivacyGuard, String> { panic!("not used") }
    fn list_resolutions(&self) -> host::HostResolutions { panic!("not used") }
    fn set_resolution(&self, _: &str) -> backend::SetResolutionResult { panic!("not used") }
}

#[tokio::test]
async fn slow_unicode_text_finishes_before_the_next_backspace() {
    let (release, wait) = blocking::channel();
    let backend = Arc::new(GatedTextBackend {
        started: Notify::new(),
        release: Mutex::new(wait),
        events: Mutex::new(Vec::new()),
    });
    let mut session = tests::test_session(tests::quiet_ws(), 0);
    Arc::get_mut(&mut session).unwrap().backend = backend.clone();

    // Match the WebSocket receive loop: await each message, including the blocking
    // injector's completion. Both OS backends implement this same HostBackend contract.
    let input = async {
        session.handle_message(r#"{"type":"text","text":"Việt"}"#).await;
        session.handle_message(r#"{"type":"key","code":"Backspace","down":true}"#).await;
        session.handle_message(r#"{"type":"key","code":"Backspace","down":false}"#).await;
    };
    tokio::pin!(input);
    tokio::select! {
        biased;
        _ = &mut input => panic!("input returned before the text injector finished"),
        _ = backend.started.notified() => {}
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("text injector never started"),
    }
    assert_eq!(*backend.events.lock().unwrap(), ["text-start"]);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), input).await.unwrap();
    assert_eq!(*backend.events.lock().unwrap(), [
        "text-start", "text:Việt", "key:Backspace:true", "key:Backspace:false",
    ]);
}
