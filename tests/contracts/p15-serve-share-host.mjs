// A server started without a supervisor (`__serve__ <port>`, the live systemd unit) keeps the review address itself
// (ppm/256). Rust only: TS runs it from its supervisor alone. Fake `<home>/bin/cloudflared`, loopback only, inside the
// bwrap of run-p15-supervisor.sh:
//   PPM_RS_BINARY=<binary> tests/contracts/run-p15-supervisor.sh p15-serve-share-host
//
// Cloudflare spreads a tunnel's requests over all its connectors, so "never two at once" is checked by the fake itself:
// each `tunnel run` notes when another one is still alive as it starts.
import { Database } from "bun:sqlite";
import { chmodSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";

const PORT = Number(process.env.PPM_RS_PORT || 8413);
const SECOND_PORT = Number(process.env.PPM_TS_PORT || 8415);
const HOME = process.env.PPM_RS_HOME || "/scratch/rust";
const LOG = join(HOME, "ppm.log");
const BIN = join(HOME, "bin", "cloudflared");
const REVIEW = "review.example.test";
const PPM_HOST = "ppm.example.test";
const PPM_TUNNEL = {
  enabled: false,
  mode: "named",
  namedTunnelToken: "ppm-secret-token-one",
  namedTunnelHostname: PPM_HOST,
  zoneID: "a".repeat(32),
  accountID: "b".repeat(32),
};

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) passed++;
  else failed++;
  if (ok) console.log(`PASS ${label}`);
  else console.log(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail));
}

const read = (path) => {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return "";
  }
};

/** [{ pid, ppid, argv }] of every process that runs. */
function processes() {
  const out = [];
  for (const name of readdirSync("/proc")) {
    if (!/^\d+$/.test(name)) continue;
    const stat = read(`/proc/${name}/stat`);
    const [state, ppid] = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    if (!state || "ZX".includes(state)) continue;
    out.push({ pid: Number(name), ppid: Number(ppid), argv: read(`/proc/${name}/cmdline`).split("\0").slice(0, -1) });
  }
  return out;
}
/** The fake is a shell script: a command it forks (`sleep`) carries its argv until it execs, and is no connector. */
const connectors = () => {
  const all = processes().filter((p) => p.argv.slice(0, 2).includes(BIN) && p.argv.includes("tunnel"));
  return all.filter((p) => !all.some((parent) => parent.pid === p.ppid));
};
const workers = () => processes().filter((p) => p.argv[1] === "__share_host__");
const isAlive = (pid) => processes().some((p) => p.pid === pid);

async function waitFor(fn, timeoutMs = 12_000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      const val = await fn();
      if (val) return val;
    } catch {}
    if (Date.now() >= deadline) return false;
    await Bun.sleep(60);
  }
}

function writeSetting(key, value, dbFile = "ppm-rs.db") {
  const db = new Database(join(HOME, dbFile));
  try {
    db.run("PRAGMA busy_timeout = 5000");
    db.run("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
    db.run("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", [key, JSON.stringify(value)]);
  } finally {
    db.close();
  }
}

function token(dbFile = "ppm-rs.db") {
  const db = new Database(join(HOME, dbFile), { readonly: true });
  try {
    return db.query("SELECT token FROM auth").get().token;
  } finally {
    db.close();
  }
}

async function api(method, path, body, port = PORT, dbFile = undefined) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, {
    method,
    headers: { authorization: `Bearer ${token(dbFile)}`, "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(5_000),
  });
  return (await res.json()).data ?? {};
}
const status = () => api("GET", "/api/share-host/status").catch((e) => ({ error: String(e) }));

/** Status over a raw socket, so that no client tidies the path up first. */
async function rawStatus(port, path) {
  let head = "";
  try {
    const sock = await Bun.connect({
      hostname: "127.0.0.1",
      port,
      socket: {
        open: (s) => void s.write(`GET ${path} HTTP/1.1\r\nHost: ${REVIEW}\r\nConnection: close\r\n\r\n`),
        data: (_s, d) => void (head += Buffer.from(d).toString("latin1")),
      },
    });
    await waitFor(() => head.includes("\r\n\r\n") && (!head.includes("404") || head.length > 400), 1_500);
    sock.end();
  } catch {}
  return { status: Number(head.match(/^HTTP\/\d\.\d (\d+)/)?.[1] ?? 0), gateway: head.includes("There is nothing at this address.") };
}

