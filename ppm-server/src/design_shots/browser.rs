//! Headless Chromium-family browser discovery and launch for `design_screenshot`
//! (`src/services/design/shots/headless-browser.ts`).
use crate::web_browser::cdp::{connect_ws_cdp, CdpConnection};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::process::{Child, Command};

pub(crate) const NO_BROWSER_MESSAGE: &str =
    "No Chrome, Edge or Chromium was found on the machine PPM runs on, so PPM cannot render the design to PNG. Install one, or set PPM_HEADLESS_BROWSER to its path.";

const START_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(unix)]
const PIPE_HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const KILL_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const PROFILE_REMOVE_TIMEOUT: Duration = Duration::from_secs(3);
const PROFILE_REMOVE_POLL: Duration = Duration::from_millis(50);
const SYNC_EXIT_POLL: Duration = Duration::from_millis(25);

const PATH_NAMES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
];

fn platform_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        for key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
            let Some(root) = std::env::var_os(key).filter(|v| !v.is_empty()) else {
                continue;
            };
            let root = PathBuf::from(root);
            out.push(root.join("Microsoft").join("Edge").join("Application").join("msedge.exe"));
            out.push(root.join("Google").join("Chrome").join("Application").join("chrome.exe"));
            out.push(root.join("Chromium").join("Application").join("chrome.exe"));
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
        ]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// The browser binary to use, or `None` when this machine has none PPM knows how to find.
pub(crate) fn find_headless_browser() -> Option<PathBuf> {
    let override_var = std::env::var("PPM_HEADLESS_BROWSER").ok();
    find_headless_browser_with_override(override_var.as_deref())
}

pub(crate) fn find_headless_browser_with_override(override_var: Option<&str>) -> Option<PathBuf> {
    if let Some(named) = override_var.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(named);
        return path.exists().then_some(path);
    }
    for cand in platform_candidates() {
        if cand.exists() {
            return Some(cand);
        }
    }
    for name in PATH_NAMES {
        if let Some(found) = crate::storage::platform_win::which_in_path(name, None) {
            return Some(found);
        }
    }
    None
}

fn base_args() -> Vec<String> {
    #[allow(unused_mut)]
    let mut args = vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--hide-scrollbars".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-background-networking".to_owned(),
        "--mute-audio".to_owned(),
        // The profile is thrown away after each capture, so its cookie key has nothing to keep: hold it inside Chrome
        // rather than in the macOS keychain or a Linux desktop keyring, either of which can put a dialog in front of
        // whoever sits at the host ("Keychain Not Found" under a scratch `HOME`, ppm/291).
        "--use-mock-keychain".to_owned(),
        "--password-store=basic".to_owned(),
    ];
    #[cfg(unix)]
    if rustix::process::getuid().is_root() {
        args.push("--no-sandbox".to_owned());
    }
    args
}

#[derive(Clone, Copy)]
enum KillMode {
    GracefulThenKill,
    KillNow,
    AlreadyKilled,
}

enum OwnedChild {
    Process(Child),
    #[cfg(test)]
    Mock(test_support::MockChild),
}

impl OwnedChild {
    fn id(&self) -> Option<u32> {
        match self {
            Self::Process(c) => c.id(),
            #[cfg(test)]
            Self::Mock(_) => Some(0),
        }
    }

    fn try_has_exited(&mut self) -> bool {
        match self {
            Self::Process(c) => matches!(c.try_wait(), Ok(Some(_))),
            #[cfg(test)]
            Self::Mock(m) => m.has_exited(),
        }
    }

    fn try_wait_exit_code(&mut self) -> Option<Option<i32>> {
        match self {
            Self::Process(c) => match c.try_wait() {
                Ok(Some(status)) => Some(status.code()),
                _ => None,
            },
            #[cfg(test)]
            Self::Mock(m) => m.has_exited().then_some(Some(0)),
        }
    }

    fn start_kill(&mut self) -> std::io::Result<()> {
        match self {
            Self::Process(c) => c.start_kill(),
            #[cfg(test)]
            Self::Mock(m) => m.start_kill(),
        }
    }

    async fn wait_exit(&mut self) -> std::io::Result<()> {
        match self {
            Self::Process(c) => c.wait().await.map(|_| ()),
            #[cfg(test)]
            Self::Mock(m) => m.wait_exit().await,
        }
    }
}

/// Owns the spawned browser process and its temporary `--user-data-dir` from creation through
/// completed teardown. Dropping it at any point (error, panic, or async cancellation) keeps
/// ownership of both child and profile in a cleanup routine that waits for confirmed child exit
/// before removing the temporary profile directory (with retries for transient file locks, such
/// as Windows handles released as the process terminates) and reports any persistent deletion
/// failure rather than letting `TempDir::drop` silently discard it.
struct OwnedBrowserResources {
    child: Option<OwnedChild>,
    profile: Option<tempfile::TempDir>,
    #[cfg(test)]
    hooks: Option<test_support::CleanupTestHooks>,
}

