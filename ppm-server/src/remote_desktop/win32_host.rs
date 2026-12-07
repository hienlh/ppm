//! Windows-only checklist rows (`remote-desktop-win32-host.ts`): is PPM's session attached to anything
//! that draws, and does Windows have a display to capture at all. Every Windows call goes through
//! `WindowsHostApi`, so the rows are built by pure functions that tests drive with a fake host.

use super::host::{RemoteDisplay, WIN_DISPLAY_ID};
use super::win32_session::{WindowsConnectState, WindowsSessionInfo};
use super::win32_session_row::{windows_session_row, SessionRowHelper};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};

pub(crate) trait WindowsHostApi: Send + Sync {
    /// PPM's own Windows session, or None when Windows would not say.
    fn session(&self) -> Option<WindowsSessionInfo>;
    /// The monitors Windows has right now (physical, dummy plug or virtual).
    fn displays(&self) -> Vec<RemoteDisplay>;
    fn helper(&self) -> BoxFuture<'_, SessionRowHelper>;
    /// Whether the helper's virtual display is one of this session's screens right now.
    fn virtual_display_attached(&self) -> bool;
    /// Monitors of the PC's own, by the helper's definition; None when it cannot be read.
    fn hardware_monitors(&self) -> BoxFuture<'_, Option<u32>>;
}

pub(crate) struct WindowsHostSnapshot {
    pub session: Option<WindowsSessionInfo>,
    pub display_count: usize,
    pub helper: SessionRowHelper,
    /// The only screen is Windows' stand-in for a PC with no monitor; its size. None otherwise.
    pub fallback: Option<(u32, u32)>,
}

/// Windows' fallback screen: a session at the console of a PC with no monitor of its own still has a
/// 1024x768 stand-in the GPU draws. It is that screen when the session is at the console, it has
/// screens, the virtual display is not one of them, and the PC has no monitor by the helper's own
/// definition.
pub(crate) fn is_fallback_screen(
    session: Option<&WindowsSessionInfo>,
    display_count: usize,
    helper: &SessionRowHelper,
    virtual_display_attached: bool,
    hardware_monitors: Option<u32>,
) -> bool {
    session.is_some_and(|s| s.is_console && s.state == WindowsConnectState::Active)
        && display_count > 0
        && helper.usable
        && helper.virtual_display
        && !virtual_display_attached
        && hardware_monitors == Some(0)
}

pub(crate) async fn snapshot_windows_host(host: &dyn WindowsHostApi) -> WindowsHostSnapshot {
    let session = host.session();
    // A disconnected session's monitor list means nothing, so it is not read at all in that state.
    let displays = if session.as_ref().is_some_and(|s| s.state == WindowsConnectState::Disconnected) { Vec::new() } else { host.displays() };
    let display_count = displays.len();
    // The helper is only worth asking about when a row could offer one of its actions.
    let helper = match &session {
        Some(s) if s.state == WindowsConnectState::Disconnected || display_count == 0 || s.is_console => host.helper().await,
        _ => SessionRowHelper::default(),
    };
    let mut snapshot = WindowsHostSnapshot { session, display_count, helper, fallback: None };
    // The cheap checks first: the monitor count starts a PowerShell (cached).
    let s = snapshot.session.as_ref();
    if is_fallback_screen(s, display_count, &snapshot.helper, false, Some(0))
        && !host.virtual_display_attached()
        && is_fallback_screen(s, display_count, &snapshot.helper, false, host.hardware_monitors().await)
    {
        snapshot.fallback = Some((displays[0].width, displays[0].height));
    }
    snapshot
}

/// The two rows, in the order a user has to fix them. No session information → no rows; a
/// disconnected session → only the session row.
pub(crate) fn windows_host_requirements(snapshot: &WindowsHostSnapshot) -> Vec<Value> {
    let Some(session) = &snapshot.session else { return Vec::new() };
    let mut rows = vec![windows_session_row(session, &snapshot.helper)];
    if session.state == WindowsConnectState::Disconnected {
        return rows;
    }
    if let Some((w, h)) = snapshot.fallback {
        let size = format!("{w}x{h}");
        rows.push(json!({
            "id": WIN_DISPLAY_ID,
            "ok": false,
            "gates": "choice",
            "title": format!("Windows' fallback screen ({size})"),
            "detail": format!("No monitor is plugged into this PC, so Windows is showing a stand-in screen at {size}. \
                Turn on the virtual display for 1920x1080, or continue at this size."),
            "actions": [
                { "kind": "host", "label": "Turn on virtual display (1920x1080)", "action": "display-on" },
                { "kind": "continue", "label": format!("Continue at {size}") },
            ],
        }));
        return rows;
    }
    let virtual_display = snapshot.helper.usable && snapshot.helper.virtual_display;
    let tail = if virtual_display {
        "PPM can turn on a virtual display for this session; it turns it off again when the session ends."
    } else {
        "Plug in a monitor or an HDMI/DisplayPort dummy plug, or set up the headless helper in \
         Settings → Remote Desktop, which adds a virtual display PPM turns on only while you are connected."
    };
    let actions = if virtual_display { json!([{ "kind": "host", "label": "Turn on virtual display", "action": "display-on" }]) } else { json!([]) };
    rows.push(json!({
        "id": WIN_DISPLAY_ID,
        "ok": snapshot.display_count > 0,
        "gates": "video",
        "title": "A display to capture",
        "detail": format!("Windows reports no display on this PC (no monitor is plugged in), so there is nothing to capture. {tail}"),
        "actions": actions,
    }));
    rows
}

