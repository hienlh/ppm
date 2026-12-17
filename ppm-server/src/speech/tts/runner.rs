//! Runs one speech job in its own process ([`super::synth`]), one job at a time across the server (TS
//! `tts-synth-runner.ts`). The process loads the library, reads the text, writes a WAV and exits.
//!
//! The library's own dependencies (ONNX Runtime) sit beside it, and an OS looks for them in its search path rather than
//! next to the library, so the child gets the library folder at the front of `LD_LIBRARY_PATH` (Linux),
//! `DYLD_LIBRARY_PATH` (macOS) or `PATH` (Windows), and as its cwd.
//!
//! The process can die under it (an OOM kill, a crash in the native library): its stdout then ends
//! without an answer line, and the job fails with what it said on stderr or how it exited. It never waits longer than
//! [`SYNTH_TIMEOUT`], after which it is SIGKILLed by its own handle (a process stuck in the native library may ignore
//! SIGTERM).
use super::synth::{ChunkLine, Request, Response, SENTINEL};
use base64::Engine as _;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// Longest a job may take. 60 s of speech at steps 8 is ~15 s on a desktop CPU; a slow laptop gets room.
pub(crate) const SYNTH_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_STDERR_BYTES: usize = 8 * 1024;

/// Each piece of a streaming request as it is read: 16-bit PCM and its rate.
pub(crate) type OnChunk = Box<dyn FnMut(Vec<u8>, u32) + Send>;

#[derive(Default)]
pub(crate) struct RunOptions {
    /// The speech process's command line; `<this binary> __tts_synth__` when None.
    pub command: Option<Vec<OsString>>,
    pub timeout: Option<Duration>,
    pub on_chunk: Option<OnChunk>,
    /// The scope's `MemoryMax`, in MB ([`memory_max_mb`]); `None` runs it with no limit, as Supertonic always ran.
    pub memory_max_mb: Option<i64>,
    /// The free memory the process needs, checked right before it is spawned; `None` spawns without asking.
    pub memory: Option<MemoryGate>,
}

/// What a job answers when [`MemoryGate`] keeps its process from starting.
pub(crate) const OUT_OF_MEMORY: &str = "the machine is out of memory";

/// The free memory a speech process needs, asked once the job's turn in the queue has come and nothing else stands
/// between the check and the spawn: memory can run out while a job waits for the queue, while an install downloads,
/// or between two pieces of a reply, and `MemoryMax` (only there with a scope) caps a process without making room for
/// it. The callers' earlier checks stay; this one is the last.
#[derive(Clone, Copy)]
pub(crate) struct MemoryGate {
    pub needs_mb: i64,
    /// True when too little is free: [`super::memory_too_low`] (its 2048 MB floor included) unless a test says otherwise.
    pub too_low: fn(i64) -> bool,
}

impl MemoryGate {
    pub(crate) fn of(model: &super::catalog::ModelSpec, too_low: Option<fn(i64) -> bool>) -> Self {
        MemoryGate { needs_mb: model.needs_mb, too_low: too_low.unwrap_or(super::memory_too_low) }
    }
}

/// The limits a model's speech process runs under: none for Supertonic (its command line is what it always was); for
/// the heavier engines, half again the free memory it needs as `MemoryMax`, and `CPUWeight=50` so a chat's build keeps
/// the CPU first.
pub(crate) fn memory_max_mb(model: &super::catalog::ModelSpec) -> Option<i64> {
    (model.engine != super::catalog::Engine::Supertonic).then(|| model.needs_mb * 3 / 2)
}

static QUEUE: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// Tests that run a reading share [`RUNNING`] and [`QUEUE`] across threads; each takes this first, so none sees another's
/// reading as busy.
#[cfg(test)]
pub(crate) static TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Whether a speech job is running or waiting (Remove must not delete files under one).
pub(crate) fn busy() -> bool {
    RUNNING.load(Ordering::SeqCst) > 0
}

/// The queue's turn taken without waiting, `None` while a reading runs. Holding it keeps any reading from starting.
pub(crate) fn hold_queue() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    QUEUE.try_lock().ok()
}

