use super::*;

/// Speaks the worker's protocol and does what the symbol says; the real worker is tested in `tests.rs`.
const FAKE: &str = r#"
lines.on('line', (line) => {
  const { id, symbol } = JSON.parse(line);
  const say = (more) => process.stdout.write(JSON.stringify({ id, ok: true, result: { pid: process.pid, symbol }, rssMb: 50, ...more }) + '\n');
  const [what, n] = symbol.split('_');
  if (what === 'slow') return setTimeout(say, Number(n));
  if (what === 'spin') for (;;);
  if (what === 'late') { process.stdout.write(JSON.stringify({ id: id - 1, ok: true, result: { symbol: 'late' } }) + '\n'); return say({}); }
  if (what === 'big') return say({ rssMb: 9000 });
  if (what === 'heap') { console.error('FATAL ERROR: JavaScript heap out of memory'); process.exit(134); }
  if (what === 'env') return say({ result: { env: Object.keys(process.env), argv: process.execArgv.join(' ').length } });
  if (what === 'again') return say({ ok: undefined, restart: true });
  if (what === 'no') return say({ ok: false, refused: true, error: 'no tsconfig here' });
  say({});
});
lines.on('close', () => process.exit(0));
"#;

fn limits() -> Limits {
    Limits { script: FAKE, no_room: |_| None, ..Default::default() }
}

struct Bench {
    pool: Pool,
    tmp: tempfile::TempDir,
}

impl Bench {
    fn new(limits: Limits) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        Self { pool: Pool::with(tmp.path(), limits), tmp }
    }
    fn question(&self, root: &str, symbol: &str) -> Question {
        let root = self.tmp.path().join(root);
        std::fs::create_dir_all(&root).unwrap();
        Question { reads: vec![root.clone()], root, symbol: symbol.into(), block_free_gb: 0.0 }
    }
    async fn ask(&self, root: &str, symbol: &str) -> Result<Value, String> {
        self.pool.ask(self.question(root, symbol)).await
    }
    async fn pid(&self, root: &str) -> u32 {
        self.ask(root, "x").await.unwrap()["pid"].as_u64().unwrap() as u32
    }
    fn open(&self) -> usize {
        self.pool.0.entries.lock().unwrap().len()
    }
}

#[cfg(target_os = "linux")]
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.rsplit(')').next().unwrap().trim_start().starts_with('Z'))
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never happened: {what}");
}

#[tokio::test]
async fn chats_asking_about_one_checkout_at_once_share_one_process() {
    let b = Bench::new(limits());
    let all = futures_util::future::join_all((0..8).map(|_| b.pid("a"))).await;
    assert!(all.iter().all(|p| *p == all[0]), "{all:?}");
    assert_ne!(b.pid("b").await, all[0], "another checkout has its own");
    b.pool.stop().await;
}

#[tokio::test]
async fn an_idle_process_ends_by_itself_and_the_next_question_starts_another() {
    let b = Bench::new(Limits { idle: Duration::from_millis(300), ..limits() });
    let first = b.pid("a").await;
    until("the idle process ends", || b.open() == 0).await;
    #[cfg(target_os = "linux")]
    assert!(!alive(first));
    assert_ne!(b.pid("a").await, first);
    b.pool.stop().await;
}

#[tokio::test]
async fn a_third_checkout_takes_the_place_of_the_one_idle_the_longest() {
    let b = Bench::new(limits());
    let (a, second) = (b.pid("a").await, b.pid("b").await);
    assert_eq!(b.pid("a").await, a); // `b` is now the one idle the longest
    b.pid("c").await;
    assert_eq!(b.open(), 2);
    assert_eq!(b.pid("a").await, a, "the one used last stays");
    assert_ne!(b.pid("b").await, second, "the other one had gone");
    b.pool.stop().await;
}

#[tokio::test]
async fn a_checkout_waits_while_every_process_is_busy_and_is_told_when_its_time_is_up() {
    let b = Bench::new(Limits { max: 1, wait: Duration::from_millis(1500), ..limits() });
    b.pid("a").await;
    let (_, served) = tokio::join!(b.ask("a", "slow_500"), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        b.ask("b", "x").await
    });
    assert_eq!(served.unwrap()["symbol"], "x");
    let (_, late) = tokio::join!(b.ask("b", "slow_3000"), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        b.ask("a", "x").await
    });
    assert!(late.unwrap_err().starts_with("No answer within"));
    b.pool.stop().await;
}

#[tokio::test]
async fn a_question_given_up_while_it_waited_never_reaches_the_process() {
    let b = Bench::new(limits());
    b.pid("a").await;
    let busy = b.ask("a", "slow_600");
    let dropped = timeout(Duration::from_millis(100), b.ask("a", "heap"));
    let (busy, dropped) = tokio::join!(busy, async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        dropped.await
    });
    assert!(busy.is_ok() && dropped.is_err());
    assert!(b.ask("a", "x").await.is_ok(), "`heap` would have ended the process");
    b.pool.stop().await;
}

#[tokio::test]
async fn a_late_answer_is_not_taken_for_the_next_one() {
    let b = Bench::new(limits());
    b.pid("a").await;
    let said = b.ask("a", "late_x").await.unwrap();
    assert_eq!(said["symbol"], "late_x", "the stray line before it answered an earlier question");
    b.pool.stop().await;
}

#[tokio::test]
async fn a_process_that_grew_too_big_answers_and_then_ends() {
    let b = Bench::new(limits());
    let first = b.pid("a").await;
    assert_eq!(b.ask("a", "big").await.unwrap()["pid"], first);
    until("the big process ends", || b.open() == 0).await;
    assert_ne!(b.pid("a").await, first);
    b.pool.stop().await;
}