impl OwnedBrowserResources {
    fn new(profile: tempfile::TempDir) -> Self {
        Self {
            child: None,
            profile: Some(profile),
            #[cfg(test)]
            hooks: None,
        }
    }

    fn profile_path(&self) -> &Path {
        self.profile
            .as_ref()
            .expect("temporary browser profile still owned")
            .path()
    }

    fn timeouts(&self) -> (Duration, Duration, Duration, Duration) {
        #[cfg(test)]
        if let Some(h) = self.hooks.as_ref() {
            return (
                h.graceful_timeout,
                h.kill_timeout,
                h.remove_timeout,
                h.remove_poll,
            );
        }
        (
            GRACEFUL_EXIT_TIMEOUT,
            KILL_EXIT_TIMEOUT,
            PROFILE_REMOVE_TIMEOUT,
            PROFILE_REMOVE_POLL,
        )
    }

    async fn cleanup(&mut self, mode: KillMode) {
        let (graceful_timeout, kill_timeout, remove_timeout, remove_poll) = self.timeouts();
        let mut exit_err: Option<String> = None;
        if let Some(child) = self.child.as_mut() {
            if !stop_child_bounded(child, mode, graceful_timeout, kill_timeout).await {
                exit_err = Some(format!(
                    "browser child (pid {:?}) did not confirm exit within teardown deadline",
                    child.id()
                ));
            }
        }
        // Child has confirmed exit (or hit the bounded kill deadline); release the process handle
        // before attempting to delete the profile directory.
        self.child = None;

        let mut remove_err: Option<String> = None;
        if let Some(profile) = self.profile.as_ref() {
            let path = profile.path().to_path_buf();
            #[cfg(test)]
            let custom_remove = self.hooks.as_ref().and_then(|h| h.remove_fn.clone());
            let res = remove_profile_dir_with_retry(&path, remove_timeout, remove_poll, |p| {
                let p = p.to_path_buf();
                #[cfg(test)]
                let custom = custom_remove.clone();
                async move {
                    #[cfg(test)]
                    if let Some(f) = custom {
                        return f(&p);
                    }
                    tokio::fs::remove_dir_all(p).await
                }
            })
            .await;
            if let Some(profile) = self.profile.take() {
                if let Err(err) = finish_profile_tempdir(profile, &path, res) {
                    remove_err = Some(err);
                }
            }
        }

        let outcome = combine_teardown_outcome(exit_err, remove_err);
        #[cfg(test)]
        if let Some(tx) = self.hooks.as_mut().and_then(|h| h.on_done.take()) {
            let _ = tx.send(outcome);
        }
        #[cfg(not(test))]
        let _ = outcome;
    }
}

impl Drop for OwnedBrowserResources {
    fn drop(&mut self) {
        let mut child = self.child.take();
        let profile = self.profile.take();
        #[cfg(test)]
        let hooks = self.hooks.take();
        if child.is_none() && profile.is_none() {
            return;
        }

        // Request termination immediately (non-blocking) while keeping ownership of both child and
        // profile until confirmed exit and profile deletion complete.
        let mut kill_mode = KillMode::KillNow;
        if let Some(c) = child.as_mut() {
            if c.try_has_exited() {
                child = None;
            } else if c.start_kill().is_ok() {
                kill_mode = KillMode::AlreadyKilled;
            }
        }

        if child.is_none() && profile.is_none() {
            #[cfg(test)]
            if let Some(tx) = hooks.and_then(|h| h.on_done) {
                let _ = tx.send(Ok(()));
            }
            return;
        }

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                teardown_owned_resources(
                    child,
                    profile,
                    kill_mode,
                    #[cfg(test)]
                    hooks,
                )
                .await;
            });
        } else {
            teardown_owned_resources_sync(
                child,
                profile,
                kill_mode,
                #[cfg(test)]
                hooks,
            );
        }
    }
}

pub(crate) struct HeadlessBrowser {
    pub(crate) cdp: Arc<CdpConnection>,
    owned: OwnedBrowserResources,
    close_sent: bool,
    closed: bool,
}

impl HeadlessBrowser {
    /// Stops the browser and removes its temporary profile; never fails.
    ///
    /// Cancellation-safe: `closed` is set only after teardown finishes, so cancelling while
    /// awaiting `Browser.close`, child exit, or profile removal still triggers `Drop` cleanup.
    pub(crate) async fn close(&mut self) {
        if self.closed {
            return;
        }
        if !self.close_sent {
            self.close_sent = true;
            let _ = self
                .cdp
                .send_timeout("Browser.close", json!({}), None, Duration::from_secs(3))
                .await;
        }
        self.cdp.close();
        self.owned.cleanup(KillMode::GracefulThenKill).await;
        self.closed = true;
    }
}

impl Drop for HeadlessBrowser {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.cdp.close();
        // `self.owned` drops immediately afterwards, handing child + TempDir to cleanup through
        // confirmed child exit and retryable profile removal.
    }
}

