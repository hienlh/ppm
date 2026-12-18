//! `remote_desktop_show_desktop`: minimise every window on the PC the PPM server runs on, so a window
//! running as administrator stops swallowing the Remote Desktop viewer's input.
//!
//! It changes what the person at the PC sees, so it waits for a concrete card, Full mode included,
//! unless the person is watching this PC through PPM's own Remote Desktop viewer right now: then they
//! see it happen and can press the viewer's own button anyway. The model cannot supply approval text.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::fact;
use super::settings_write::{not_approved, Refusal};
use crate::Server;
use serde_json::{json, Value};

pub(crate) const TOOLS: &[&str] = &["remote_desktop_show_desktop"];
const ALWAYS: &str = "Showing the desktop minimises every window on your PC, and nobody is watching it through Remote Desktop right now.";

fn card_summary() -> Value {
    json!({"headline": "Show the desktop on this PC", "facts": [
        fact("What happens", "Every open window is minimised, like pressing Win+D", None),
        fact("Why", "A window running as administrator is in front and ignores remote input", None),
    ], "warning": "Nothing is closed or saved; the windows stay on the taskbar."})
}

fn ask() -> Ask {
    Ask { tool: "remote_desktop_show_desktop", input: json!({}), summary: card_summary(),
        connection_id: None, touches_private: false, always_ask: Some(ALWAYS.into()) }
}

/// Whether the tool may run without a card: only while someone is watching through the viewer.
pub(crate) fn needs_card(viewer_open: bool) -> bool {
    !viewer_open
}

pub(crate) async fn call(s: &Server, session: &str, tool: &str, _args: Value) -> Result<Value, Refusal> {
    if tool != "remote_desktop_show_desktop" {
        return Err(Refusal::Text("Unknown Remote Desktop tool".into()));
    }
    let backend = &s.remote_desktop.backend;
    if !backend.show_desktop_available() {
        return Err(Refusal::Text("Show desktop is only available on a Windows host.".into()));
    }
    let viewer_open = s.remote_desktop.hub.has_open_session();
    if needs_card(viewer_open) {
        let owner_at_approval = s.token.get();
        let verdict = broker::request(s, super::ASSISTANT_PROJECT, session, ask()).await;
        // Auto approval is rejected even if a future broker policy changes.
        if !matches!(verdict, Verdict::Approved { auto: false }) {
            return Err(not_approved("show the desktop on this PC", &verdict));
        }
        if !s.token.is(Some(&owner_at_approval)) {
            return Err(Refusal::Text("PPM owner authentication changed; ask again with a new card".into()));
        }
    }
    log_info!("remote-desktop", "show desktop requested by the Assistant (viewer open: {viewer_open})");
    let backend = backend.clone();
    tokio::task::spawn_blocking(move || backend.show_desktop())
        .await
        .map_err(|e| Refusal::Text(format!("show desktop task failed: {e}")))?
        .map_err(Refusal::Text)?;
    Ok(json!({"outcome": "shown", "summary": "Every window on the PC was minimised."}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_for_a_card_unless_the_person_is_in_the_viewer() {
        assert!(needs_card(false));
        assert!(!needs_card(true));
    }

    #[test]
    fn without_the_viewer_even_full_mode_cannot_skip_the_card() {
        let ask = ask();
        let action = super::super::full_mode::FullModeAction { tool: ask.tool, input: &ask.input, connection_id: None,
            touches_private: false, always_ask: ask.always_ask.as_deref() };
        let verdict = super::super::full_mode::FullMode::default()
            .verdict("owner", true, Some(super::super::full_mode::TurnOrigin::Ws), &action, &Default::default(), 0);
        assert!(matches!(verdict, super::super::full_mode::Verdict::Ask(_)));
    }

    #[test]
    fn the_card_says_what_happens_and_that_nothing_is_closed() {
        let s = card_summary();
        assert!(s["facts"][0]["value"].as_str().unwrap().contains("minimised"));
        assert!(s["warning"].as_str().unwrap().contains("Nothing is closed"));
    }
}