#[tokio::test]
async fn what_goes_wrong_is_said_and_the_next_question_works() {
    let b = Bench::new(Limits { busy: Duration::from_millis(800), ..limits() });
    assert_eq!(b.ask("a", "no").await.unwrap_err(), "no tsconfig here");
    assert!(b.ask("a", "heap").await.unwrap_err().contains("more than the 3 GB"));
    assert!(b.ask("a", "spin").await.unwrap_err().contains("stuck"));
    assert!(b.ask("a", "again").await.unwrap_err().contains("replaced again"));
    assert!(b.ask("a", "x").await.is_ok());
    b.pool.stop().await;
}

#[tokio::test]
async fn no_process_starts_when_the_machine_is_short_of_memory_and_idle_ones_leave() {
    let b = Bench::new(Limits { no_room: |gb| (gb > 5.0).then(|| "Not started: short".into()), ..limits() });
    let mut asked = b.question("a", "x");
    asked.block_free_gb = 10.0;
    assert_eq!(b.pool.ask(asked).await.unwrap_err(), "Not started: short");
    until("the place comes free", || b.open() == 0).await;
    b.pid("a").await;
    until("it is idle", || b.pool.0.entries.lock().unwrap().values().all(|e| e.idle_since.is_some())).await;
    b.pool.close_idle();
    until("the idle process ends", || b.open() == 0).await;
}

#[tokio::test]
async fn a_node_modules_link_that_moved_gets_a_new_process() {
    let b = Bench::new(limits());
    let first = b.pid("a").await;
    let mut asked = b.question("a", "x");
    asked.reads.push(b.tmp.path().join("b"));
    assert_ne!(b.pool.ask(asked).await.unwrap()["pid"], first);
    b.pool.stop().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_server_that_stops_leaves_no_process_even_a_stuck_one() {
    let b = Bench::new(limits());
    let (idle, busy) = (b.pid("a").await, b.pid("b").await);
    let stuck = tokio::spawn({
        let (pool, asked) = (b.pool.clone(), b.question("b", "spin"));
        async move { pool.ask(asked).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    b.pool.stop().await;
    assert!(!alive(idle) && !alive(busy));
    assert_eq!(stuck.await.unwrap().unwrap_err(), STOPPED);
    assert_eq!(b.ask("a", "x").await.unwrap_err(), STOPPED, "nothing starts after the stop");
}

#[tokio::test]
async fn the_process_gets_none_of_the_servers_environment() {
    let b = Bench::new(limits());
    let said = b.ask("a", "env").await.unwrap();
    let known = ["PATH", "HOME", "LANG", "TMPDIR", "XDG_RUNTIME_DIR", "SystemRoot", "TEMP"];
    // What systemd-run (a shell script inside a PPM chat, hence PWD and SHLVL) and the platform add themselves; the server's own would be PPM_*, *_TOKEN, NODE_*, NOTIFY_SOCKET.
    let added = ["PWD", "SHLVL", "_", "INVOCATION_ID", "SYSTEMD_EXEC_PID", "__CF_USER_TEXT_ENCODING"];
    for key in said["env"].as_array().unwrap() {
        let key = key.as_str().unwrap();
        assert!(known.contains(&key) || added.contains(&key), "{key} reached the process");
    }
}

#[test]
fn the_command_line_holds_no_script_and_lets_node_read_only_the_checkout() {
    let line = node_command(Path::new("/n/node"), &["/r".into(), "/m/node_modules".into()]);
    assert!(line.iter().map(|a| a.len() + 3).sum::<usize>() < 1_000);
    let line: Vec<_> = line.iter().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(line[..6], ["/n/node", "--permission", "--allow-fs-read=/r", "--allow-fs-read=/r/*", "--allow-fs-read=/m/node_modules", "--allow-fs-read=/m/node_modules/*"]);
    assert_eq!(line[line.len() - 2..], ["/r", "/m/node_modules"]);
}

#[test]
fn node_is_looked_for_past_the_path_newest_first() {
    let home = tempfile::tempdir().unwrap();
    for v in ["v9.1.0", "v22.13.1", "v24.0.0"] {
        let bin = home.path().join(".nvm/versions/node").join(v).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("node"), "").unwrap();
    }
    let places = node_places(None, home.path());
    let names: Vec<_> = places.iter().filter_map(|p| p.strip_prefix(home.path()).ok()).map(|p| p.iter().nth(3).unwrap().to_str().unwrap()).collect();
    assert_eq!(names, ["v24.0.0", "v22.13.1", "v9.1.0"]);
    assert_eq!((node_version("v22.13.1\n"), node_version("bun")), (Some((22, 13)), None));
}

/// A stuck process whose server was killed: the next server of the same home stops it by name, and no other home's.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_next_server_stops_what_a_killed_one_left_stuck() {
    if !user_scope::available().await {
        eprintln!("skipped: no systemd user manager here");
        return;
    }
    let (mine, other) = (Bench::new(limits()), Bench::new(limits()));
    let leave = |pool: &Pool| {
        let line = user_scope::wrap(["sleep", "60"].map(OsString::from).into(), Some(&format!("{}1-1", pool.unit_prefix())), &[]);
        Command::new(&line[0]).args(&line[1..]).kill_on_drop(true).spawn().unwrap()
    };
    let (mut left, mut spared) = (leave(&mine.pool), leave(&other.pool));
    tokio::time::sleep(Duration::from_millis(700)).await;
    mine.pool.sweep().await;
    assert!(timeout(Duration::from_secs(5), left.wait()).await.is_ok(), "the leftover is still there");
    assert!(spared.try_wait().unwrap().is_none(), "another home's process was stopped");
    let _ = spared.kill().await;
}