/// The real host: this process's session, the monitor list, the helper's status.
#[cfg(windows)]
pub(crate) struct RealWindowsHost<'a> {
    pub helper: &'a super::win32_helper::service::HelperService,
}

#[cfg(windows)]
impl WindowsHostApi for RealWindowsHost<'_> {
    fn session(&self) -> Option<WindowsSessionInfo> {
        super::win32_session::read_windows_session()
    }
    fn displays(&self) -> Vec<RemoteDisplay> {
        super::displays_win32::list_windows_displays()
    }
    fn helper(&self) -> BoxFuture<'_, SessionRowHelper> {
        Box::pin(async move {
            let v = self.helper.view().await;
            SessionRowHelper {
                usable: v.usable,
                installed: v.installed,
                outdated: v.outdated,
                too_old: v.too_old,
                other_user: v.other_user,
                virtual_display: v.virtual_display,
            }
        })
    }
    fn virtual_display_attached(&self) -> bool {
        super::win32_helper::display_mode::is_virtual_display_attached()
    }
    fn hardware_monitors(&self) -> BoxFuture<'_, Option<u32>> {
        Box::pin(self.helper.hardware_monitor_count())
    }
}

#[cfg(test)]
mod tests {
    //! Port of `remote-desktop-win32-host.test.ts`.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn display(width: u32, height: u32) -> RemoteDisplay {
        RemoteDisplay { id: r"\\.\DISPLAY1".into(), label: "Display 1".into(), primary: true, x: 0, y: 0, width, height, capture_index: 0 }
    }
    fn session(id: u32, state: WindowsConnectState, is_console: bool) -> Option<WindowsSessionInfo> {
        Some(WindowsSessionInfo { session_id: id, state, is_console })
    }

    /// A pretend host; reading the monitor list and the monitor count are counted.
    struct Fake {
        session: Option<WindowsSessionInfo>,
        displays: Vec<RemoteDisplay>,
        helper: SessionRowHelper,
        attached: bool,
        monitors: Option<u32>,
        display_reads: AtomicUsize,
        monitor_queries: AtomicUsize,
    }
    fn fake(session: Option<WindowsSessionInfo>, displays: Vec<RemoteDisplay>, usable: bool) -> Fake {
        Fake {
            session,
            displays,
            helper: SessionRowHelper { usable, ..Default::default() },
            attached: false,
            monitors: Some(1),
            display_reads: AtomicUsize::new(0),
            monitor_queries: AtomicUsize::new(0),
        }
    }
    /// A headless Windows 11 host right after its session came to the console with the virtual display off.
    fn fallback() -> Fake {
        let mut f = fake(session(2, WindowsConnectState::Active, true), vec![display(1024, 768)], true);
        f.helper.virtual_display = true;
        f.monitors = Some(0);
        f
    }
    impl WindowsHostApi for Fake {
        fn session(&self) -> Option<WindowsSessionInfo> {
            self.session.clone()
        }
        fn displays(&self) -> Vec<RemoteDisplay> {
            self.display_reads.fetch_add(1, Ordering::SeqCst);
            self.displays.clone()
        }
        fn helper(&self) -> BoxFuture<'_, SessionRowHelper> {
            let h = self.helper.clone();
            Box::pin(async move { h })
        }
        fn virtual_display_attached(&self) -> bool {
            self.attached
        }
        fn hardware_monitors(&self) -> BoxFuture<'_, Option<u32>> {
            self.monitor_queries.fetch_add(1, Ordering::SeqCst);
            let m = self.monitors;
            Box::pin(async move { m })
        }
    }
    async fn rows(host: &Fake) -> Vec<Value> {
        windows_host_requirements(&snapshot_windows_host(host).await)
    }
    fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
        rows.iter().find(|r| r["id"] == id).expect("row")
    }

    #[tokio::test]
    async fn the_fallback_screen_asks_for_a_better_display_or_its_own_size() {
        let r = rows(&fallback()).await;
        let d = row(&r, WIN_DISPLAY_ID);
        assert_eq!((d["ok"].clone(), d["gates"].clone()), (json!(false), json!("choice")));
        assert_eq!(d["title"], "Windows' fallback screen (1024x768)");
        assert_eq!(
            d["actions"],
            json!([
                { "kind": "host", "label": "Turn on virtual display (1920x1080)", "action": "display-on" },
                { "kind": "continue", "label": "Continue at 1024x768" },
            ])
        );
    }

    #[tokio::test]
    async fn not_the_fallback_with_a_monitor_an_attached_display_no_answer_no_driver_or_off_console() {
        let tweaks: [fn(&mut Fake); 5] = [
            |f| f.monitors = Some(1),
            |f| f.monitors = None,
            |f| f.attached = true,
            |f| f.helper.virtual_display = false,
            |f| f.session = session(2, WindowsConnectState::Active, false),
        ];
        for t in tweaks {
            let mut f = fallback();
            t(&mut f);
            assert_ne!(row(&rows(&f).await, WIN_DISPLAY_ID)["gates"], "choice");
        }
    }

    #[tokio::test]
    async fn no_monitor_query_when_a_cheap_check_already_rules_it_out() {
        let f = fake(session(2, WindowsConnectState::Active, false), vec![display(1920, 1080)], true);
        snapshot_windows_host(&f).await;
        assert_eq!(f.monitor_queries.load(Ordering::SeqCst), 0);
        let mut f = fallback();
        f.attached = true;
        snapshot_windows_host(&f).await;
        assert_eq!(f.monitor_queries.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_helper_offers_reattach_and_the_virtual_display() {
        let f = fake(session(2, WindowsConnectState::Disconnected, false), vec![], true);
        let r = rows(&f).await;
        assert_eq!(r[0]["actions"], json!([{ "kind": "host", "label": "Bring session back", "action": "reattach" }]));
        assert!(r[0]["warning"].as_str().unwrap().contains("unlocked"));

        let mut f = fake(session(1, WindowsConnectState::Active, true), vec![], true);
        f.helper.virtual_display = true;
        let r = rows(&f).await;
        let d = row(&r, WIN_DISPLAY_ID);
        assert_eq!(d["actions"], json!([{ "kind": "host", "label": "Turn on virtual display", "action": "display-on" }]));
        assert!(d["detail"].as_str().unwrap().contains("turns it off again when the session ends"));

        let f = fake(session(2, WindowsConnectState::Disconnected, false), vec![], false);
        let r = rows(&f).await;
        assert_eq!(r[0]["actions"], json!([]));
        assert!(r[0].get("warning").is_none());
        assert!(r[0]["steps"][0].as_str().unwrap().contains("Settings → Remote Desktop"));

        let mut f = fake(session(2, WindowsConnectState::Disconnected, false), vec![], true);
        f.helper = SessionRowHelper { usable: true, installed: true, outdated: true, too_old: false, other_user: false, virtual_display: true };
        let r = rows(&f).await;
        assert_eq!(r[0]["actions"], json!([{ "kind": "host", "label": "Bring session back", "action": "reattach" }]));
        assert!(r[0]["safety"].as_str().unwrap().contains("optional"));
    }

    #[tokio::test]
    async fn rows_for_each_session_state() {
        let r = rows(&fake(session(1, WindowsConnectState::Active, true), vec![display(1920, 1080)], false)).await;
        let got: Vec<(Value, Value, Value)> = r.iter().map(|r| (r["id"].clone(), r["ok"].clone(), r["gates"].clone())).collect();
        assert_eq!(got, [(json!(WIN_SESSION_ID_ROW), json!(true), json!("video")), (json!(WIN_DISPLAY_ID), json!(true), json!("video"))]);

        let r = rows(&fake(session(2, WindowsConnectState::Active, false), vec![display(1920, 1080)], false)).await;
        assert_eq!(r[0]["ok"], true, "an RDP-connected session counts as on screen");

        let r = rows(&fake(session(1, WindowsConnectState::Active, true), vec![], false)).await;
        assert_eq!(row(&r, WIN_SESSION_ID_ROW)["ok"], true);
        assert_eq!(row(&r, WIN_DISPLAY_ID)["ok"], false);
        assert!(row(&r, WIN_DISPLAY_ID)["detail"].as_str().unwrap().contains("dummy plug"));

        let f = fake(session(2, WindowsConnectState::Disconnected, false), vec![display(1920, 1080)], false);
        let r = rows(&f).await;
        assert_eq!(r.len(), 1);
        assert_eq!((r[0]["id"].clone(), r[0]["ok"].clone()), (json!(WIN_SESSION_ID_ROW), json!(false)));
        let detail = r[0]["detail"].as_str().unwrap();
        assert!(detail.contains("#2") && detail.contains("Remote Desktop (RDP)"));
        assert_eq!(f.display_reads.load(Ordering::SeqCst), 0);

        assert!(rows(&fake(None, vec![], false)).await.is_empty());
    }

    const WIN_SESSION_ID_ROW: &str = super::super::host::WIN_SESSION_ID;
}