function freshHome() {
  rmSync(HOME, { recursive: true, force: true });
  mkdirSync(join(HOME, "bin"), { recursive: true });
  mkdirSync(join(HOME, "cf"));
  writeFileSync(
    BIN,
    `#!/bin/sh
H="${HOME}"
if [ -f "$H/stubborn" ]; then trap '' TERM; else trap 'exit 0' TERM INT; fi
case " $* " in
  *" tunnel run "*)
    for f in "$H"/cf/*; do
      p=$(basename "$f")
      case "$(cat "/proc/$p/stat" 2>/dev/null)" in ""|*") Z "*) ;; *) echo "$$ started while $p ran" >> "$H/overlap" ;; esac
    done
    grep service: "$H/cloudflared-share-ingress.yml" > "$H/cf/$$"
    echo '2026-12-03T10:00:01Z INF Registered tunnel connection connIndex=0' >&2 ;;
  *) echo '2026-12-03T10:00:01Z INF |  https://forward-one.trycloudflare.com  |' >&2 ;;
esac
while :; do sleep 0.1; done
`,
  );
  chmodSync(BIN, 0o755);
}

const started = [];
function start(args, env = {}) {
  const log = openSync(LOG, "a");
  const proc = Bun.spawn(["/tools/ppm-server", ...args], {
    stdin: "ignore",
    stdout: log,
    stderr: log,
    env: {
      ...process.env,
      PPM_SUPERVISOR_BACKOFF_BASE_MS: "100",
      PPM_SUPERVISOR_TUNNEL_TIMEOUT_MS: "4000",
      PPM_SUPERVISOR_NETWORK_WAIT_MS: "0",
      PPM_SHARE_HOST_PARENT_CHECK_MS: "300",
      TUNNEL_ORIGIN_CERT: "/scratch/no-cert.pem",
      ...env,
    },
  });
  started.push(proc);
  return proc;
}
const serve = (port = PORT, extra = [], env = { PPM_SHARE_HOST: "1" }) =>
  start(["__serve__", String(port), "0.0.0.0", ...extra], env);
const healthy = (port = PORT) =>
  waitFor(async () => (await fetch(`http://127.0.0.1:${port}/api/health`, { signal: AbortSignal.timeout(1_000) })).ok, 20_000);

/** Waits until reviewers are served by exactly one worker and one connector, other ones than `not`. A worker counts once
 *  it answers on the port the ingress names: its process is seen a moment before (95 ms under load). */
async function settled(not = {}) {
  let seen;
  await waitFor(async () => {
    const [c, w, s] = [connectors(), workers(), await status()];
    if (c.length !== 1 || w.length !== 1 || !s.connected || c[0].pid === not.connector || w[0].pid === not.worker) return false;
    if (!workerPort() || !ingress().includes(`service: http://127.0.0.1:${workerPort()}\n`)) return false;
    if (!(await rawStatus(workerPort(), "/s")).status) return false;
    seen = { connector: c[0].pid, worker: w[0].pid, count: [1, 1] };
    return true;
  });
  if (seen) return seen;
  return { connector: connectors()[0]?.pid, worker: workers()[0]?.pid, count: [connectors().length, workers().length] };
}
const nothingRuns = () => waitFor(() => connectors().length === 0 && workers().length === 0, 6_000);
const one = (s) => s.count[0] === 1 && s.count[1] === 1;
const overlap = () => read(join(HOME, "overlap"));
const ingress = () => read(join(HOME, "cloudflared-share-ingress.yml"));
/** The port in the ingress file when this connector started: what it goes on using, whatever the file says later. */
const connectorPort = (pid) => Number(read(join(HOME, "cf", String(pid))).match(/127\.0\.0\.1:(\d+)/)?.[1] ?? 0);
const workerPort = () => Number(read(join(HOME, ".share-host-port")));
const setEnabled = (enabled) => api("POST", "/api/share-host/enabled", { enabled }).catch(() => ({}));

async function stop(proc, signal = "SIGTERM") {
  const t0 = Date.now();
  proc.kill(signal);
  await Promise.race([proc.exited, Bun.sleep(12_000)]);
  return { exited: proc.exitCode !== null || proc.signalCode !== null, ms: Date.now() - t0 };
}