async fn stop_child_bounded(
    child: &mut OwnedChild,
    mode: KillMode,
    graceful_timeout: Duration,
    kill_timeout: Duration,
) -> bool {
    if child.try_has_exited() {
        return true;
    }
    if matches!(mode, KillMode::GracefulThenKill)
        && matches!(
            tokio::time::timeout(graceful_timeout, child.wait_exit()).await,
            Ok(Ok(()))
        )
    {
        return true;
    }
    if !matches!(mode, KillMode::AlreadyKilled) {
        if let Err(err) = child.start_kill() {
            if child.try_has_exited() {
                return true;
            }
            log_warn!("design-shots", "failed to request browser termination: {err}");
        }
    }
    match tokio::time::timeout(kill_timeout, child.wait_exit()).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) | Err(_) => child.try_has_exited(),
    }
}

fn stop_child_bounded_sync(
    child: &mut OwnedChild,
    mode: KillMode,
    kill_timeout: Duration,
) -> bool {
    if child.try_has_exited() {
        return true;
    }
    if !matches!(mode, KillMode::AlreadyKilled) {
        if let Err(err) = child.start_kill() {
            if child.try_has_exited() {
                return true;
            }
            log_warn!("design-shots", "failed to request browser termination: {err}");
        }
    }
    let deadline = std::time::Instant::now() + kill_timeout;
    loop {
        if child.try_has_exited() {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(SYNC_EXIT_POLL.min(deadline - now));
    }
}

async fn remove_profile_dir_with_retry<F, Fut>(
    path: &Path,
    timeout: Duration,
    poll: Duration,
    mut remove_once: F,
) -> std::io::Result<()>
where
    F: FnMut(&Path) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<()>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match remove_once(path).await {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(err);
                }
                tokio::time::sleep(poll.min(deadline - now)).await;
            }
        }
    }
}

fn remove_profile_dir_with_retry_sync<F>(
    path: &Path,
    timeout: Duration,
    poll: Duration,
    mut remove_once: F,
) -> std::io::Result<()>
where
    F: FnMut(&Path) -> std::io::Result<()>,
{
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match remove_once(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(err);
                }
                std::thread::sleep(poll.min(deadline - now));
            }
        }
    }
}

fn finish_profile_tempdir(
    profile: tempfile::TempDir,
    path: &Path,
    res: std::io::Result<()>,
) -> Result<(), String> {
    match res {
        Ok(()) => {
            let _ = profile.close();
            Ok(())
        }
        Err(err) => {
            let msg = format!(
                "failed to remove temporary browser profile {}: {err}",
                path.display()
            );
            log_warn!("design-shots", "{msg}");
            // Retries are exhausted and the failure has been logged and returned; disarm
            // TempDir::drop so it does not silently discard a duplicate removal attempt.
            let _ = profile.keep();
            Err(msg)
        }
    }
}

fn combine_teardown_outcome(exit_err: Option<String>, remove_err: Option<String>) -> Result<(), String> {
    match (exit_err, remove_err) {
        (None, None) => Ok(()),
        (Some(e), None) => {
            log_warn!("design-shots", "{e}");
            Err(e)
        }
        (None, Some(r)) => Err(r),
        (Some(e), Some(r)) => {
            log_warn!("design-shots", "{e}");
            Err(format!("{e}; {r}"))
        }
    }
}

async fn teardown_owned_resources(
    mut child: Option<OwnedChild>,
    profile: Option<tempfile::TempDir>,
    kill_mode: KillMode,
    #[cfg(test)] mut hooks: Option<test_support::CleanupTestHooks>,
) {
    #[cfg(test)]
    let (graceful_timeout, kill_timeout, remove_timeout, remove_poll) = hooks
        .as_ref()
        .map(|h| {
            (
                h.graceful_timeout,
                h.kill_timeout,
                h.remove_timeout,
                h.remove_poll,
            )
        })
        .unwrap_or((
            GRACEFUL_EXIT_TIMEOUT,
            KILL_EXIT_TIMEOUT,
            PROFILE_REMOVE_TIMEOUT,
            PROFILE_REMOVE_POLL,
        ));
    #[cfg(not(test))]
    let (graceful_timeout, kill_timeout, remove_timeout, remove_poll) = (
        GRACEFUL_EXIT_TIMEOUT,
        KILL_EXIT_TIMEOUT,
        PROFILE_REMOVE_TIMEOUT,
        PROFILE_REMOVE_POLL,
    );

    let mut exit_err: Option<String> = None;
    if let Some(mut c) = child.take() {
        if !stop_child_bounded(&mut c, kill_mode, graceful_timeout, kill_timeout).await {
            exit_err = Some(format!(
                "browser child (pid {:?}) did not confirm exit within teardown deadline",
                c.id()
            ));
        }
        drop(c);
    }

    let mut remove_err: Option<String> = None;
    if let Some(profile) = profile {
        let path = profile.path().to_path_buf();
        #[cfg(test)]
        let custom_remove = hooks.as_ref().and_then(|h| h.remove_fn.clone());
        let res = remove_profile_dir_with_retry(&path, remove_timeout, remove_poll, |p| {
            let p = p.to_path_buf();
            #[cfg(test)]
            let custom = custom_remove.clone();
            async move {
                #[cfg(test)]
                if let Some(f) = custom {
                    return f(&p);
                }
                tokio::fs::remove_dir_all(p).await
            }
        })
        .await;
        if let Err(err) = finish_profile_tempdir(profile, &path, res) {
            remove_err = Some(err);
        }
    }

    let outcome = combine_teardown_outcome(exit_err, remove_err);
    #[cfg(test)]
    if let Some(tx) = hooks.as_mut().and_then(|h| h.on_done.take()) {
        let _ = tx.send(outcome);
    }
    #[cfg(not(test))]
    let _ = outcome;
}