struct Running;
impl Running {
    fn start() -> Self {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        Running
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs `req` after every job queued before it. Never errs: a failure is a failed [`Response`].
pub(crate) async fn run(req: &Request, opts: RunOptions) -> Response {
    let _running = Running::start();
    let _turn = QUEUE.lock().await;
    if let Some(gate) = opts.memory {
        if tokio::task::spawn_blocking(move || (gate.too_low)(gate.needs_mb)).await.unwrap_or(false) {
            plog!(Warn, "tts", "", "speech process not started: the machine is out of memory (it needs {} MB free)", gate.needs_mb);
            return Response::failed(OUT_OF_MEMORY);
        }
    }
    run_once(req, opts).await
}

/// Whether the speech process runs in a systemd user scope of its own: Linux with a user manager that answers. An OOM
/// kill of a process in `ppm-rs.service`'s own cgroup makes systemd stop the whole service (`OOMPolicy=stop`, the
/// default), every chat with it; in a scope of its own only the scope goes, and the reading fails as any killed one does.
/// Asked once per server; without one the process is spawned as before (TS always does that).
static SCOPE: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();

async fn scope_available() -> bool {
    if !cfg!(target_os = "linux") || std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|v| v.is_empty()) {
        return false;
    }
    *SCOPE
        .get_or_init(|| async {
            let probe = tokio::process::Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
                .env_remove("NOTIFY_SOCKET")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status();
            let ok = matches!(tokio::time::timeout(Duration::from_secs(5), probe).await, Ok(Ok(st)) if st.success());
            if !ok {
                plog!(Info, "tts", "", "speech processes run in the server's own cgroup: systemd-run --user --scope is not available");
            }
            ok
        })
        .await
}

/// `<exe> __tts_synth__`, inside a transient user scope under `app.slice` when `scoped` (`systemd-run --scope` execs
/// the command in its own process, so the pid, pipes, environment and cwd are the speech process's).
pub(crate) fn synth_command(exe: OsString, scoped: bool, memory_max_mb: Option<i64>) -> Vec<OsString> {
    let mut cmd: Vec<OsString> = Vec::new();
    if scoped {
        cmd.extend(["systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice=app.slice"].map(OsString::from));
        if let Some(mb) = memory_max_mb {
            cmd.extend(["-p".into(), format!("MemoryMax={mb}M").into(), "-p".into(), "CPUWeight=50".into()]);
        }
        cmd.push("--".into());
    }
    cmd.push(exe);
    cmd.push(SENTINEL.into());
    cmd
}

/// The child's environment variable holding the platform's library search path, and its value with `lib_dir` first.
pub(crate) fn library_path_env(lib_dir: &Path, current: Option<OsString>, platform: &str) -> (&'static str, OsString) {
    let key = match platform {
        "win32" => "PATH",
        "darwin" => "DYLD_LIBRARY_PATH",
        _ => "LD_LIBRARY_PATH",
    };
    let sep = if platform == "win32" { ";" } else { ":" };
    let mut value = OsString::from(lib_dir.as_os_str());
    if let Some(cur) = current.filter(|c| !c.is_empty()) {
        value.push(sep);
        value.push(cur);
    }
    (key, value)
}

fn describe_exit(status: Option<std::process::ExitStatus>) -> String {
    let Some(status) = status else { return "it did not exit".into() };
    if let Some(code) = status.code() {
        return format!("exit {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return format!("killed by signal {sig}");
        }
    }
    "exit unknown".into()
}

async fn run_once(req: &Request, mut opts: RunOptions) -> Response {
    let command = match opts.command.take() {
        Some(c) => c,
        None => match std::env::current_exe() {
            Ok(exe) => synth_command(exe.into_os_string(), scope_available().await, opts.memory_max_mb),
            Err(e) => return Response::failed(format!("the speech process could not start: {e}")),
        },
    };
    let timeout = opts.timeout.unwrap_or(SYNTH_TIMEOUT);
    let platform = crate::speech::catalog::current_platform();
    let (key, value) = library_path_env(&req.lib_dir, std::env::var_os(if platform == "win32" { "PATH" } else if platform == "darwin" { "DYLD_LIBRARY_PATH" } else { "LD_LIBRARY_PATH" }), platform);
    let mut cmd = tokio::process::Command::new(&command[0]);
    cmd.args(&command[1..])
        .env(key, value)
        // A child that inherits the server's NOTIFY_SOCKET can tell systemd the service stopped.
        .env_remove("NOTIFY_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if req.lib_dir.is_dir() {
        cmd.current_dir(&req.lib_dir);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Response::failed(format!("the speech process could not start: {e}")),
    };
    let body = serde_json::to_vec(req).unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut on_chunk = opts.on_chunk.take();
    let work = async {
        // A process that died before reading its request (the library failed to load) says why on stderr.
        let write = async move {
            let _ = stdin.write_all(&body).await;
            let _ = stdin.shutdown().await;
        };
        let read_out = async {
            let mut lines = BufReader::new(stdout).lines();
            let mut last = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if line.starts_with("{\"chunk\"") {
                    // A malformed piece is skipped; the WAV still holds it.
                    if let Ok(piece) = serde_json::from_str::<ChunkLine>(line) {
                        if let (Some(f), Ok(pcm)) = (on_chunk.as_mut(), base64::engine::general_purpose::STANDARD.decode(&piece.chunk)) {
                            f(pcm, piece.sr);
                        }
                    }
                    continue;
                }
                last = line.to_owned();
            }
            last
        };
        let read_err = async {
            let mut kept = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let room = MAX_STDERR_BYTES.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            String::from_utf8_lossy(&kept).into_owned()
        };
        let ((), last, err) = tokio::join!(write, read_out, read_err);
        (last, err)
    };
    let (last, err) = match tokio::time::timeout(timeout, work).await {
        Ok(out) => out,
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Response::failed(format!("reading the reply aloud took longer than {} s", (timeout.as_millis() + 500) / 1000));
        }
    };
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok);
    if let Ok(res) = serde_json::from_str::<Response>(&last) {
        return res;
    }
    let detail = err.trim().lines().last().map(str::to_owned).filter(|l| !l.is_empty()).unwrap_or_else(|| describe_exit(status));
    plog!(Warn, "tts", "", "speech process failed: {detail}");
    Response::failed(format!("the speech process failed: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn request(dir: &Path) -> Request {
        Request {
            lib_dir: dir.join("lib"),
            model_dir: dir.join("model"),
            model_files: None,
            text: "Dạ anh".into(),
            lang: "vi".into(),
            sid: 0,
            speed: 1.0,
            steps: 2,
            num_threads: 1,
            out_path: dir.join("out.wav"),
            stream: true,
            max_chunk_chars: None,
            engine: Default::default(),
            vieneu: None,
        }
    }

    fn script(dir: &Path, body: &str) -> Vec<OsString> {
        let path = dir.join("fake-synth.sh");
        crate::test_fake_script::write_fake_script(&path, &format!("#!/bin/sh\n{body}\n"));
        vec![path.into_os_string()]
    }

    #[test]
    fn the_library_folder_goes_first_in_the_platforms_search_path() {
        let lib = Path::new("/t/lib");
        assert_eq!(library_path_env(lib, Some("/usr/lib".into()), "linux"), ("LD_LIBRARY_PATH", "/t/lib:/usr/lib".into()));
        assert_eq!(library_path_env(lib, None, "darwin"), ("DYLD_LIBRARY_PATH", "/t/lib".into()));
        assert_eq!(library_path_env(lib, Some("C:\\x".into()), "win32"), ("PATH", "/t/lib;C:\\x".into()));
    }

    #[tokio::test]
    async fn pieces_go_to_the_listener_as_read_and_the_last_line_is_the_answer() {
        let _serial = super::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let chunk = base64::engine::general_purpose::STANDARD.encode([1u8, 0, 2, 0]);
        let cmd = script(
            dir.path(),
            &format!(
                "read -r req\ncase \"$req\" in *'\"text\":\"Dạ anh\"'*) ;; *) echo '{{\"ok\":false,\"error\":\"wrong request\"}}'; exit 1;; esac\n\
                 echo \"$LD_LIBRARY_PATH\" > \"$0.env\"\n\
                 echo '{{\"chunk\":\"{chunk}\",\"sr\":44100,\"atMs\":5}}'\n\
                 echo '{{\"chunk\":\"not base64!\",\"sr\":44100,\"atMs\":6}}'\n\
                 echo '{{\"ok\":true,\"durationSec\":0.5,\"sampleRate\":44100,\"loadMs\":1,\"synthMs\":2,\"firstChunkMs\":5}}'"
            ),
        );
        let got: Arc<Mutex<Vec<(Vec<u8>, u32)>>> = Default::default();
        let sink = got.clone();
        let res = run(
            &request(dir.path()),
            RunOptions { command: Some(cmd), on_chunk: Some(Box::new(move |pcm, sr| sink.lock().unwrap().push((pcm, sr)))), ..Default::default() },
        )
        .await;
        assert_eq!(res.error(), None, "{res:?}");
        assert_eq!(*got.lock().unwrap(), vec![(vec![1u8, 0, 2, 0], 44_100)]);
        let env = std::fs::read_to_string(dir.path().join("fake-synth.sh.env")).unwrap();
        assert!(env.starts_with(&dir.path().join("lib").to_string_lossy().into_owned()), "{env}");
    }

    #[tokio::test]
    async fn memory_is_asked_once_the_queue_is_ours_and_too_little_starts_no_process() {
        use std::sync::atomic::{AtomicI64, AtomicUsize};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static NEEDS: AtomicI64 = AtomicI64::new(0);
        fn too_little(needs: i64) -> bool {
            NEEDS.store(needs, Ordering::SeqCst);
            ASKED.fetch_add(1, Ordering::SeqCst);
            true
        }
        let _serial = super::TEST_SERIAL.lock().await;
        ASKED.store(0, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let cmd = script(dir.path(), &format!("touch '{}'\necho '{{\"ok\":true,\"durationSec\":0.5,\"sampleRate\":44100,\"loadMs\":1,\"synthMs\":2}}'", ran.display()));
        // Another job holds the queue: memory may run out while this one waits, so it is not asked yet.
        let held = hold_queue().unwrap();
        let req = request(dir.path());
        let job = tokio::spawn(async move { run(&req, RunOptions { command: Some(cmd), memory: Some(MemoryGate { needs_mb: 1_700, too_low: too_little }), ..Default::default() }).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(ASKED.load(Ordering::SeqCst), 0, "not asked while waiting for the queue");
        drop(held);
        let res = job.await.unwrap();
        assert_eq!(res.error(), Some(OUT_OF_MEMORY));
        assert_eq!((ASKED.load(Ordering::SeqCst), NEEDS.load(Ordering::SeqCst)), (1, 1_700), "asked once, for what the model needs");
        assert!(!ran.exists(), "no process was started");
        assert!(!busy(), "the refused job holds nothing");
    }

    #[tokio::test]
    async fn a_process_killed_mid_reply_fails_at_once_with_how_it_died() {
        let _serial = super::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        // An OOM kill after its first piece: no answer line ever comes.
        let cmd = script(dir.path(), "read -r req\necho '{\"chunk\":\"AAA=\",\"sr\":44100,\"atMs\":5}'\nkill -9 $$");
        let started = std::time::Instant::now();
        let res = run(&request(dir.path()), RunOptions { command: Some(cmd), timeout: Some(Duration::from_secs(30)), ..Default::default() }).await;
        assert_eq!(res.error(), Some("the speech process failed: killed by signal 9"));
        assert!(started.elapsed() < Duration::from_secs(10), "it must not wait for the timeout");
    }

    #[tokio::test]
    async fn a_dying_process_is_reported_by_its_last_stderr_line() {
        let _serial = super::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cmd = script(dir.path(), "echo 'loading model' >&2\necho 'error while loading shared libraries: libonnxruntime.so' >&2\nexit 127");
        let res = run(&request(dir.path()), RunOptions { command: Some(cmd), ..Default::default() }).await;
        assert_eq!(res.error(), Some("the speech process failed: error while loading shared libraries: libonnxruntime.so"));
    }

    #[tokio::test]
    async fn a_process_that_hangs_is_killed_at_the_timeout() {
        let _serial = super::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let cmd = script(dir.path(), "read -r req\nexec sleep 60");
        let started = std::time::Instant::now();
        let res = run(&request(dir.path()), RunOptions { command: Some(cmd), timeout: Some(Duration::from_millis(500)), ..Default::default() }).await;
        assert_eq!(res.error(), Some("reading the reply aloud took longer than 1 s"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_speech_process_runs_in_a_scope_of_its_own_only_when_one_is_available() {
        assert_eq!(synth_command("/bin/ppm".into(), false, Some(2550)), ["/bin/ppm", "__tts_synth__"].map(OsString::from));
        assert_eq!(
            synth_command("/bin/ppm".into(), true, None),
            ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice=app.slice", "--", "/bin/ppm", "__tts_synth__"].map(OsString::from)
        );
    }

    #[test]
    fn a_heavier_engine_runs_under_a_memory_cap_and_a_lower_cpu_weight_and_supertonic_as_before() {
        use crate::speech::tts::catalog::{SUPERTONIC, VIENEU_TURBO, VIENEU_TURBO_INT8};
        assert_eq!((memory_max_mb(&SUPERTONIC), memory_max_mb(&VIENEU_TURBO), memory_max_mb(&VIENEU_TURBO_INT8)), (None, Some(2550), Some(1650)));
        assert_eq!(
            synth_command("/bin/ppm".into(), true, memory_max_mb(&VIENEU_TURBO)),
            ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--slice=app.slice", "-p", "MemoryMax=2550M", "-p", "CPUWeight=50", "--", "/bin/ppm", "__tts_synth__"]
                .map(OsString::from)
        );
    }

    #[tokio::test]
    async fn a_command_that_does_not_exist_is_a_failed_start() {
        let _serial = super::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let res = run(&request(dir.path()), RunOptions { command: Some(vec![dir.path().join("nope").into_os_string()]), ..Default::default() }).await;
        assert!(res.error().unwrap().starts_with("the speech process could not start: "), "{res:?}");
    }
}