async function main() {
  // ── Boot with the live machine's settings: public link off, review address on PPM's tunnel ──
  freshHome();
  writeSetting("tunnel", PPM_TUNNEL);
  writeSetting("share_host", { enabled: true, mode: "shared", hostname: REVIEW });
  let server = serve();
  check("server is up", await healthy());
  let now = await settled();
  check("boot: one worker, one connector", one(now), now);
  const argv = connectors()[0]?.argv ?? [];
  check("boot: the connector runs by ingress file, not --url", argv.includes(join(HOME, "cloudflared-share-ingress.yml")) && !argv.includes("--url"), argv);
  const onlyReview = () => {
    const y = ingress();
    return (
      (y.match(/hostname:/g) ?? []).length === 1 &&
      y.includes(`hostname: ${REVIEW}\n    service: http://127.0.0.1:${workerPort()}\n`) &&
      y.trimEnd().endsWith("- service: http_status:404")
    );
  };
  check("boot: the ingress names the review host and 404s the rest", onlyReview(), ingress());
  const st = await status();
  check(
    "boot: Settings shows it running",
    st.canApply && st.running && st.connected && st.url === `https://${REVIEW}` && st.warning === null && !("blocked" in st),
    st,
  );
  const address = await api("GET", "/api/design-shares/address").catch(String);
  check("boot: the Share dialog offers the review address", address.url === `https://${REVIEW}` && address.via === "share-host" && address.warning === null, address);
  check("boot: no status.json", now.worker !== undefined && !existsSync(join(HOME, "status.json")));
  const secret = PPM_TUNNEL.namedTunnelToken;
  check("boot: the token is in no log and no argv", !read(LOG).includes(secret) && !processes().some((p) => p.argv.join(" ").includes(secret)));
  const readyLines = read(LOG).split("\n").filter((l) => l.includes("Share host connector ready"));
  check("boot: the log says so once", readyLines.length === 1, readyLines);
  console.log(`INFO worker ${read(`/proc/${now.worker}/status`).match(/(VmRSS|RssAnon):.*/g)}`);

  // ── The gateway ──
  const gw = workerPort();
  for (const path of ["/", "/api/health", "/s/../api/health", "/s/%2e%2e/api/health", "/ws/global", "/assets/index-x.js", "/sx"]) {
    const r = await rawStatus(gw, path);
    check(`gateway: ${path} is 404`, r.status === 404 && r.gateway, r);
  }
  for (const path of ["/s", "/s/nothing-here", "/assets/share-none.js"]) {
    const r = await rawStatus(gw, path);
    check(`gateway: ${path} reaches PPM`, r.status > 0 && r.status !== 502 && r.status !== 503 && !r.gateway, r);
  }

  // ── Off and on, PPM's public link, and a new token, with a connector that ignores SIGTERM ──
  check("off: applied", (await setEnabled(false)).applied === true);
  check("off: nothing runs", await nothingRuns());
  check("off: Settings can still turn it on", (await status()).canApply === true);
  writeFileSync(join(HOME, "stubborn"), "");
  await setEnabled(true);
  now = await settled();
  check("on: one worker, one connector", one(now), now);

  await api("POST", "/api/tunnel/enabled", { enabled: true });
  await Bun.sleep(800);
  check("public link on: same single connector, still the review host only", connectors().length === 1 && connectors()[0].pid === now.connector && onlyReview(), ingress());

  await setEnabled(false);
  await setEnabled(true);
  now = await settled();
  check("off then on at once: one worker, one connector", one(now), now);

  writeSetting("tunnel", { ...PPM_TUNNEL, namedTunnelToken: "ppm-secret-token-two" });
  await setEnabled(true);
  const before = now;
  now = await settled({ connector: before.connector });
  check("new token: a new connector on the same worker", one(now) && now.connector !== before.connector && now.worker === before.worker, { before, now });

  // ── Crashes ──
  const killed = now.connector;
  if (killed) process.kill(killed, "SIGKILL");
  now = await settled({ connector: killed });
  check("connector killed: another one takes over", one(now) && now.connector !== killed, now);
  const killedWorker = now.worker;
  if (killedWorker) process.kill(killedWorker, "SIGKILL");
  now = await settled({ worker: killedWorker });
  check(
    "worker killed: another one takes over, on the port the connector uses",
    one(now) && now.worker !== killedWorker && onlyReview() && connectorPort(now.connector) === workerPort(),
    { now, connectorPort: connectorPort(now.connector), workerPort: workerPort() },
  );
  const old = { ...now, port: workerPort() };
  if (old.worker) process.kill(old.worker, "SIGKILL");
  const squatter = createServer((s) => s.destroy());
  const took = await waitFor(
    () => new Promise((done) => squatter.once("error", () => done(false)).listen(old.port, "127.0.0.1", () => done(true))),
    400,
  );
  now = await settled(old);
  check(
    "worker killed and its port taken: another one on a new port, and a new connector that uses it",
    took && one(now) && now.worker !== old.worker && now.connector !== old.connector && workerPort() !== old.port &&
      onlyReview() && connectorPort(now.connector) === workerPort(),
    { took, old, now, connectorPort: connectorPort(now.connector), workerPort: workerPort() },
  );
  squatter.close();

  // ── A second server on this folder, with another database ──
  writeSetting("tunnel", PPM_TUNNEL, "ppm.dev.db");
  writeSetting("share_host", { enabled: true, mode: "shared", hostname: REVIEW }, "ppm.dev.db");
  const second = serve(SECOND_PORT, ["dev"]);
  check("second server: up", await healthy(SECOND_PORT));
  await Bun.sleep(1_000);
  const secondStatus = await api("GET", "/api/share-host/status", undefined, SECOND_PORT, "ppm.dev.db").catch(String);
  check(
    "second server: leaves the first one's processes alone",
    connectors().length === 1 && connectors()[0].pid === now.connector && workers().length === 1 && workers()[0].pid === now.worker,
    { now, connectors: connectors(), workers: workers() },
  );
  check(
    "second server: says another server has it",
    secondStatus.canApply === false && /Another PPM server/.test(secondStatus.blocked ?? "") && /\[WARN\].*Another PPM server/.test(read(LOG)),
    secondStatus,
  );
  await stop(second);
  check("second server gone: the first one's processes still run", isAlive(now.connector) && isAlive(now.worker));

  // ── The server is killed hard, with a Port Forwarding tunnel of this folder beside it ──
  const forward = Bun.spawn([BIN, "tunnel", "--url", "http://127.0.0.1:5173"], { stdio: ["ignore", "ignore", "ignore"] });
  started.push(forward);
  await stop(server, "SIGKILL");
  const orphan = now.connector;
  check("server killed: its connector outlives it (the case to clean up)", isAlive(orphan));
  server = serve();
  await healthy();
  await waitFor(() => connectors().filter((p) => p.argv.includes("run") && p.pid !== orphan).length === 1 && workers().length === 1);
  const runs = connectors().filter((p) => p.argv.includes("run"));
  check("after the restart: the old connector is gone, one new one runs", !isAlive(orphan) && runs.length === 1 && workers().length === 1, { orphan, runs });
  check("after the restart: Port Forwarding was left alone", isAlive(forward.pid));
  forward.kill("SIGKILL");
  await forward.exited;

  // ── Clean stop, the connector still ignoring SIGTERM ──
  await settled();
  const end = await stop(server);
  check(
    "SIGTERM: the server exits in time and takes everything along",
    end.exited && end.ms < 9_000 && connectors().length === 0 && workers().length === 0,
    { end, connectors: connectors(), workers: workers() },
  );
  const runCount = readdirSync(join(HOME, "cf")).length;
  check("never two connectors at once", overlap() === "" && runCount >= 6, { overlap: overlap(), runCount });
  check("still no status.json", runCount > 0 && !existsSync(join(HOME, "status.json")));

  // ── Where it must not run ──
  for (const [label, extra, env] of [
    ["--minimal", ["_", "--minimal"], { PPM_SHARE_HOST: "1" }],
    ["a scratch folder without PPM_SHARE_HOST", [], { PPM_SHARE_HOST: "" }],
  ]) {
    const quiet = serve(PORT, extra, env);
    check(`${label}: server is up`, await healthy());
    await Bun.sleep(1_200);
    check(`${label}: nothing runs`, connectors().length === 0 && workers().length === 0, { connectors: connectors(), workers: workers() });
    await stop(quiet);
  }

  // ── Under a supervisor, its own share host is the only one ──
  rmSync(join(HOME, "stubborn"));
  writeSetting("tunnel", PPM_TUNNEL);
  const supervisor = start(["__supervise__", String(PORT), "127.0.0.1"], { PPM_SHARE_HOST: "1" });
  await healthy();
  await settled();
  await Bun.sleep(1_000);
  now = await settled();
  const parent = Number(read(`/proc/${now.worker}/stat`).split(") ")[1]?.split(" ")[1]);
  check("__supervise__: one worker, one connector, both the supervisor's", one(now) && parent === supervisor.pid, { now, parent });
  await stop(supervisor);
  check("__supervise__: gone with it", await nothingRuns());
  check("__supervise__: never two connectors at once", overlap() === "", overlap());
}

try {
  await main();
} catch (e) {
  check("the script ran to its end", false, String(e?.stack ?? e));
} finally {
  for (const p of started) p.kill("SIGKILL");
  for (const p of [...connectors(), ...workers()]) {
    try {
      process.kill(p.pid, "SIGKILL");
    } catch {}
  }
}
if (failed) {
  const lines = read(LOG).split("\n").filter((l) => l.includes("share-host"));
  console.log(`--- ppm.log (share-host lines) ---\n${lines.slice(-60).join("\n")}`);
}
console.log(`SUMMARY p15-serve-share-host: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