fn teardown_owned_resources_sync(
    mut child: Option<OwnedChild>,
    profile: Option<tempfile::TempDir>,
    kill_mode: KillMode,
    #[cfg(test)] mut hooks: Option<test_support::CleanupTestHooks>,
) {
    #[cfg(test)]
    let (kill_timeout, remove_timeout, remove_poll) = hooks
        .as_ref()
        .map(|h| (h.kill_timeout, h.remove_timeout, h.remove_poll))
        .unwrap_or((KILL_EXIT_TIMEOUT, PROFILE_REMOVE_TIMEOUT, PROFILE_REMOVE_POLL));
    #[cfg(not(test))]
    let (kill_timeout, remove_timeout, remove_poll) =
        (KILL_EXIT_TIMEOUT, PROFILE_REMOVE_TIMEOUT, PROFILE_REMOVE_POLL);

    let mut exit_err: Option<String> = None;
    if let Some(mut c) = child.take() {
        if !stop_child_bounded_sync(&mut c, kill_mode, kill_timeout) {
            exit_err = Some(format!(
                "browser child (pid {:?}) did not confirm exit within teardown deadline",
                c.id()
            ));
        }
        drop(c);
    }

    let mut remove_err: Option<String> = None;
    if let Some(profile) = profile {
        let path = profile.path().to_path_buf();
        #[cfg(test)]
        let custom_remove = hooks.as_ref().and_then(|h| h.remove_fn.clone());
        let res = remove_profile_dir_with_retry_sync(&path, remove_timeout, remove_poll, |p| {
            #[cfg(test)]
            if let Some(f) = custom_remove.as_ref() {
                return f(p);
            }
            std::fs::remove_dir_all(p)
        });
        if let Err(err) = finish_profile_tempdir(profile, &path, res) {
            remove_err = Some(err);
        }
    }

    let outcome = combine_teardown_outcome(exit_err, remove_err);
    #[cfg(test)]
    if let Some(tx) = hooks.as_mut().and_then(|h| h.on_done.take()) {
        let _ = tx.send(outcome);
    }
    #[cfg(not(test))]
    let _ = outcome;
}

fn make_temp_profile() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("ppm-design-shot-")
        .tempdir()
        .map_err(|e| format!("Could not create temporary browser profile: {e}"))
}

#[cfg(unix)]
async fn launch_over_pipe(binary: &Path) -> Option<HeadlessBrowser> {
    let mut owned = OwnedBrowserResources::new(make_temp_profile().ok()?);
    let mut args = base_args();
    args.push(format!("--user-data-dir={}", owned.profile_path().display()));
    args.push("--remote-debugging-pipe".to_owned());
    args.push("about:blank".to_owned());

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let exe = binary.to_string_lossy().into_owned();
    let (child, cdp) = crate::web_browser::cdp::spawn_pipe_cdp(&mut cmd, &exe).ok()?;
    owned.child = Some(OwnedChild::Process(child));

    let mut browser = HeadlessBrowser {
        cdp,
        owned,
        close_sent: false,
        closed: false,
    };
    if browser
        .cdp
        .send_timeout("Browser.getVersion", json!({}), None, PIPE_HELLO_TIMEOUT)
        .await
        .is_ok()
    {
        Some(browser)
    } else {
        browser.close().await;
        None
    }
}

async fn launch_over_port(binary: &Path) -> Result<HeadlessBrowser, String> {
    let mut owned = OwnedBrowserResources::new(make_temp_profile()?);
    let mut args = base_args();
    args.push(format!("--user-data-dir={}", owned.profile_path().display()));
    args.push("--remote-debugging-port=0".to_owned());
    args.push("about:blank".to_owned());

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let child = cmd
        .spawn()
        .map_err(|e| format!("Could not start browser: {e}"))?;
    owned.child = Some(OwnedChild::Process(child));

    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    let port_file = owned.profile_path().join("DevToolsActivePort");
    let mut active: Option<(u16, String)> = None;

    while tokio::time::Instant::now() < deadline {
        if let Some(child) = owned.child.as_mut() {
            if let Some(exit_code) = child.try_wait_exit_code() {
                owned.child = None;
                owned.cleanup(KillMode::KillNow).await;
                let code = exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "null".to_owned());
                return Err(format!("The browser exited at start (code {code})"));
            }
        }
        if let Ok(text) = tokio::fs::read_to_string(&port_file).await {
            let mut lines = text.lines();
            let port = lines
                .next()
                .and_then(|s| s.trim().parse::<u16>().ok())
                .filter(|&p| p > 0);
            let path = lines
                .next()
                .map(str::trim)
                .filter(|s| s.starts_with('/') && !s.chars().any(char::is_whitespace));
            if let (Some(p), Some(ws_path)) = (port, path) {
                active = Some((p, ws_path.to_owned()));
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let Some((port, ws_path)) = active else {
        owned.cleanup(KillMode::KillNow).await;
        return Err("The browser did not open DevTools in time".to_owned());
    };

    let ws_url = format!("ws://127.0.0.1:{port}{ws_path}");
    let cdp = match connect_ws_cdp(&ws_url).await {
        Ok(c) => c,
        Err(e) => {
            owned.cleanup(KillMode::KillNow).await;
            return Err(e);
        }
    };

    Ok(HeadlessBrowser {
        cdp,
        owned,
        close_sent: false,
        closed: false,
    })
}

/// Starts `binary` headless with an empty temporary profile and connects over CDP.
pub(crate) async fn launch_headless_browser(binary: &Path) -> Result<HeadlessBrowser, String> {
    #[cfg(unix)]
    if let Some(piped) = launch_over_pipe(binary).await {
        return Ok(piped);
    }
    launch_over_port(binary).await
}

#[cfg(test)]
mod test_support {
    use std::{
        path::Path,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::Duration,
    };
    use tokio::sync::{oneshot, Notify};

    pub(super) type RemoveFn = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

    pub(super) struct CleanupTestHooks {
        pub(super) remove_fn: Option<RemoveFn>,
        pub(super) graceful_timeout: Duration,
        pub(super) kill_timeout: Duration,
        pub(super) remove_timeout: Duration,
        pub(super) remove_poll: Duration,
        pub(super) on_done: Option<oneshot::Sender<Result<(), String>>>,
    }

    pub(super) struct MockChild {
        kill_requested: Arc<AtomicBool>,
        exited: Arc<AtomicBool>,
        exit_notify: Arc<Notify>,
        kill_notify: Arc<Notify>,
    }

    pub(super) struct MockChildHandle {
        kill_requested: Arc<AtomicBool>,
        exited: Arc<AtomicBool>,
        exit_notify: Arc<Notify>,
        kill_notify: Arc<Notify>,
    }

    impl MockChild {
        pub(super) fn pair() -> (Self, MockChildHandle) {
            let kill_requested = Arc::new(AtomicBool::new(false));
            let exited = Arc::new(AtomicBool::new(false));
            let exit_notify = Arc::new(Notify::new());
            let kill_notify = Arc::new(Notify::new());
            (
                Self {
                    kill_requested: Arc::clone(&kill_requested),
                    exited: Arc::clone(&exited),
                    exit_notify: Arc::clone(&exit_notify),
                    kill_notify: Arc::clone(&kill_notify),
                },
                MockChildHandle {
                    kill_requested,
                    exited,
                    exit_notify,
                    kill_notify,
                },
            )
        }

        pub(super) fn has_exited(&self) -> bool {
            self.exited.load(Ordering::SeqCst)
        }

        pub(super) fn start_kill(&self) -> std::io::Result<()> {
            self.kill_requested.store(true, Ordering::SeqCst);
            self.kill_notify.notify_waiters();
            Ok(())
        }

        pub(super) async fn wait_exit(&self) -> std::io::Result<()> {
            loop {
                let notified = self.exit_notify.notified();
                if self.exited.load(Ordering::SeqCst) {
                    return Ok(());
                }
                notified.await;
            }
        }
    }

    impl MockChildHandle {
        pub(super) fn is_killed(&self) -> bool {
            self.kill_requested.load(Ordering::SeqCst)
        }

        pub(super) fn has_exited(&self) -> bool {
            self.exited.load(Ordering::SeqCst)
        }

        pub(super) async fn wait_for_kill(&self) {
            loop {
                let notified = self.kill_notify.notified();
                if self.kill_requested.load(Ordering::SeqCst) {
                    return;
                }
                notified.await;
            }
        }

        pub(super) fn finish_exit(&self) {
            self.exited.store(true, Ordering::SeqCst);
            self.exit_notify.notify_waiters();
        }
    }
}

#[cfg(test)]
mod cross_platform_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    fn make_mock_owned(
        remove_fn: Option<test_support::RemoveFn>,
        remove_timeout: Duration,
        remove_poll: Duration,
    ) -> (
        OwnedBrowserResources,
        test_support::MockChildHandle,
        PathBuf,
        oneshot::Receiver<Result<(), String>>,
    ) {
        let profile = make_temp_profile().expect("temp profile");
        let path = profile.path().to_path_buf();
        std::fs::write(path.join("DevToolsActivePort"), "12345\n/devtools/browser/test\n")
            .expect("seed profile file");
        let (mock_child, handle) = test_support::MockChild::pair();
        let (done_tx, done_rx) = oneshot::channel();
        let owned = OwnedBrowserResources {
            child: Some(OwnedChild::Mock(mock_child)),
            profile: Some(profile),
            hooks: Some(test_support::CleanupTestHooks {
                remove_fn,
                graceful_timeout: Duration::from_secs(2),
                kill_timeout: Duration::from_secs(2),
                remove_timeout,
                remove_poll,
                on_done: Some(done_tx),
            }),
        };
        (owned, handle, path, done_rx)
    }

    #[tokio::test]
    async fn cancel_drop_waits_for_delayed_child_exit_before_removing_profile() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let saw_exited_before_remove = Arc::new(AtomicBool::new(false));
        let exited_flag = Arc::new(AtomicBool::new(false));

        let remove_fn: test_support::RemoveFn = {
            let attempts = Arc::clone(&attempts);
            let saw_exited_before_remove = Arc::clone(&saw_exited_before_remove);
            let exited_flag = Arc::clone(&exited_flag);
            Arc::new(move |p: &Path| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if exited_flag.load(Ordering::SeqCst) {
                    saw_exited_before_remove.store(true, Ordering::SeqCst);
                    std::fs::remove_dir_all(p)
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "profile file still locked by live child",
                    ))
                }
            })
        };

        let (owned, handle, profile_path, mut done_rx) = make_mock_owned(
            Some(remove_fn),
            Duration::from_secs(2),
            Duration::from_millis(15),
        );

        let task = tokio::spawn(async move {
            let _keep = owned;
            std::future::pending::<()>().await;
        });

        // Give the spawned task a poll so it owns `owned`, then cancel it.
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;

        tokio::time::timeout(Duration::from_secs(2), handle.wait_for_kill())
            .await
            .expect("Drop must request child termination immediately on cancellation");

        // While child exit is delayed, cleanup must hold both child and TempDir without attempting
        // premature profile deletion.
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            profile_path.is_dir(),
            "profile dir {} must stay owned until child confirms exit",
            profile_path.display()
        );
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            0,
            "profile removal must not run before confirmed child exit"
        );
        assert!(
            matches!(done_rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
            "cleanup must not complete before child exit"
        );

        // Now simulate the child finishing exit and releasing its profile handles.
        exited_flag.store(true, Ordering::SeqCst);
        handle.finish_exit();

        let outcome = tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .expect("cleanup should finish promptly after child exit")
            .expect("cleanup result channel");
        assert!(outcome.is_ok(), "unexpected cleanup error: {outcome:?}");
        assert!(saw_exited_before_remove.load(Ordering::SeqCst));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(
            !profile_path.exists(),
            "profile dir {} should be removed after confirmed exit",
            profile_path.display()
        );
    }

    #[tokio::test]
    async fn cancel_drop_retries_locked_profile_until_unlocked_and_removes_dir() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let remove_fn: test_support::RemoveFn = {
            let attempts = Arc::clone(&attempts);
            Arc::new(move |p: &Path| {
                let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                if n < 4 {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "sharing violation: locked profile file",
                    ))
                } else {
                    std::fs::remove_dir_all(p)
                }
            })
        };

        let (owned, handle, profile_path, done_rx) = make_mock_owned(
            Some(remove_fn),
            Duration::from_secs(2),
            Duration::from_millis(15),
        );

        let task = tokio::spawn(async move {
            let _keep = owned;
            std::future::pending::<()>().await;
        });

        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;

        tokio::time::timeout(Duration::from_secs(2), handle.wait_for_kill())
            .await
            .expect("Drop must request kill");
        handle.finish_exit();

        let outcome = tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .expect("retry cleanup should finish")
            .expect("cleanup result channel");
        assert!(outcome.is_ok(), "expected retry cleanup to succeed: {outcome:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 4);
        assert!(
            !profile_path.exists(),
            "profile dir {} should be removed once lock clears",
            profile_path.display()
        );
    }

    #[tokio::test]
    async fn cancel_drop_reports_persistent_profile_deletion_failure() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let remove_fn: test_support::RemoveFn = {
            let attempts = Arc::clone(&attempts);
            Arc::new(move |_p: &Path| {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "persistently locked profile file",
                ))
            })
        };

        let (owned, handle, profile_path, done_rx) = make_mock_owned(
            Some(remove_fn),
            Duration::from_millis(120),
            Duration::from_millis(20),
        );

        let task = tokio::spawn(async move {
            let _keep = owned;
            std::future::pending::<()>().await;
        });

        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;

        tokio::time::timeout(Duration::from_secs(2), handle.wait_for_kill())
            .await
            .expect("Drop must request kill");
        handle.finish_exit();

        let outcome = tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .expect("cleanup should bound retries and report failure")
            .expect("cleanup result channel");
        let err = outcome.expect_err("persistent deletion failure must be reported, not discarded");
        assert!(
            err.contains("failed to remove temporary browser profile")
                && err.contains("persistently locked profile file"),
            "unexpected error message: {err}"
        );
        assert!(
            attempts.load(Ordering::SeqCst) >= 2,
            "should retry multiple times before failing"
        );
        // Clean up the dummy directory created by this test.
        let _ = std::fs::remove_dir_all(&profile_path);
    }

    #[tokio::test]
    async fn cancel_mid_cleanup_hands_off_remaining_resources_to_drop() {
        let (mut owned, handle, profile_path, done_rx) = make_mock_owned(
            None,
            Duration::from_secs(2),
            Duration::from_millis(15),
        );

        let task = tokio::spawn(async move {
            owned.cleanup(KillMode::GracefulThenKill).await;
        });

        // Wait briefly so cleanup() is parked inside graceful child.wait(), then cancel it.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!handle.is_killed(), "graceful wait should not kill immediately");
        assert!(profile_path.is_dir(), "profile must still exist during graceful wait");

        task.abort();
        let _ = task.await;

        // Drop takes over, issues start_kill(), waits for exit, then removes the profile.
        tokio::time::timeout(Duration::from_secs(2), handle.wait_for_kill())
            .await
            .expect("Drop must kill child when cleanup() is cancelled mid-await");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            profile_path.is_dir(),
            "profile must wait for child exit even after mid-cleanup cancellation"
        );

        handle.finish_exit();
        let outcome = tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .expect("Drop handoff cleanup should complete")
            .expect("cleanup result channel");
        assert!(outcome.is_ok(), "unexpected error: {outcome:?}");
        assert!(!profile_path.exists());
    }

    #[test]
    fn sync_drop_without_tokio_runtime_waits_for_exit_and_removes_profile() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let saw_exited_before_remove = Arc::new(AtomicBool::new(true));
        let exited_flag = Arc::new(AtomicBool::new(false));
        let (owned, handle, profile_path, mut done_rx) = make_mock_owned(
            Some({
                let attempts = Arc::clone(&attempts);
                let saw_exited_before_remove = Arc::clone(&saw_exited_before_remove);
                let exited_flag = Arc::clone(&exited_flag);
                Arc::new(move |p: &Path| {
                    if !exited_flag.load(Ordering::SeqCst) {
                        saw_exited_before_remove.store(false, Ordering::SeqCst);
                    }
                    let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < 3 {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "transient lock during sync cleanup",
                        ))
                    } else {
                        std::fs::remove_dir_all(p)
                    }
                })
            }),
            Duration::from_secs(2),
            Duration::from_millis(15),
        );

        let releaser = std::thread::spawn({
            let exited_flag = Arc::clone(&exited_flag);
            move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while !handle.is_killed() && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(handle.is_killed(), "sync Drop must request kill");
                std::thread::sleep(Duration::from_millis(60));
                assert!(!handle.has_exited());
                exited_flag.store(true, Ordering::SeqCst);
                handle.finish_exit();
            }
        });

        // Dropping outside any Tokio runtime invokes teardown_owned_resources_sync().
        drop(owned);
        releaser.join().expect("releaser thread");

        let outcome = done_rx
            .try_recv()
            .expect("sync Drop cleanup must finish before returning");
        assert!(outcome.is_ok(), "unexpected sync cleanup error: {outcome:?}");
        assert!(
            saw_exited_before_remove.load(Ordering::SeqCst),
            "sync Drop must not attempt profile deletion before confirmed child exit"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert!(!profile_path.exists());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_capture_browser_never_asks_a_keychain_or_keyring() {
        let args = base_args();
        assert!(args.iter().any(|a| a == "--use-mock-keychain"), "{args:?}");
        assert!(args.iter().any(|a| a == "--password-store=basic"), "{args:?}");
    }

    async fn wait_for_marker(path: &Path) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            if let Ok(raw) = tokio::fs::read_to_string(path).await {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    return val;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("marker file {} did not appear in time", path.display());
    }

    async fn assert_profile_removed(profile: &Path, context: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if !profile.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "profile dir {} leaked after {context}",
            profile.display()
        );
    }

    async fn assert_pid_gone(pid: i32) {
        let raw_pid = rustix::process::Pid::from_raw(pid).expect("valid pid");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match rustix::process::test_kill_process(raw_pid) {
                Err(rustix::io::Errno::SRCH) => return,
                _ => {
                    // Check if Linux /proc reports zombie (reaping by Tokio orphan reaper is async).
                    if let Ok(stat) = tokio::fs::read_to_string(format!("/proc/{pid}/stat")).await {
                        if stat
                            .rsplit_once(')')
                            .and_then(|(_, rest)| rest.split_whitespace().next())
                            == Some("Z")
                        {
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            continue;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
        panic!("process {pid} is still alive after cancellation");
    }

    fn write_exec(path: &Path, body: &str) {
        crate::test_fake_script::write_fake_script(&path, &body);
    }

    #[tokio::test]
    async fn cancel_during_port_startup_wait_kills_process_and_removes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("port-wait.json");
        let script = dir.path().join("stall-port-file.py");
        write_exec(
            &script,
            &r#"#!/usr/bin/python3
import json, os, sys, time
marker = __MARKER__
profile = next(a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--user-data-dir="))
tmp = marker + ".tmp"
with open(tmp, "w") as f:
    json.dump({"pid": os.getpid(), "profile": profile}, f)
os.replace(tmp, marker)
time.sleep(60)
"#
            .replace("__MARKER__", &format!("{:?}", marker.to_str().unwrap())),
        );

        let task = tokio::spawn({
            let script = script.clone();
            async move { launch_over_port(&script).await }
        });

        let info = wait_for_marker(&marker).await;
        let pid = info["pid"].as_i64().unwrap() as i32;
        let profile = PathBuf::from(info["profile"].as_str().unwrap());
        assert!(profile.is_dir(), "profile should exist while waiting");

        task.abort();
        let _ = task.await;

        assert_pid_gone(pid).await;
        assert_profile_removed(&profile, "port-startup cancellation").await;
    }

    #[tokio::test]
    async fn cancel_during_port_ws_handshake_kills_process_and_removes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ws-stall.json");
        let script = dir.path().join("stall-ws-handshake.py");
        write_exec(
            &script,
            &r#"#!/usr/bin/python3
import json, os, socket, sys, time
from pathlib import Path
marker = __MARKER__
profile = Path(next(a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--user-data-dir=")))
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0))
srv.listen(4)
port = srv.getsockname()[1]
(profile / "DevToolsActivePort").write_text(f"{port}\n/devtools/browser/stall\n")
conn, _ = srv.accept()
# Read the client's upgrade request, then hold open without sending 101.
conn.recv(4096)
tmp = marker + ".tmp"
with open(tmp, "w") as f:
    json.dump({"pid": os.getpid(), "profile": str(profile)}, f)
os.replace(tmp, marker)
time.sleep(60)
"#
            .replace("__MARKER__", &format!("{:?}", marker.to_str().unwrap())),
        );

        let task = tokio::spawn({
            let script = script.clone();
            async move { launch_over_port(&script).await }
        });

        let info = wait_for_marker(&marker).await;
        let pid = info["pid"].as_i64().unwrap() as i32;
        let profile = PathBuf::from(info["profile"].as_str().unwrap());
        assert!(profile.is_dir(), "profile should exist during WS handshake");

        task.abort();
        let _ = task.await;

        assert_pid_gone(pid).await;
        assert_profile_removed(&profile, "WS-handshake cancellation").await;
    }

    #[tokio::test]
    async fn cancel_during_browser_close_kills_process_and_removes_profile() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("close-stall.json");
        let script = dir.path().join("stall-browser-close.py");
        write_exec(
            &script,
            &r#"#!/usr/bin/python3
import json, os, sys, time
marker = __MARKER__
profile = next(a.split("=", 1)[1] for a in sys.argv[1:] if a.startswith("--user-data-dir="))
buf = b""
while True:
    chunk = os.read(3, 65536)
    if not chunk:
        break
    buf += chunk
    while b"\0" in buf:
        raw, buf = buf.split(b"\0", 1)
        if not raw:
            continue
        msg = json.loads(raw.decode("utf-8"))
        meth = msg.get("method")
        if meth == "Browser.getVersion":
            os.write(4, (json.dumps({"id": msg["id"], "result": {"product": "StallClose/1.0"}}) + "\0").encode())
        elif meth == "Browser.close":
            tmp = marker + ".tmp"
            with open(tmp, "w") as f:
                json.dump({"pid": os.getpid(), "profile": profile}, f)
            os.replace(tmp, marker)
            time.sleep(60)
"#
            .replace("__MARKER__", &format!("{:?}", marker.to_str().unwrap())),
        );

        let mut browser = launch_over_pipe(&script)
            .await
            .expect("pipe launch should succeed");
        let profile = browser.owned.profile_path().to_path_buf();
        assert!(profile.is_dir(), "profile should exist before close");

        let close_task = tokio::spawn(async move {
            browser.close().await;
        });

        let info = wait_for_marker(&marker).await;
        let pid = info["pid"].as_i64().unwrap() as i32;
        assert_eq!(info["profile"].as_str().unwrap(), profile.to_str().unwrap());

        close_task.abort();
        let _ = close_task.await;

        assert_pid_gone(pid).await;
        assert_profile_removed(&profile, "Browser.close cancellation").await;
    }
}
