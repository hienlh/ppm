/**
 * Supervisor process — long-lived parent that manages server child + tunnel child.
 * Respawns children on crash with exponential backoff.
 * Health-checks server (/api/health) and tunnel URL (public probe).
 * Entry: __supervise__ <port> <host> [profile] [--share]
 */
import type { Subprocess } from "bun";
import { resolve } from "node:path";
import {
  readFileSync, writeFileSync, existsSync, mkdirSync, openSync, closeSync,
  unlinkSync, statSync,
} from "node:fs";
import { getPpmDir } from "./ppm-dir.ts";
import { rotateIfOversized, MAX_LOG_BYTES, STDIO_IS_LOG_ENV } from "./log-rotate.ts";
import { createLogger, installFileLogSink, type LogLevel } from "./logger.ts";
import { isCompiledBinary } from "./autostart-generator.ts";
import { cleanupStaleBinaryUpgradeArtifacts } from "./binary-upgrade-swap.ts";
import {
  type SupervisorState,
  getState, setState, waitForResume, triggerResume,
  readAndDeleteCmd, readStatus, updateStatus, writeStatus, statusWrittenAt,
  STATUS_FILE, PID_FILE,
} from "./supervisor-state.ts";
import { resolveTunnelConfig, type ResolvedTunnelConfig, type TunnelMode } from "./named-tunnel/named-tunnel-config.ts";
import { readTunnelConfigFresh, chooseTunnelSpawn } from "./named-tunnel/named-tunnel-runtime.ts";
import { waitForLogLine } from "./named-tunnel/named-tunnel-readiness.ts";
import { nextNamedRetryDelayMs } from "./named-tunnel/named-tunnel-retry.ts";
import { waitForCloudflareReachable } from "./named-tunnel/network-ready.ts";
import { decideNamedProbeAction, publicHostnameIsOurs } from "./named-tunnel/named-tunnel-probe-state.ts";
import { isCloudflaredPid } from "./tunnel-registry.service.ts";
import { getQuickTunnelArgs } from "./cloudflared.service.ts";
import { ppmIngressRunArgs } from "./share-host/share-host-args.ts";
import {
  initShareHost, reloadShareHost, reconcileShareHost, stopShareHost, ppmConnectorRoutesByHostname,
  routesForPpmConnector, notePpmConnectorReady, PLAIN_PPM_ROUTES, type PpmConnectorRoutes,
} from "./share-host/share-host-supervision.ts";
import { startStoppedPage, stopStoppedPage } from "./supervisor-stopped-page.ts";
import { sdNotify, withoutNotifySocket } from "./sd-notify.ts";
import {
  killProcessTree, killTreeByLineage, killTreeByLineageSync, snapshotServerDescendants, reapTrackedDescendants,
  findPortListenerPid, isPpmProcess, collectProcessTree, terminateTree,
} from "./windows-process-tree.ts";
import { reapZombiePortOrphans } from "./windows-zombie-port-reaper.ts";
import {
  SERVER_PORT_FILE, resolveTargetPort, _resetTargetCache,
} from "./edge-target-resolver.ts";
import { EDGE_PRIOR_DEATHS_ENV } from "./edge-forwarder.ts";
import { EDGE_RECYCLE_EXIT_CODE, edgeOverLimit, edgeRecycleLimitMB } from "./edge-recycle-policy.ts";
import { readProcessPrivateMB } from "./memory-diagnostics-native.ts";
import { PLIST_LABEL } from "./autostart-generator.ts";
import { logPriorityRaise } from "./process-priority.ts";
import { installSpawnHandleGuard } from "./windows-socket-inheritance.ts";
import { waitForReplacement } from "./supervisor-self-replace-wait.ts";
import { readThreadSnapshot, describeThreadSnapshot, type ThreadSnapshot } from "./process-thread-snapshot.ts";
import { readMachineCpuTimes, machineBusyFraction, type MachineCpuTimes } from "./machine-cpu.ts";
import { uptime as osUptime } from "node:os";
import { previousSupervisorDied, readPreviousRunDeath } from "./restart-news/previous-run-death.ts";
import { describeCommit, readSystemCommit } from "./system-commit.ts";
import { readPulse } from "./memory-pulse.ts";
import {
  healthMissCounts, MAX_MEMORY_WAIT_MS, MEMORY_POLL_MS, memoryExhausted, oomBackoffMs, oomExitReason,
} from "./supervisor-memory-guard.ts";
import { clearRestartRequest, dropStaleRestartRequest, peekRestartRequester, requesterNote, startReasonEnv, takeRestartRequest, writeRestartRequest, type StartReason } from "./restart-news/start-reason.ts";
import { decideRecycle, initialRecycleState, serverRecycleLimitMB, supervisorRecycleLimitMB, type RecycleLimits } from "./process-recycle-policy.ts";
import { readServerActivity } from "./server-activity-file.ts";
import { dropOrderedStop, writeOrderedStop } from "./restart-news/ordered-stop-note.ts";
import {
  decideServerExit, healthKillApplies, healthProbeAnswered, initialStartReason, restartWithoutChildReason, resumeAfterPauseReason, resumeAfterStopReason,
  REVIVE_REASON, UPGRADE_FAILED_REASON, type HealthKillMark,
} from "./restart-news/supervisor-start-reason.ts";

// ─── Constants ─────────────────────────────────────────────────────────
const MAX_RESTARTS = 10;
const BACKOFF_BASE_MS = 1000;
const BACKOFF_MAX_MS = 60_000;
const STABLE_WINDOW_MS = 300_000;       // 5min stable → reset restart counter
const SERVER_HEALTH_INTERVAL_MS = 30_000;
const SERVER_HEALTH_FAIL_THRESHOLD = 3;
const PORT_PROBE_TIMEOUT_MS = 2000;         // a bind probe must never stall the server spawn
const SERVER_REVIVE_AFTER_MS = 90_000;      // > BACKOFF_MAX_MS, so crash backoff is never mistaken for a stall
const TUNNEL_PROBE_INTERVAL_MS = 30_000;    // 30s — adopted tunnels have no `exited` promise
const TUNNEL_ZOMBIE_THRESHOLD = 10;         // ~5min @ 30s probe — only regenerate a truly-zombied URL (process alive, edge dropped). cloudflared self-heals transient QUIC drops, so don't kill it early.
const TUNNEL_URL_REGEX = /https:\/\/(?!api\.)[a-z0-9-]+\.trycloudflare\.com/;
const NAMED_TUNNEL_READY_REGEX = /Registered tunnel connection/;
const UPGRADE_CHECK_INTERVAL_MS = 900_000;  // 15min
const UPGRADE_SKIP_INITIAL_MS = 300_000;    // 5min delay before first check
const DB_BACKUP_INTERVAL_MS = 3_600_000;    // 1h — the recovery-point target
const DB_BACKUP_START_DELAY_MS = 30_000;    // let the server settle before the first snapshot
const DB_BACKUP_STALE_WARN_MS = 21_600_000; // 6h — snapshots stopped happening
const SELF_REPLACE_TIMEOUT_MS = 30_000;     // 30s to wait for new supervisor
const EDGE_PROBE_INTERVAL_MS = 10_000;      // the public port is dark while the edge is down — check often
const SERVER_PORT_MIRROR_TIMEOUT_MS = 30_000; // how long to wait for the server to publish its port
const LOG_ROTATE_INTERVAL_MS = 60_000;      // how often ppm.log is checked against its cap

const logFile = () => resolve(getPpmDir(), "ppm.log");
const restartingFlag = () => resolve(getPpmDir(), ".restarting");
const serverShutdownFile = () => resolve(getPpmDir(), ".server-shutdown");

// ─── State ─────────────────────────────────────────────────────────────
let serverChild: Subprocess | null = null;
let tunnelChild: Subprocess | null = null;
let tunnelUrl: string | null = null;
let tunnelPort: number | null = null; // origin port the live tunnel targets
let adoptedTunnelPid: number | null = null; // PID of tunnel kept alive across upgrade
// PID of the edge forwarder. Like the tunnel it is spawned detached so it
// survives self-replace, so a new supervisor adopts it rather than respawning.
let edgePid: number | null = null;
let edgeProbeTimer: ReturnType<typeof setInterval> | null = null;
// Deaths the edge probe saw in a row. An edge that cannot bind dies again within a second of
// every respawn, so without this the same lines repeat every 10s while the public port is dark.
let edgeDeathStreak = 0;
const EDGE_DEATHS_BEFORE_ERROR = 3;
// The edge's private bytes at the supervisor's last reading (Windows only; see
// edge-recycle-policy.ts). Read on every 10s probe tick (one OpenProcess call), so it is
// over the limit well before the edge, which needs two over-limit minutes in a row,
// recycles; it is also the figure the replacement line reports.
let lastEdgePrivateMB: number | undefined;
// While the edge is over its limit it may exit to recycle at any moment. An edge this
// supervisor spawned reports that through its exit event; an adopted one has no handle,
// so it is polled this often instead of every 10s, which keeps the port's gap short.
const EDGE_RECYCLE_WATCH_MS = 250;
let edgeRecycleWatch: ReturnType<typeof setInterval> | null = null;
// Set just before the old edge goes away, consumed by the next spawnEdge to log one line
// naming both PIDs.
let edgeReplacing: { oldPid: number; privateMB: number | undefined; reason: string } | null = null;
// The loopback port our own server child published. Cleared on every respawn so
// a stale value never fights the incoming generation. Once set, it makes the
// supervisor the authority on what `.server-port` should contain.
let serverPublishedPort: number | null = null;
let shuttingDown = false;
// True while a crashed server waits out its backoff before being respawned.
let serverBackoffPending = false;
// Monotonic token for the authoritative tunnel loop. Every EXTERNAL (re)start
// bumps it; a loop whose captured generation is stale must exit instead of
// respawning, so restarts never leave two concurrent spawnTunnel loops racing
// (the old leak that spawned dozens of orphaned cloudflared processes).
let tunnelGeneration = 0;
// Throttle tunnel regeneration. A quick-tunnel URL rotation spawns a NEW
// cloudflared → trycloudflare rate-limits quick tunnels per source IP, so a
// sleep/wake storm that regenerates hundreds of times gets the whole IP
// throttled and NO new tunnel can register ("control stream encountered a
// failure while serving"). Never rotate more than once per this window.
let lastTunnelRegenAt = 0;
const TUNNEL_REGEN_MIN_INTERVAL_MS = 300_000; // 5min

// Named-tunnel state. `namedTunnelMode` is a synchronous cache refreshed at
// exactly three points (startup, start of spawnTunnel, retunnel dispatch) —
// every OTHER reader (restartTunnel, adoptTunnel, the probe) must read this
// cache, never `configService` (a separate process, stale here) nor a fresh
// async DB read (would reorder the startup adopt/probe-before-spawn race).
let namedTunnelMode: ResolvedTunnelConfig | null = null;
// Effective master switch: the argv flag AND `tunnel.enabled` from config.
// Module-level rather than a local because the SIGUSR1 and Windows-command
// handlers close over it before startup reaches the config read, and because
// `retunnel` flips it live when the user toggles the switch.
let tunnelSharingEnabled = false;
// The mode of the tunnel actually spawned (as opposed to `namedTunnelMode`,
// which is merely the persisted intent) — a token failure leaves config=named
// but live=quick, and every status write / throttle / restart decision must
// key off what's actually running.
let lastSpawnMode: TunnelMode = "quick";
// How long to wait for the network before attempting a named tunnel.
const NETWORK_WAIT_MS = 60_000;
// Falling back to quick used to be permanent until the next supervisor start.
// These drive a bounded set of retries so a transient failure (network not up
// yet after a resume) heals itself instead of leaving the hostname dark.
let namedRetryAttempt = 0;
let namedRetryTimer: ReturnType<typeof setTimeout> | null = null;
// A retry that finds the machine still offline re-arms the same rung instead
// of burning it. Bounded so a laptop left off the network doesn't log a
// deferral every minute for the rest of its uptime.
let namedRetryDeferrals = 0;
const MAX_NAMED_RETRY_DEFERRALS = 10;
// Set once the named probe has already tried a restart-and-hope; a second
// consecutive failure then warns and stops instead of looping kills forever.
let namedProbeRestartAttempted = false;
// Two distinct states, deliberately worded differently: the first is "we are
// looking into it", the second is "we tried and it is still dark".
const NAMED_WARNING_CHECKING = "checking the connection to your domain…";
const NAMED_WARNING_UNREACHABLE = "hostname unreachable — check DNS/Cloudflare";

// Module-level refs for softStop (needs access to respawn args)
let _serverArgs: string[] = [];
let _logFd: number = -1;
let _opts: { port: number; host: string; share: boolean } = { port: 8080, host: "0.0.0.0", share: false };

let serverRestarts = 0;
let lastServerCrash = 0;
/** Restarts after an out-of-memory exit, counted apart from crashes (`supervisor-memory-guard.ts`). */
let oomRestarts = 0;
let lastOomRestart = 0;
/** Since when health probes have been failing with memory exhausted; null when memory is fine. */
let healthLowMemorySince: number | null = null;
let tunnelRestarts = 0;
let lastTunnelCrash = 0;

let healthFailCount = 0;
// Set when the health check kills the server, so its exit is reported as the watchdog's, not a crash.
// Tied to the pid it killed and cleared at every exit, so a kill that failed never labels a later one.
let healthKillMark: HealthKillMark | null = null;
let noServerChildCycles = 0; // consecutive health cycles with no server child
let tunnelFailCount = 0;
let serverRestartRequested = false; // SIGUSR2 flag — skip backoff on next crash
/** Memory recycle (`startProcessRecycle`): one reading a minute, state carried between them. */
const PROCESS_RECYCLE_INTERVAL_MS = 60_000;
let processRecycleTimer: ReturnType<typeof setInterval> | null = null;
let recycleState = initialRecycleState();
let recycleWaitingFor: "supervisor" | "server" | null = null;
let recycleInProgress = false;

// Timers for cleanup
let healthTimer: ReturnType<typeof setInterval> | null = null;
let tunnelProbeTimer: ReturnType<typeof setInterval> | null = null;
let heartbeatTimer: ReturnType<typeof setInterval> | null = null;
let upgradeCheckTimer: ReturnType<typeof setInterval> | null = null;
let dbBackupTimer: ReturnType<typeof setInterval> | null = null;
let upgradeDelayTimer: ReturnType<typeof setTimeout> | null = null;
let cloudMonitorTimer: ReturnType<typeof setInterval> | null = null;
let descendantSnapshotTimer: ReturnType<typeof setInterval> | null = null; // win32 only
let cloudConnected = false; // tracks whether we've initiated a cloud WS connection

// Saved at startup for self-replace
let originalArgv: string[] = [];

// ─── Logging ───────────────────────────────────────────────────────────

const supervisorLog = createLogger("supervisor");

/**
 * The supervisor's own lines, through the shared logger (and so its level and redaction).
 * Under systemd its stderr is the journal, and the sink installed at the entry point below
 * echoes each line there as well; when stderr already is ppm.log (the replacement supervisor
 * of a self-upgrade is spawned that way) the echo is skipped rather than written twice.
 */
function log(level: "DEBUG" | "INFO" | "WARN" | "ERROR" | "FATAL", msg: string) {
  supervisorLog[level.toLowerCase() as LogLevel](msg);
}

let logRotateTimer: ReturnType<typeof setInterval> | null = null;

/**
 * Keep ppm.log under its cap. Only the supervisor does this.
 *
 * It is the long-lived owner of the descriptor every child was handed, and two
 * processes truncating one file would race. Deliberately *not* run once at
 * startup: the first rotation of a log that has been left to grow copies the
 * whole of it, and doing that during boot adds to the one stall this work is
 * trying to remove. The first tick is a minute away and nothing is worse for
 * waiting.
 */
function startLogRotation() {
  if (logRotateTimer) return;
  logRotateTimer = setInterval(() => {
    if (rotateIfOversized(logFile())) {
      log("INFO", `Rotated ppm.log at cap ${Math.round(MAX_LOG_BYTES / 1048576)} MB`);
    }
  }, LOG_ROTATE_INTERVAL_MS);
  logRotateTimer.unref?.();
}

// ─── Backoff calc ──────────────────────────────────────────────────────
function backoffDelay(restartCount: number): number {
  return Math.min(BACKOFF_BASE_MS * 2 ** (restartCount - 1), BACKOFF_MAX_MS);
}

// ─── Probe/spawn gate ──────────────────────────────────────────────────
// On Windows, spawning a child with fd stdio turns on handle inheritance for
// the whole process, so EVERY inheritable handle — including a port-probe
// listener that happens to be open at that instant — is duplicated into the
// child. The child (cloudflared, server) never closes the copy, the kernel
// keeps the port in LISTEN, and the server child can never bind: startup
// crash-loops with "port still in use" while netstat blames the supervisor.
// Serialize all bind probes and all child spawns through this gate so a probe
// socket is never open across a CreateProcess. Never nest gated calls.
let probeSpawnGate: Promise<unknown> = Promise.resolve();
function withProbeSpawnGate<T>(fn: () => Promise<T> | T): Promise<T> {
  const run = probeSpawnGate.then(fn);
  probeSpawnGate = run.catch(() => {});
  return run;
}

// ─── Port recovery ─────────────────────────────────────────────────────
// The probe socket really listens, so clients retrying against the port (browser
// tabs, extension/chat WebSockets after a server restart) can connect to it. An
// open connection makes close(cb) wait forever, which used to hang spawnServer
// before it ever spawned — supervisor alive, tunnel alive, nothing serving.
// Hence: drop incoming connections, and never let the probe outlive the timeout.
function isPortBindable(port: number, host: string): Promise<boolean> {
  // Gated: the probe listener must never be open while a child is spawned,
  // or the child inherits the socket handle and wedges the port (see gate).
  return withProbeSpawnGate(() => new Promise<boolean>((resolve) => {
    const net = require("node:net") as typeof import("node:net");
    let settled = false;
    const finish = (bindable: boolean) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve(bindable);
    };
    const timer = setTimeout(() => {
      log("WARN", `Port probe for ${port} timed out — treating as unbindable`);
      try { tester.close(); } catch {}
      finish(false);
    }, PORT_PROBE_TIMEOUT_MS);
    const tester = net.createServer();
    tester.on("connection", (socket) => socket.destroy());
    tester.once("error", () => finish(false));
    tester.once("listening", () => tester.close(() => finish(true)));
    tester.listen(port, host);
  }));
}

/**
 * Resolve a port the next server child can actually bind. Returns `preferred`
 * unchanged on the happy path.
 *
 * Windows: after a hibernate/resume the previous server's orphaned child can
 * keep the listening socket open via an inherited handle the OS will not
 * release (a "zombie port"). Binding the same port then fails forever, so we
 * reap orphans and, as a last resort, fall back to a nearby port.
 *
 * POSIX: no such failure mode — a busy port means a live listener. We reclaim
 * our own orphans but NEVER fall back, because a fallback turns a duplicate
 * launch into a second full instance instead of a visible error.
 */
async function ensureBindablePort(preferred: number, host: string): Promise<number> {
  if (await isPortBindable(preferred, host)) return preferred;

  if (process.platform === "win32") {
    await reapServerOrphans().catch(() => {});
    const holderPid = findPortListenerPid(preferred);
    if (holderPid > 0) {
      let alive = false;
      try { process.kill(holderPid, 0); alive = true; } catch {}
      if (holderPid === process.pid) {
        // The LISTEN entry is our own leaked probe socket, kept open by a
        // child that inherited the handle at spawn time. killProcessTree here
        // would kill THIS supervisor (and everything under it) — the exact
        // "starts then dies, status.json says running" failure. Bounce the
        // tunnel instead: cloudflared is the detached child holding the
        // inherited handle, and replacing it releases the port.
        log("WARN", `Port ${preferred} LISTEN owned by this supervisor — leaked probe handle inherited by a child; bouncing tunnel to release it`);
        restartTunnel(preferred);
        await Bun.sleep(1500);
      } else if (alive && isPpmProcess(holderPid)) {
        log("WARN", `Port ${preferred} held by stale PPM process (PID ${holderPid}) — reclaiming`);
        killProcessTree(holderPid);
        await Bun.sleep(800);
      } else if (!alive) {
        // Zombie socket: LISTEN entry owned by a dead PID, handle kept open by
        // orphaned descendants that inherited it (daemonized chat-tool debris
        // the tracked-descendant snapshot never saw). Hunt and kill them by
        // exact PID so the port frees WITHOUT falling back to another port —
        // a port move forces a tunnel restart and rotates the public URL.
        const protect = new Set<number>(
          [process.pid, serverChild?.pid, tunnelChild?.pid, adoptedTunnelPid]
            .filter((p): p is number => typeof p === "number"),
        );
        const reaped = await reapZombiePortOrphans(preferred, protect, (m) => log("INFO", m))
          .catch(() => 0);
        if (reaped > 0) await Bun.sleep(800);
      }
    }
    if (await isPortBindable(preferred, host)) return preferred;

    // Still blocked — a zombie socket Windows will not release. Pick a nearby
    // port so the backend stays up; the caller re-points the tunnel.
    for (let p = preferred + 1; p <= preferred + 20; p++) {
      if (await isPortBindable(p, host)) {
        log("WARN", `Port ${preferred} unbindable (zombie socket) — falling back to ${p}`);
        return p;
      }
    }
    log("ERROR", `No bindable port in [${preferred}, ${preferred + 20}] — keeping ${preferred}`);
    return preferred;
  }

  // ── POSIX ────────────────────────────────────────────────────────────────
  // There is no zombie-socket failure mode here: a busy port means something is
  // genuinely listening. Never move to another port — that is what silently
  // turned every extra supervisor into a full duplicate instance (7 of them,
  // each with its own public tunnel) instead of failing visibly.
  const holderPid = findPortListenerPid(preferred);
  if (holderPid > 0 && holderPid !== process.pid && isPpmProcess(holderPid)) {
    // Our own leaked server/agents from a previous generation. Reap and retry.
    log("WARN", `Port ${preferred} held by orphaned PPM process (PID ${holderPid}) — reclaiming`);
    killProcessTree(holderPid);
    await Bun.sleep(800);
    if (await isPortBindable(preferred, host)) return preferred;
  }

  log(
    "ERROR",
    holderPid > 0
      ? `Port ${preferred} is held by PID ${holderPid} and could not be reclaimed. Not falling back to another port — that would start a duplicate PPM. Run 'ppm stop', or free the port.`
      : `Port ${preferred} is unbindable and no listener could be identified. Not falling back to another port.`,
  );
  return preferred;
}

/**
 * Kill the current tunnel (child or adopted) and spawn a fresh one at `port`.
 * The trycloudflare URL will change — unavoidable, the old quick-tunnel session
 * is dead. Fire-and-forget: spawnTunnel's own loop owns liveness afterwards.
 */
/** Cancel a pending named retry — a newer decision supersedes it. */
function cancelNamedRetry(): void {
  if (namedRetryTimer) { clearTimeout(namedRetryTimer); namedRetryTimer = null; }
}

/**
 * After a downgrade to quick, try named again on a bounded backoff.
 *
 * Re-checks everything at fire time rather than trusting the state captured
 * when the timer was set: the user may have switched to quick deliberately, a
 * `retunnel` may already have restored named, or the supervisor may be going
 * down. Any of those makes the retry pointless or actively wrong.
 */
function scheduleNamedRetry(port: number): void {
  cancelNamedRetry();
  const delay = nextNamedRetryDelayMs(namedRetryAttempt);
  if (delay === null) {
    log("WARN", "Named tunnel still failing after the last retry — staying on the quick URL");
    return;
  }
  const attemptNumber = namedRetryAttempt + 1;
  log("INFO", `Named tunnel downgraded to quick — retrying in ${Math.round(delay / 1000)}s (#${attemptNumber})`);
  namedRetryTimer = setTimeout(() => {
    namedRetryTimer = null;
    if (shuttingDown || getState() !== "running") return;
    if (namedTunnelMode?.mode !== "named") return; // user switched to quick meanwhile
    if (lastSpawnMode === "named") return;         // already recovered
    // Restarting tears down the quick tunnel that is currently serving the
    // machine, so only do it once the network can actually carry a connector —
    // otherwise a still-offline laptop loses its working temporary URL too and
    // gets a new one for nothing. Offline: re-arm the same rung, don't burn it.
    void waitForCloudflareReachable({ timeoutMs: 5_000, intervalMs: 1_000 }).then((reachable) => {
      if (shuttingDown || getState() !== "running") return;
      if (namedTunnelMode?.mode !== "named" || lastSpawnMode === "named") return;
      if (!reachable) {
        if (++namedRetryDeferrals > MAX_NAMED_RETRY_DEFERRALS) {
          log("WARN", "Named retry abandoned — network still down after repeated attempts");
          return;
        }
        log("INFO", `Named retry #${attemptNumber} deferred — network still down`);
        scheduleNamedRetry(port);
        return;
      }
      namedRetryDeferrals = 0;
      namedRetryAttempt = attemptNumber;
      log("INFO", `Retrying the named tunnel (#${attemptNumber})`);
      restartTunnel(port);
    });
  }, delay);
  namedRetryTimer.unref?.();
}

/**
 * Called once per successful spawn: arm the retry ladder when we had to fall
 * back to quick, clear it the moment named is actually live again.
 */
function noteSpawnOutcomeForNamedRetry(mode: TunnelMode, downgraded: boolean, port: number): void {
  if (mode === "named") {
    cancelNamedRetry();
    namedRetryAttempt = 0;
    namedRetryDeferrals = 0;
    return;
  }
  if (downgraded) scheduleNamedRetry(port);
}

function restartTunnel(port: number) {
  lastTunnelRegenAt = Date.now();
  if (tunnelChild) { try { tunnelChild.kill(); } catch {} tunnelChild = null; }
  if (adoptedTunnelPid) { try { process.kill(adoptedTunnelPid, "SIGTERM"); } catch {} adoptedTunnelPid = null; }
  tunnelUrl = null;
  if (lastSpawnMode === "named") {
    // The named URL is pinned to the configured hostname — it must never
    // flicker null mid-respawn, or every client watching status.json sees a
    // dead share link for the few seconds the connector takes to reconnect.
    updateStatus({ tunnelPid: null });
  } else {
    updateStatus({ shareUrl: null, tunnelPid: null, tunnelPort: null });
  }
  spawnTunnel(port).catch((e) => log("ERROR", `restartTunnel failed: ${e}`));
}

/**
 * Tear the tunnel down for good because the master switch went off — as opposed
 * to `restartTunnel`, which kills in order to respawn.
 *
 * Bumping the generation is the load-bearing part: the running spawn loop is
 * awaiting its child's `exited` and would otherwise treat the kill as a crash
 * and respawn. The probe needs no stopping — it returns early once there is no
 * `tunnelUrl` and no live process.
 */
function stopTunnelForDisable(): void {
  tunnelGeneration++;
  cancelNamedRetry();
  namedRetryAttempt = 0;
  if (tunnelChild) { try { tunnelChild.kill(); } catch {} tunnelChild = null; }
  if (adoptedTunnelPid) { try { process.kill(adoptedTunnelPid, "SIGTERM"); } catch {} adoptedTunnelPid = null; }
  tunnelUrl = null;
  tunnelPort = null;
  updateStatus({ shareUrl: null, tunnelPid: null, tunnelPort: null });
}

// ─── Server shutdown ───────────────────────────────────────────────────
// On Windows the server's Claude SDK grandchildren are node-spawned (the
// provider forces `executable: "node"`), so they live OUTSIDE Bun's job
// object. If the server child exits gracefully on its own, those
// grandchildren orphan and keep the inherited listening socket open →
// zombie port. They can only be reaped by tree-killing WHILE the parent is
// still alive, so on Windows we tree-kill immediately rather than waiting
// for a graceful self-exit (which would let the orphans escape). This
// mirrors the POSIX process-group kill used on macOS/Linux.
/**
 * Processes no server-tree kill may touch: this supervisor, the edge, the tunnel and the
 * share host. None of them belongs to the server, but each was started by a supervisor
 * whose PID a server descendant can later reuse (see `startedNoEarlierThan`).
 */
function protectedPids(): number[] {
  const status = readStatus();
  return [
    process.pid, edgePid, adoptedTunnelPid, tunnelChild?.pid,
    status.edgePid, status.tunnelPid, status.shareHostPid, status.shareHostTunnelPid,
  ].filter((p): p is number => typeof p === "number" && p > 0);
}

/** Reap the tracked server orphans, never a protected process. */
function reapServerOrphans(): Promise<number> {
  return reapTrackedDescendants((m) => log("INFO", m), protectedPids());
}

/**
 * Leaves the next server a note that this stop was ordered, and why. On Windows the server is ended
 * with TerminateProcess and never writes its own stop, so without the note every deliberate restart
 * would read as "did not shut down cleanly" (`restart-news/ordered-stop-note.ts`).
 */
function noteOrderedStop(pid: number | undefined, why: string): void {
  try { writeOrderedStop(getPpmDir(), pid, why); } catch { /* the next start reads it as unexplained */ }
}

function requestServerShutdown(child: Subprocess, why: string, timeoutMs: number = 2000): Promise<void> {
  noteOrderedStop(child.pid, why);
  return new Promise<void>((resolve) => {
    const pid = child.pid;
    if (process.platform === "win32") {
      // Walked by creation time and sparing the protected processes: `taskkill /T` follows
      // parent PIDs as they stand, and the server tree reuses PIDs fast enough to reach the
      // edge or this supervisor through one. The reap then catches orphans whose parent
      // chain already broke (they would keep the inherited listening socket: zombie port).
      void killTreeByLineage(pid, protectedPids())
        .catch(() => {})
        .then(() => reapServerOrphans())
        .finally(() => resolve());
    } else {
      // Snapshot the tree BEFORE signalling: the Claude SDK grandchildren are
      // not in their own process group, so once the server exits they reparent
      // to init and become unfindable — while still holding the inherited
      // listening socket. That leak is what wedged the port and let a second
      // supervisor fall back to another port and run as a duplicate.
      const tree = collectProcessTree(pid);
      let settled = false;
      const finish = () => { if (!settled) { settled = true; resolve(); } };

      try { child.kill("SIGTERM"); } catch {}

      const timer = setTimeout(() => {
        terminateTree(tree, 0).finally(finish);
      }, timeoutMs);

      child.exited
        .catch(() => {})
        .then(() => {
          clearTimeout(timer);
          // Even after a clean server exit the grandchildren can survive; reap
          // the snapshot regardless of how the parent went down.
          return terminateTree(tree, Math.min(timeoutMs, 2000));
        })
        .finally(finish);
    }
  });
}

// ─── Edge forwarder management ─────────────────────────────────────────
// The edge owns the PUBLIC port and forwards to the server's loopback port.
// It exists so the server never needs a stable port: cloudflared stays pinned
// to the edge, so a server port move can no longer rotate the public URL.
// The edge spawns no children, so unlike the server its listening socket can
// never be inherited and its port can never zombie.

/** Argv for re-invoking this binary (or source tree) as the edge process. */
function edgeCmd(publicPort: number, host: string): string[] {
  const args = ["__edge__", String(publicPort), host];
  return isCompiledBinary()
    ? [process.execPath, ...args]
    : [process.execPath, "run", resolve(import.meta.dir, "edge-forwarder.ts"), ...args];
}

/**
 * Spawn the edge detached so it outlives this supervisor's self-replace.
 *
 * `Bun.spawn` would tie it to the supervisor's job object on Windows and kill
 * it the moment the old supervisor exits during an upgrade — the same reason
 * spawnTunnel uses node's detached spawn. Gated on the probe mutex: fd stdio
 * enables handle inheritance, and spawning while a port probe is open would
 * hand the edge a listener handle.
 */
async function spawnEdge(publicPort: number, host: string, logFd: number): Promise<void> {
  const [bin, ...args] = edgeCmd(publicPort, host);
  const { spawn: nodeSpawn } = require("node:child_process") as typeof import("node:child_process");
  const proc = await withProbeSpawnGate(() => nodeSpawn(bin!, args, {
    detached: true,
    windowsHide: true,
    stdio: ["ignore", "ignore", logFd] as ["ignore", "ignore", number],
    // Told that its stderr is ppm.log (Windows cannot work that out, see logger.ts), and how
    // many edges died before it, so a bind failure on every respawn is not logged as news.
    env: { ...withoutNotifySocket(process.env), [STDIO_IS_LOG_ENV]: "1", [EDGE_PRIOR_DEATHS_ENV]: String(edgeDeathStreak) },
  }));
  proc.unref();
  // A stop that began while this spawn waited for the gate already ran its edge kill, with
  // no PID to kill: take this edge down now, or it outlives the supervisor on the port.
  // Not during an upgrade: selfReplace also sets `shuttingDown`, the new supervisor adopts
  // the edge, and an upgrade that fails resumes with this one rather than with no edge.
  if (shuttingDown && getState() !== "upgrading") {
    try { if (proc.pid) process.kill(proc.pid, "SIGKILL"); } catch {}
    return;
  }
  edgePid = proc.pid ?? null;
  lastEdgePrivateMB = undefined;
  updateStatus({ edgePid });
  if (edgeReplacing) {
    const { oldPid, privateMB, reason } = edgeReplacing;
    edgeReplacing = null;
    const mem = privateMB === undefined ? "private unknown" : `${privateMB}MB private`;
    log("INFO", `Edge forwarder replaced: PID ${oldPid} (${mem}, limit ${edgeRecycleLimitMB()}MB, ${reason}) → PID ${edgePid} on ${host}:${publicPort}`);
  } else {
    log(edgeDeathStreak > 1 ? "DEBUG" : "INFO", `Edge forwarder started on ${host}:${publicPort} (PID: ${edgePid}, detached)`);
  }
  // A recycling edge has already released the port: start its successor now rather than
  // at the next probe tick, so the port is dark for a process start, not up to 10s.
  const spawnedPid = edgePid;
  proc.once("exit", (code) => {
    if (code !== EDGE_RECYCLE_EXIT_CODE || edgePid !== spawnedPid || spawnedPid === null) return;
    if (shuttingDown || getState() === "upgrading") return;
    replaceRecycledEdge(spawnedPid, publicPort, host, logFd);
  });
}

/** The edge exited to recycle (it passed its memory limit): spawn its successor. */
function replaceRecycledEdge(oldPid: number, publicPort: number, host: string, logFd: number): void {
  edgePid = null;
  stopEdgeRecycleWatch();
  edgeDeathStreak = 0;
  edgeReplacing = { oldPid, privateMB: lastEdgePrivateMB, reason: "recycled itself at a quiet moment" };
  void spawnEdge(publicPort, host, logFd).catch((e) => log("ERROR", `Edge respawn after recycle failed: ${e}`));
}

function stopEdgeRecycleWatch(): void {
  if (edgeRecycleWatch) { clearInterval(edgeRecycleWatch); edgeRecycleWatch = null; }
}

/**
 * Adopt an edge kept alive across an upgrade.
 *
 * Liveness alone is not proof of identity — Windows reuses PIDs, and adopting a
 * recycled PID would leave the public port unserved with the supervisor
 * believing all is well. Require that the PID is the one actually listening on
 * the public port.
 */
async function adoptEdge(publicPort: number, host: string): Promise<boolean> {
  const pid = readStatus().edgePid as number | undefined;
  if (!pid) return false;
  try {
    process.kill(pid, 0); // throws if dead
  } catch {
    log("INFO", `adoptEdge: recorded edge PID ${pid} is dead`);
    return false;
  }

  const listener = findPortListenerPid(publicPort);
  if (listener > 0 && listener !== pid) {
    log("WARN", `adoptEdge: PID ${pid} alive but port ${publicPort} is held by PID ${listener} — not adopting`);
    return false;
  }
  if (listener === 0) {
    // Listener unknown, not "absent": findPortListenerPid needs netstat on
    // Windows and lsof on POSIX, and returns 0 when the tool is missing or the
    // lookup fails. Treating that as a mismatch would refuse every adoption on
    // such a box and spawn a duplicate edge that then cannot bind. Fall back to
    // the weaker but decisive question: is anything holding the port at all?
    if (await isPortBindable(publicPort, host)) {
      log("INFO", `adoptEdge: PID ${pid} alive but port ${publicPort} is free — stale record, not adopting`);
      return false;
    }
    log("DEBUG", `adoptEdge: cannot identify the listener on ${publicPort}; port is occupied and PID ${pid} is alive — adopting`);
  }

  // Adopting keeps an edge alive across every upgrade, which is how one reached 5.7 GB:
  // an edge already past its limit is replaced here, at a restart, instead of carried on.
  // It is killed only when netstat names it as the public port's listener. `isPpmProcess` is
  // not proof — on Windows it matches any command line containing "ppm", an editor or a test
  // run included — so an edge whose listener cannot be confirmed is adopted as before, and
  // recycles itself at its next quiet moment instead.
  const limitMB = edgeRecycleLimitMB();
  const privateMB = limitMB === null ? undefined : await readProcessPrivateMB(pid);
  if (edgeOverLimit(privateMB, limitMB) && listener === pid) {
    log("WARN", `adoptEdge: edge PID ${pid} holds ${privateMB}MB private (limit ${limitMB}MB) — replacing it instead of adopting`);
    try { process.kill(pid, "SIGKILL"); } catch {}
    edgeReplacing = { oldPid: pid, privateMB, reason: "over its limit at adoption" };
    // The port is free once the process is gone; ensureBindablePort waits out the rest.
    for (let i = 0; i < 20 && !(await isPortBindable(publicPort, host)); i++) await Bun.sleep(100);
    return false;
  }

  edgePid = pid;
  lastEdgePrivateMB = privateMB;
  log("INFO", `Adopted existing edge forwarder (PID: ${pid}, port: ${publicPort})`);
  return true;
}

/**
 * Replace this supervisor, or restart the server, once either has grown past its memory limit and
 * PPM has been quiet for a while (`process-recycle-policy.ts`). Windows only, like the edge's own
 * recycle; the server says whether it is quiet in its activity file.
 */
function startProcessRecycle(serverArgs: string[], logFd: number): void {
  if (processRecycleTimer) return;
  const limits: RecycleLimits = { supervisorMB: supervisorRecycleLimitMB(), serverMB: serverRecycleLimitMB() };
  if (limits.supervisorMB === null && limits.serverMB === null) return;
  processRecycleTimer = setInterval(() => {
    void checkProcessRecycle(limits, serverArgs, logFd).catch((e) => log("ERROR", `Memory recycle check failed: ${e}`));
  }, PROCESS_RECYCLE_INTERVAL_MS);
}

async function checkProcessRecycle(limits: RecycleLimits, serverArgs: string[], logFd: number): Promise<void> {
  if (recycleInProgress || shuttingDown || getState() !== "running") return;
  const server = serverChild;
  const serverPid = server?.pid;
  const [supervisorMB, serverMB] = await Promise.all([
    limits.supervisorMB === null ? undefined : readProcessPrivateMB(process.pid),
    limits.serverMB === null || !serverPid ? undefined : readProcessPrivateMB(serverPid),
  ]);
  const activity = serverPid ? readServerActivity(getPpmDir(), serverPid) : null;
  const { state, action } = decideRecycle(recycleState, {
    now: Date.now(),
    // 0 is Windows' answer for a process that exited while a handle to it was open: no reading.
    supervisorMB: supervisorMB || undefined,
    serverMB: serverMB || undefined,
    serverPid,
    activity,
  }, limits);
  recycleState = state;

  if (action.kind === "none") { recycleWaitingFor = null; return; }
  if (action.kind === "wait") {
    // Once per wait, not once a minute: the reason ("quiet for only 40s") changes every reading.
    if (recycleWaitingFor !== action.target) log("INFO", `The ${action.target} is over its memory limit; recycling it once PPM is quiet (${action.why})`);
    recycleWaitingFor = action.target;
    return;
  }
  recycleWaitingFor = null;
  // The next server reads this as why it started, and tells the user (`restart-news`).
  try { writeRestartRequest(getPpmDir(), { kind: "recycle", detail: action.detail }); } catch { /* reads as unexplained */ }

  if (action.kind === "server") {
    if (!server || serverChild !== server) return;
    log("WARN", `Memory recycle: restarting the server, ${action.detail}, and PPM has been quiet`);
    serverRestartRequested = true; // spawnServer brings it straight back, without crash backoff
    await requestServerShutdown(server, `memory recycle: ${action.detail}`);
    return;
  }

  log("WARN", `Memory recycle: replacing the supervisor, ${action.detail}, and PPM has been quiet (tunnel and edge kept)`);
  recycleInProgress = true;
  try {
    const result = await selfReplace("memory recycle");
    // Reached only when the new supervisor never took over: this one carries on, as after a failed upgrade.
    if (!result.success) {
      log("ERROR", `Memory recycle failed: ${result.error}, restarting children`);
      try { clearRestartRequest(getPpmDir()); } catch { /* none left */ }
      if (!serverChild && !serverBackoffPending) {
        void spawnServer(serverArgs, logFd, { kind: "recycle", detail: "replacing the supervisor to free memory failed, so it carries on" });
      }
      if (tunnelSharingEnabled && !tunnelChild && !tunnelUrl) spawnTunnel(_opts.port);
    }
  } finally {
    recycleInProgress = false;
  }
}

/** Respawn the edge if it dies. Without it the public port simply goes dark. */
function startEdgeProbe(publicPort: number, host: string, logFd: number) {
  if (edgeProbeTimer) return;
  edgeProbeTimer = setInterval(() => {
    if (shuttingDown || getState() === "upgrading" || !edgePid) return;
    if (!checkEdgeAlive(publicPort, host, logFd)) return;
    if (edgeDeathStreak >= EDGE_DEATHS_BEFORE_ERROR) {
      log("INFO", `Edge forwarder up again (PID: ${edgePid}) after ${edgeDeathStreak} deaths in a row`);
    }
    edgeDeathStreak = 0;
    void readEdgeMemory(publicPort, host, logFd);
  }, EDGE_PROBE_INTERVAL_MS);
}

/**
 * Read the edge's private bytes (Windows; a no-op elsewhere). Over the limit, the edge is
 * expected to recycle itself at its next quiet moment, so it is watched closely until then.
 */
async function readEdgeMemory(publicPort: number, host: string, logFd: number): Promise<void> {
  const limitMB = edgeRecycleLimitMB();
  const pid = edgePid;
  if (limitMB === null || pid === null) return;
  const privateMB = await readProcessPrivateMB(pid);
  if (edgePid !== pid) return;
  // No reading, or 0 (Windows' answer for a process that has exited while a handle to it is
  // still open), most likely means the edge just recycled: keep the over-limit reading, so
  // the death is handled as the replacement it is rather than as a crash.
  if (!privateMB) return;
  lastEdgePrivateMB = privateMB;
  if (!edgeOverLimit(privateMB, limitMB)) { stopEdgeRecycleWatch(); return; }
  if (edgeRecycleWatch) return;
  edgeRecycleWatch = setInterval(() => {
    if (shuttingDown || getState() === "upgrading" || edgePid !== pid) { stopEdgeRecycleWatch(); return; }
    checkEdgeAlive(publicPort, host, logFd);
  }, EDGE_RECYCLE_WATCH_MS);
}

/**
 * True when the edge is alive. A dead edge is respawned here: as a replacement when its
 * last reading was over the limit (it recycled itself and has no exit handle to say so),
 * otherwise as a death.
 */
function checkEdgeAlive(publicPort: number, host: string, logFd: number): boolean {
  if (!edgePid) return false;
  try {
    process.kill(edgePid, 0);
    return true;
  } catch {
    if (edgeOverLimit(lastEdgePrivateMB, edgeRecycleLimitMB())) {
      replaceRecycledEdge(edgePid, publicPort, host, logFd);
      return false;
    }
    stopEdgeRecycleWatch();
    edgeDeathStreak++;
    if (edgeDeathStreak === 1) log("WARN", `Edge forwarder (PID: ${edgePid}) died — respawning`);
    else if (edgeDeathStreak === EDGE_DEATHS_BEFORE_ERROR) log("ERROR", `Edge forwarder died ${edgeDeathStreak} times in a row — public port ${publicPort} is dark`);
    else log("DEBUG", `Edge forwarder (PID: ${edgePid}) died again (#${edgeDeathStreak} in a row) — respawning`);
    edgePid = null;
    void spawnEdge(publicPort, host, logFd).catch((e) =>
      log("ERROR", `Edge respawn failed: ${e}`));
    return false;
  }
}

/**
 * Copy the port the server published into status.json.
 *
 * Observability only — `ppm status` and the CLI health probe read it. The edge
 * reads `.server-port` directly so it never depends on this, or on the
 * supervisor being alive at all.
 */
async function mirrorServerPort(): Promise<void> {
  const deadline = Date.now() + SERVER_PORT_MIRROR_TIMEOUT_MS;
  while (Date.now() < deadline) {
    _resetTargetCache(); // the memo is for the forwarder's hot path, not this poll
    const port = resolveTargetPort();
    if (port !== null) {
      serverPublishedPort = port;
      updateStatus({ serverPort: port });
      log("INFO", `Server bound loopback port ${port}`);
      return;
    }
    await Bun.sleep(200);
  }
  log("WARN", "Server never published its port — status.serverPort left stale");
}

/**
 * Repair `.server-port` when another process overwrites it.
 *
 * The file is the edge's routing table and lives in the shared `~/.ppm`, so
 * ANY process running the `__serve__` entry can clobber it — most easily
 * `bun dev:server`, which is not PPM_HOME-isolated and only differs by DB
 * profile. When that happens the production tunnel silently serves the dev
 * instance. The server-side guard (only a port-0, supervisor-spawned server
 * publishes) stops new writes, but a value left behind by an older build would
 * otherwise persist until the server restarts.
 *
 * After the initial handshake the supervisor knows the port its own child
 * published, so it is the authority. It still does not write the file on the
 * happy path — only to undo someone else's write.
 */
function repairServerPortFile(): void {
  if (serverPublishedPort === null || !serverChild) return;
  _resetTargetCache();
  const onDisk = resolveTargetPort();
  if (onDisk === serverPublishedPort) return;
  log(
    "WARN",
    `.server-port says ${onDisk ?? "nothing"} but our server child is on ${serverPublishedPort} — another process (a dev server?) hijacked the edge's target; restoring`,
  );
  try {
    writeFileSync(SERVER_PORT_FILE(), String(serverPublishedPort));
    _resetTargetCache();
  } catch (e) {
    log("ERROR", `Failed to restore .server-port: ${e}`);
  }
}

// ─── Server management ─────────────────────────────────────────────────
export async function spawnServer(
  serverArgs: string[],
  logFd: number,
  start: StartReason = { kind: "unknown" },
): Promise<void> {
  // This spawn's reason is already decided; a `ppm restart --reason` request older than five
  // minutes is nobody's, and is removed rather than left for some later manual spawn to read.
  try { dropStaleRestartRequest(getPpmDir()); } catch { /* left for the age check on read */ }
  // Windows: reap orphaned descendants of the previous server before binding.
  // They hold an inherited handle to the listening socket — without this the
  // new server can never bind (zombie port) and crash-loops to max_restarts.
  // No-op when nothing is tracked.
  if (process.platform === "win32") {
    await reapServerOrphans().catch(() => {});
  }

  // The server binds an OS-assigned loopback port (`__serve__ 0 127.0.0.1`) and
  // publishes it to `.server-port`; the edge forwards the public port to it.
  //
  // There is deliberately no port negotiation here any more. The old code
  // preferred the live tunnel's origin port and fell back to a nearby port when
  // a zombie socket held it — and that fallback re-pointed the tunnel, which is
  // what rotated the public URL on every upgrade. A server that needs no
  // particular port cannot trigger that, and cannot drift 3212→3213→3214.
  // Zombie-port handling now applies only to the edge's public port.
  //
  // Clear the stale port file so the mirror below cannot publish the previous
  // generation's port to `ppm status`, and drop our record of it so
  // repairServerPortFile does not restore a port that just died.
  serverPublishedPort = null;
  try { unlinkSync(SERVER_PORT_FILE()); } catch {}
  const cmd = isCompiledBinary()
    ? [process.execPath, ...serverArgs]
    : [process.execPath, "run", resolve(import.meta.dir, "..", "server", "index.ts"), ...serverArgs];

  // Gated: never spawn while a port probe is open (see gate).
  serverChild = await withProbeSpawnGate(() => Bun.spawn({
    cmd,
    stdio: ["ignore", logFd, logFd],
    // The child cannot work out on Windows that fd 1 is already the log, so it is told.
    // Why this server starts, so it can tell the PPM Assistant what restarted (restart-news/).
    env: { ...withoutNotifySocket(process.env), [STDIO_IS_LOG_ENV]: "1", ...startReasonEnv(start) },
    // No visible console window. Critical on Windows after an upgrade: the new
    // supervisor is spawned consoleless (detached), so without this its console
    // children — and the Claude SDK grandchildren they spawn — pop blank windows.
    windowsHide: true,
  }));

  const childPid = serverChild.pid;
  updateStatus({ pid: childPid });
  writeFileSync(PID_FILE(), String(process.pid)); // supervisor PID for stop
  log("INFO", `Server started (PID: ${childPid}, reason: ${start.kind}${start.detail ? ` — ${start.detail}` : ""})`);
  void mirrorServerPort();

  // Kept past the null below: a crash line without the signal and uptime cannot tell an
  // OOM kill or a health-check kill from a crash at boot.
  const exitedChild = serverChild;
  const startedAt = Date.now();
  const exitCode = await serverChild.exited;
  serverChild = null;
  const exitSignal = exitedChild.signalCode ?? "none";
  // Read and cleared before any return: whatever this exit was, the mark is spent.
  const killedByHealthCheck = healthKillApplies(healthKillMark, childPid);
  healthKillMark = null;

  // Don't respawn if in stopped state (soft stop)
  if (getState() === "stopped") {
    log("INFO", "Server exited, supervisor in stopped state — not respawning");
    return;
  }

  if (exitCode === 0 && shuttingDown) {
    serverRestartRequested = false;
    log("INFO", `Server exited cleanly (code ${exitCode})`);
    return;
  }

  // Stopped on purpose (a stop, or an upgrade that tree-kills it, hence a non-zero code):
  // not a crash. Treating it as one queued a backoff respawn that `shuttingDown` only
  // blocked if it was still set when the backoff ended, and a failed upgrade that clears it
  // sooner, then brings the server back itself, would start two servers.
  if (shuttingDown) {
    serverRestartRequested = false;
    log("INFO", `Server stopped (exit ${exitCode}, signal ${exitSignal}) — supervisor shutting down or upgrading`);
    return;
  }

  // Why the next server starts, and whether it starts now or after a backoff (table-tested in
  // restart-news/supervisor-start-reason.ts). The stopped and shutting-down exits returned above.
  const decision = decideServerExit({
    exitCode, signal: exitSignal, upForS: Math.round((Date.now() - startedAt) / 1000),
    stopped: false, shuttingDown: false, healthKill: killedByHealthCheck, restartRequested: serverRestartRequested,
  }, takeRequest);
  const wasRestartRequest = serverRestartRequested;
  serverRestartRequested = false;

  if (decision.action === "stay_down") return;
  if (decision.action === "respawn_now") {
    log("INFO", exitCode === 42 || exitCode === 0
      ? `Server restart requested (code ${exitCode}), respawning immediately`
      : `Server restarting (${wasRestartRequest ? "restart asked for" : "requested"}), no backoff`);
    return spawnServer(serverArgs, logFd, decision.reason);
  }

  // Out of memory: the machine, not the server, is what failed. Wait for commit to come back and
  // restart on a backoff of its own, outside the crash budget that pauses PPM for good.
  const upForS = Math.round((Date.now() - startedAt) / 1000);
  const exitCommit = await readSystemCommit();
  if (exitCommit && memoryExhausted(exitCommit)) {
    const reason = oomExitReason({ exitCode, signal: exitSignal, upForS }, exitCommit, readPulse(getPpmDir(), childPid));
    if (Date.now() - lastOomRestart > STABLE_WINDOW_MS) oomRestarts = 0;
    oomRestarts++;
    const delay = oomBackoffMs(oomRestarts);
    log("ERROR", `Server went down with the machine out of memory (${describeCommit(exitCommit)}) — ${reason.detail}. Waiting ${Math.round(delay / 1000)}s, then until memory is no longer exhausted (at most ${MAX_MEMORY_WAIT_MS / 60_000} min), before restarting it`);
    serverBackoffPending = true;
    memoryWaitSkipped = false;
    try {
      await sleepUnlessSkipped(delay);
      const waited = await waitForFreeMemory();
      if (waited > 0) log("INFO", `Free memory ${waited >= MAX_MEMORY_WAIT_MS ? "did not come back" : "came back"} after ${Math.round(waited / 1000)}s — restarting the server`);
    } finally { serverBackoffPending = false; }
    lastOomRestart = Date.now();
    if (!shuttingDown) return spawnServer(serverArgs, logFd, reason);
    return;
  }

  // Crash — apply backoff. A server the health check killed is the watchdog's restart.
  const crashReason = decision.reason;
  const now = Date.now();
  if (now - lastServerCrash > STABLE_WINDOW_MS) serverRestarts = 0;
  lastServerCrash = now;
  serverRestarts++;

  if (serverRestarts > MAX_RESTARTS) {
    log("FATAL", `Server crashed ${serverRestarts} times in a row, under ${STABLE_WINDOW_MS / 60_000} min apart (last exit ${exitCode}, signal ${exitSignal}) — giving up; server paused until 'ppm restart --force' or a Cloud resume`);
    notifyStateChange("running", "paused", "max_restarts_exceeded");
    setState("paused");
    updateStatus({
      state: "paused",
      pid: null,
      pausedAt: new Date().toISOString(),
      pauseReason: "max_restarts",
      lastCrashError: `exit ${exitCode}`,
    });
    // Wait for resume signal — supervisor stays alive
    await waitForResume();
    // Resumed — reset and respawn
    notifyStateChange("paused", "running", "user_resume");
    setState("running");
    serverRestarts = 0;
    updateStatus({ state: "running", pausedAt: null, pauseReason: null });
    log("INFO", "Resuming server after pause");
    if (!shuttingDown) return spawnServer(serverArgs, logFd, resumeAfterPauseReason(crashReason, takeRequest));
    return;
  }

  const delay = backoffDelay(serverRestarts);
  log("ERROR", `Server crashed (exit ${exitCode}, signal ${exitSignal}, up ${Math.round((Date.now() - startedAt) / 1000)}s) — restart #${serverRestarts}/${MAX_RESTARTS}, restarting in ${delay}ms`);
  serverBackoffPending = true;
  memoryWaitSkipped = false;
  try { await sleepUnlessSkipped(delay); } finally { serverBackoffPending = false; }

  if (!shuttingDown) return spawnServer(serverArgs, logFd, crashReason);
}

/**
 * The reason a `ppm restart --reason …` left, consumed. The decisions in
 * `restart-news/supervisor-start-reason.ts` ask for it only where someone asked for the restart.
 */
const takeRequest = (): StartReason | null => takeRestartRequest(getPpmDir());

/**
 * Set by a restart someone asks for (`ppm restart`, PPM Cloud) while the supervisor waits out an
 * out-of-memory exit: the wait ends and the server starts now. Without it the restart found no
 * server to bounce and did nothing for up to twelve minutes.
 */
let memoryWaitSkipped = false;

/** Sleep `ms`, cut short by {@link memoryWaitSkipped} or a shutdown. */
async function sleepUnlessSkipped(ms: number): Promise<void> {
  const until = Date.now() + ms;
  while (!memoryWaitSkipped && !shuttingDown && Date.now() < until) await Bun.sleep(Math.min(1000, until - Date.now()));
}

/** Wait until free commit is no longer exhausted (or unreadable), for at most {@link MAX_MEMORY_WAIT_MS}. Returns the ms waited. */
async function waitForFreeMemory(): Promise<number> {
  const start = Date.now();
  while (!shuttingDown && !memoryWaitSkipped && Date.now() - start < MAX_MEMORY_WAIT_MS) {
    if (!memoryExhausted(await readSystemCommit())) break;
    await sleepUnlessSkipped(MEMORY_POLL_MS);
  }
  return Date.now() - start;
}

/**
 * A restart asked for while no server runs: during an out-of-memory wait, end the wait (the pending
 * spawn then starts the server) instead of starting a second one. True when it did.
 */
function skipMemoryWaitForRestart(): boolean {
  if (!serverBackoffPending || serverChild) return false;
  memoryWaitSkipped = true;
  log("INFO", "Restart asked for while the server waits to be restarted — starting it now");
  return true;
}

/** Seconds since the machine started; null when the OS will not say (then it is not a boot). */
function machineUptimeS(): number | null {
  try { return osUptime(); } catch { return null; }
}

/**
 * Bring the server back after a failed self-replace, unless one is running or a crash
 * backoff is about to start one: that backoff began before the upgrade, and once
 * `shuttingDown` is cleared it respawns the server by itself.
 */
function respawnServerAfterFailedUpgrade(serverArgs: string[], logFd: number): void {
  if (serverChild || serverBackoffPending) return;
  void spawnServer(serverArgs, logFd, UPGRADE_FAILED_REASON);
}

// ─── Tunnel management ─────────────────────────────────────────────────
const cloudflaredLogPath = () => resolve(getPpmDir(), "cloudflared.log");

/**
 * Why cloudflared failed, in its own words: the last ERR line it wrote after `fromByteOffset`,
 * preferring one that names an `error=`. Read before the next spawn deletes the file. Left out
 * whenever it could carry a credential — a connector's settings line can hold the run token.
 * A visitor's failed request is not the tunnel failing, and its `dest=` is the URL that was
 * asked for, a capability path or `?token=` among them: those lines are never picked.
 */
function lastCloudflaredError(fromByteOffset = 0): string | null {
  try {
    const lines = readFileSync(cloudflaredLogPath()).subarray(fromByteOffset).toString("utf8").split(/\r?\n/)
      .filter((l) => / ERR /.test(l) && !/\b(dest|originService|cfRay)=/.test(l));
    const line = lines.findLast((l) => /error=/.test(l)) ?? lines.at(-1);
    if (!line) return null;
    const msg = line.replace(/^\S*\s*ERR\s+/, "").replace(/https?:\/\/\S+/g, "<url>").trim();
    if (/token|secret|password|credential/i.test(msg) || /[A-Za-z0-9+/_=-]{40,}/.test(msg)) return null;
    return msg.slice(0, 240);
  } catch {
    return null;
  }
}

/** `" — cloudflared: <last ERR line>"`, or nothing when there is none worth showing. */
function cloudflaredCause(fromByteOffset = 0): string {
  const line = lastCloudflaredError(fromByteOffset);
  return line ? ` — cloudflared: ${line}` : "";
}

/**
 * Wait for the quick-mode trycloudflare URL in the (offset-anchored) log —
 * thin wrapper over phase 2a's `waitForLogLine` so quick mode keeps its own
 * name/shape while sharing the stale-log-safe implementation with named mode.
 */
async function extractUrlFromLogFile(offset: number, getExitCode: () => number | null): Promise<string> {
  return waitForLogLine(cloudflaredLogPath(), TUNNEL_URL_REGEX, {
    fromByteOffset: offset,
    timeoutMs: 30_000,
    getExitCode,
  });
}

async function syncUrlToCloud(url: string) {
  try {
    const { sendHeartbeat, getCloudDevice } = await import("./cloud.service.ts");
    if (getCloudDevice()) {
      const ok = await sendHeartbeat(url);
      if (ok) log("INFO", `Cloud synced: ${url}`);
      else log("DEBUG", "Cloud sync failed (non-blocking)"); // sendHeartbeat warned, with the reason
    }
  } catch {}
}

// HTTP heartbeat removed — WS is the sole heartbeat mechanism (Phase 4)

/**
 * Shared backoff-and-retry after a spawn attempt (or attempt sequence, named
 * then quick fallback) produced no usable URL. Reuses the same crash budget
 * quick-only mode always used — a persistent failure still retries forever,
 * just slower — so named mode's extra fallback attempt never changes the
 * retry cadence quick-only installs already depend on.
 */
async function retryTunnelAfterFailure(generation: number, failure?: string): Promise<void> {
  if (shuttingDown) return;
  const now = Date.now();
  if (now - lastTunnelCrash > STABLE_WINDOW_MS) tunnelRestarts = 0;
  lastTunnelCrash = now;
  tunnelRestarts++;
  if (tunnelRestarts > MAX_RESTARTS) tunnelRestarts = MAX_RESTARTS;
  const delay = backoffDelay(tunnelRestarts) + Math.floor(Math.random() * 1000);
  // One line per failed round: what failed (when the caller knows) and when it is tried again.
  // A warning, not an error — an offline laptop goes round this loop all night.
  log("WARN", failure ? `${failure} — retry #${tunnelRestarts} in ${delay}ms` : `Tunnel failed, retry in ${delay}ms (#${tunnelRestarts})`);
  await Bun.sleep(delay);
  if (generation !== tunnelGeneration) return; // superseded during backoff
  // Re-read the live server port: spawnServer may have moved it since this
  // attempt started, and a retry at the stale port would split-brain the tunnel.
  return spawnTunnel(_opts.port, generation);
}

/** One spawn attempt's shape — named (identity from config) or quick (identity from log regex). */
export interface TunnelAttempt {
  mode: TunnelMode;
  args: string[];
  regex: RegExp;
  urlFrom: "hostname" | "regex";
}

/**
 * Build the ordered attempt list for this spawn: named first (if configured),
 * falling back to quick — or quick-only when no named config exists. Quick's
 * argv/regex are identical whichever position it takes.
 *
 * `routes` comes from the share host (`routesForPpmConnector`). Once a review
 * hostname has been set up, the named connector routes PPM's hostname to `port`
 * (and, while it carries the review address, that hostname to the share host
 * worker) by ingress rules ending in a 404, instead of `--url`, which would
 * serve PPM on the review hostname too. The quick fallback serves PPM only.
 *
 * Exported so a unit test can assert argv parity with `getQuickTunnelArgs`
 * against `spawnTunnel`'s actual call site, without spawning a real process.
 */
export function buildTunnelAttempts(
  config: ResolvedTunnelConfig, port: number, routes: PpmConnectorRoutes = PLAIN_PPM_ROUTES,
): TunnelAttempt[] {
  const plan = chooseTunnelSpawn(config, port);
  if (plan.mode === "quick") {
    return [{ mode: "quick", args: plan.args, regex: TUNNEL_URL_REGEX, urlFrom: "regex" }];
  }
  const namedArgs = routes.byHostname && config.token && config.hostname
    ? ppmIngressRunArgs(config.token, [...(routes.share ? [routes.share] : []), { hostname: config.hostname, port }])
    : plan.args;
  return [
    { mode: "named", args: namedArgs, regex: NAMED_TUNNEL_READY_REGEX, urlFrom: "hostname" },
    { mode: "quick", args: getQuickTunnelArgs(port), regex: TUNNEL_URL_REGEX, urlFrom: "regex" },
  ];
}

/**
 * Decide the `tunnelWarning` field (if any) for a spawnTunnel success write.
 *
 * - `downgraded` (named was attempted first but failed, quick succeeded as
 *   THIS spawn's fallback) is the only case a spawn ever WRITES a warning —
 *   that text must persist until the user acts, so it is the sole owner here.
 * - A quick success that was NOT a downgrade means the persisted config
 *   itself resolved to quick outright (`attempts` was quick-only) — whether
 *   that spawn was triggered by a deliberate retunnel-to-quick, a cold boot,
 *   or any later regen while quick stays configured, it reconfirms the user
 *   is no longer on named mode, so any warning left over from before they
 *   switched (e.g. a stale "hostname unreachable") no longer applies.
 * - A plain named success (not a downgrade) never touches the warning —
 *   clearing a NAMED-mode warning is exclusively the probe's job once it
 *   confirms the hostname is actually reachable (`named-tunnel-probe-state.ts`).
 */
export function tunnelWarningPatchForSpawnSuccess(
  successfulMode: TunnelMode,
  downgraded: boolean,
): { tunnelWarning: string | null } | Record<string, never> {
  if (downgraded) {
    return { tunnelWarning: "Named tunnel failed to start — using a temporary quick URL" };
  }
  if (successfulMode === "quick") {
    return { tunnelWarning: null };
  }
  return {};
}

export async function spawnTunnel(port: number, generation: number = ++tunnelGeneration): Promise<void> {
  tunnelPort = port; // remember origin port so resume/port-move can re-point
  // Refresh the cached config here (not just at startup) — a fresh named
  // setup, disable, or token rotation since the last spawn must be picked up
  // before deciding what to spawn next.
  namedTunnelMode = await readTunnelConfigFresh();
  // The freshest possible view of the master switch, so consult it here rather than
  // relying on all six call sites remembering to. Two of them — the Windows
  // leaked-probe-handle restart and the edge probe's respawns — do not, and a
  // respawn is exactly when a switch flipped since the last spawn should take hold.
  if (!namedTunnelMode.enabled) {
    log("INFO", "Public tunnel is switched off — not spawning cloudflared");
    return;
  }

  let bin: string;
  try {
    const { ensureCloudflared } = await import("./cloudflared.service.ts");
    bin = await ensureCloudflared();
  } catch (err) {
    log("ERROR", `Failed to get cloudflared: ${err}`);
    return;
  }

  const attempts = buildTunnelAttempts(namedTunnelMode, port, routesForPpmConnector(namedTunnelMode));
  // Only the named path pays for this: its failure costs the user their fixed
  // address, while a quick tunnel just retries with a new URL. Spawning a
  // connector before the machine's network is back is the difference between
  // "reconnects in 5s" and "hostname dark until someone notices".
  if (attempts[0]?.mode === "named") {
    const reachable = await waitForCloudflareReachable({ timeoutMs: NETWORK_WAIT_MS });
    if (!reachable) log("WARN", `Cloudflare unreachable after ${NETWORK_WAIT_MS / 1000}s — attempting the tunnel anyway`);
    if (generation !== tunnelGeneration) return; // superseded while waiting
  }
  const logPath = cloudflaredLogPath();
  // Truncate stale content from a prior generation; best-effort — Windows can
  // silently fail this while a previous detached cloudflared still holds the
  // file open, which is exactly why every readiness read below is anchored to
  // a byte offset captured AFTER this attempt rather than trusting the file
  // to actually be empty.
  try { unlinkSync(logPath); } catch {}

  // ── Windows: spawn detached + windowless via node:child_process ────────
  // Bun.spawn ties children to the supervisor's job object, so the tunnel
  // would be killed the moment the OLD supervisor exits during a self-replace
  // upgrade — the new supervisor then finds a dead PID, spawns a fresh tunnel,
  // and the trycloudflare URL changes on every upgrade. node's detached spawn
  // (+ unref) escapes the job object so cloudflared outlives the swap and the
  // new supervisor adopts it by PID — the macOS/Linux behaviour (orphaning)
  // achieved explicitly. windowsHide stops a blank console window appearing
  // when the supervisor itself was started consoleless by the upgrade path.
  if (process.platform === "win32") {
    const { spawn: nodeSpawn } = require("node:child_process") as typeof import("node:child_process");

    let winPid: number | null = null;
    let successfulMode: TunnelMode | null = null;
    let resolvedUrl: string | null = null;
    let downgraded = false;
    let lastFailure: string | undefined;

    for (let i = 0; i < attempts.length; i++) {
      const attempt = attempts[i]!;
      const offset = existsSync(logPath) ? statSync(logPath).size : 0;
      const attemptLogFd = openSync(logPath, "a");
      // Gated: fd stdio enables handle inheritance — spawning while a port
      // probe is open would hand cloudflared the listener handle (see gate).
      const proc = await withProbeSpawnGate(() => nodeSpawn(bin, attempt.args, {
        detached: true,
        windowsHide: true,
        stdio: ["ignore", "ignore", attemptLogFd] as ["ignore", "ignore", number],
      }));
      proc.unref();
      try { closeSync(attemptLogFd); } catch {} // child keeps its own fd
      const pid = proc.pid ?? null;

      try {
        const matched = attempt.urlFrom === "hostname"
          ? await waitForLogLine(logPath, attempt.regex, {
              fromByteOffset: offset, timeoutMs: 30_000, getExitCode: () => proc.exitCode,
            }).then(() => `https://${namedTunnelMode!.hostname}`)
          : await extractUrlFromLogFile(offset, () => proc.exitCode);
        tunnelUrl = matched;
        resolvedUrl = matched;
        winPid = pid;
        successfulMode = attempt.mode;
        downgraded = i > 0;
        break;
      } catch (err) {
        lastFailure = `${attempt.mode} tunnel failed to start (${err})${cloudflaredCause(offset)}`;
        const next = attempts[i + 1];
        if (next) log("WARN", `${lastFailure} — falling back to ${next.mode}`);
        try { if (pid) process.kill(pid, "SIGKILL"); } catch {}
        tunnelUrl = null;
        if (generation !== tunnelGeneration) return; // superseded — don't bother with the next attempt
      }
    }

    if (winPid === null || !successfulMode || resolvedUrl === null) {
      return retryTunnelAfterFailure(generation, lastFailure);
    }

    // A newer authoritative (re)start superseded us while we extracted the URL —
    // don't register as the live tunnel; kill our now-orphan child and bail.
    if (generation !== tunnelGeneration) {
      try { process.kill(winPid, "SIGKILL"); } catch {}
      return;
    }

    // The detached tunnel is independent of this supervisor, so there is no
    // `.exited` promise to await for crash detection. Model it as adopted from
    // the start: the tunnel probe (startTunnelProbe) owns liveness + respawn.
    adoptedTunnelPid = winPid;
    tunnelChild = null;
    lastSpawnMode = successfulMode;
    noteSpawnOutcomeForNamedRetry(successfulMode, downgraded, port);
    // `namedProbeRestartAttempted` is deliberately NOT touched here — see the
    // probe's `decideNamedProbeAction` state machine. A successful spawn only
    // proves cloudflared reconnected to Cloudflare's edge, not that the
    // configured hostname actually routes to it (that's a DNS/CNAME concern
    // the probe alone can verify), so a bare respawn success must not re-arm
    // the one-restart budget or the CNAME-deleted case would restart forever.
    updateStatus({
      shareUrl: resolvedUrl, tunnelPid: winPid, tunnelPort: port,
      tunnelMode: successfulMode,
      ...tunnelWarningPatchForSpawnSuccess(successfulMode, downgraded),
    });
    log("INFO", `Tunnel ready: ${resolvedUrl} (PID: ${winPid}, detached${downgraded ? ", downgraded from named" : ""})`);
    notePpmConnectorReady(winPid, successfulMode);
    await syncUrlToCloud(resolvedUrl);
    return;
  }

  // ── POSIX ────────────────────────────────────────────────────────────────
  // Under systemd, wrap tunnel in a transient user scope so it lives in its
  // own cgroup instead of ppm.service. This prevents systemd from SIGKILLing
  // the tunnel when ppm.service cgroup is torn down during upgrade/restart,
  // preserving the tunnel URL across the new supervisor.
  // INVOCATION_ID is set by systemd; absence means we're not under systemd.
  const underSystemd = !!process.env.INVOCATION_ID && process.platform === "linux";
  const buildCmd = (args: string[]): string[] =>
    underSystemd
      ? ["systemd-run", "--user", "--scope", "--quiet", "--collect", "--", bin, ...args]
      : [bin, ...args];

  let child: Subprocess | null = null;
  let successfulMode: TunnelMode | null = null;
  let resolvedUrl: string | null = null;
  let downgraded = false;
  let lastFailure: string | undefined;
  let readyOffset = 0; // where the live connector's own log lines start

  for (let i = 0; i < attempts.length; i++) {
    const attempt = attempts[i]!;
    const offset = existsSync(logPath) ? statSync(logPath).size : 0;
    const attemptLogFd = openSync(logPath, "a");
    // Own this cloudflared via a LOCAL ref for the whole loop. `tunnelChild` is
    // a mutable global that a concurrent restartTunnel() nulls/reassigns;
    // awaiting `tunnelChild.exited` on it would throw mid-flight, killing this
    // loop WITHOUT reaping the child we spawned — orphaned cloudflared. The
    // local ref keeps lifecycle self-contained; only touch the global when it
    // still points at us.
    let attemptChild: Subprocess;
    try {
      attemptChild = await withProbeSpawnGate(() =>
        // An explicit env: without one, Bun hands over the environment we started with.
        Bun.spawn(buildCmd(attempt.args), {
          stderr: attemptLogFd, stdout: "ignore", stdin: "ignore", env: withoutNotifySocket(process.env),
        }));
      tunnelChild = attemptChild; // publish so restartTunnel/killStaleTunnel can reach the live child
    } finally {
      try { closeSync(attemptLogFd); } catch {} // cloudflared keeps its own via dup2
    }
    if (underSystemd && i === 0) log("INFO", "Tunnel spawned inside transient systemd-run scope (escapes ppm.service cgroup)");

    try {
      const matched = attempt.urlFrom === "hostname"
        ? await waitForLogLine(logPath, attempt.regex, {
            fromByteOffset: offset, timeoutMs: 30_000, getExitCode: () => attemptChild.exitCode,
          }).then(() => `https://${namedTunnelMode!.hostname}`)
        : await extractUrlFromLogFile(offset, () => attemptChild.exitCode);
      tunnelUrl = matched;
      resolvedUrl = matched;
      child = attemptChild;
      successfulMode = attempt.mode;
      downgraded = i > 0;
      readyOffset = offset;
      break;
    } catch (err) {
      lastFailure = `${attempt.mode} tunnel failed to start (${err})${cloudflaredCause(offset)}`;
      const next = attempts[i + 1];
      if (next) log("WARN", `${lastFailure} — falling back to ${next.mode}`);
      try { attemptChild.kill(); } catch {}
      if (tunnelChild === attemptChild) tunnelChild = null;
      tunnelUrl = null;
      if (generation !== tunnelGeneration) return; // superseded — don't bother with the next attempt
    }
  }

  if (!child || !successfulMode || resolvedUrl === null) {
    return retryTunnelAfterFailure(generation, lastFailure);
  }

  // A newer authoritative (re)start superseded us while we extracted the URL —
  // kill our child so it can't linger as an orphan, and bail.
  if (generation !== tunnelGeneration) {
    try { child.kill(); } catch {}
    if (tunnelChild === child) tunnelChild = null;
    return;
  }

  lastSpawnMode = successfulMode;
  noteSpawnOutcomeForNamedRetry(successfulMode, downgraded, port);
  // `namedProbeRestartAttempted` is deliberately NOT touched here — see the
  // probe's `decideNamedProbeAction` state machine and the win32 branch above
  // for why a bare spawn success must never re-arm the one-restart budget.
  updateStatus({
    shareUrl: resolvedUrl, tunnelPid: child.pid, tunnelPort: port,
    tunnelMode: successfulMode,
    ...tunnelWarningPatchForSpawnSuccess(successfulMode, downgraded),
  });
  log("INFO", `Tunnel ready: ${resolvedUrl} (PID: ${child.pid}${downgraded ? ", downgraded from named" : ""})`);
  notePpmConnectorReady(child.pid, successfulMode);

  // One-time sync of tunnel URL to cloud (WS handles periodic heartbeat)
  await syncUrlToCloud(resolvedUrl);

  const exitCode = await child.exited;
  if (tunnelChild === child) tunnelChild = null;
  const deadUrl = tunnelUrl;
  tunnelUrl = null;

  if (shuttingDown) return;

  // A newer authoritative (re)start (restartTunnel / probe regen) superseded us
  // while our child was alive — do NOT respawn, or two concurrent loops would
  // run and leak orphaned cloudflared processes.
  if (generation !== tunnelGeneration) {
    log("INFO", `Tunnel loop gen ${generation} superseded by gen ${tunnelGeneration}, exiting without respawn`);
    return;
  }

  return retryTunnelAfterFailure(
    generation,
    `Tunnel process exited (code=${exitCode}, signal=${child.signalCode ?? "none"}, url=${deadUrl})${cloudflaredCause(readyOffset)}`,
  );
}

// ─── Config-database snapshots ─────────────────────────────────────────
let dbBackupDelayTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Take one verified snapshot of the config database, then report whether
 * snapshots are keeping up.
 *
 * Failures are logged and swallowed: a backup problem must never take the
 * server down. The staleness warning exists because a silently-failing backup
 * is worse than no backup — it is the state where recovery is believed to be
 * available and is not.
 */
async function runDbBackupTick(reason: "hourly" | "start"): Promise<void> {
  if (shuttingDown) return;
  try {
    const { backupDb } = await import("./db-backup/db-backup.service.ts");
    const result = await backupDb(reason);
    const mb = (result.bytes / 1_048_576).toFixed(1);
    const prunedNote = result.pruned.length ? `, pruned ${result.pruned.length}` : "";
    log("INFO", `DB snapshot (${reason}): ${result.path} ${mb}MB in ${result.ms}ms${prunedNote}`);
  } catch (e: any) {
    log("ERROR", `DB snapshot (${reason}) failed: ${e?.message ?? e}`);
  }

  try {
    const { newestBackupAgeMs } = await import("./db-backup/db-backup.service.ts");
    const age = await newestBackupAgeMs();
    if (age === null) {
      log("WARN", "DB snapshot: no backups exist yet — the database is currently unrecoverable");
    } else if (age > DB_BACKUP_STALE_WARN_MS) {
      log("WARN", `DB snapshot: newest backup is ${Math.round(age / 3_600_000)}h old — recovery point is degraded`);
    }
  } catch { /* staleness reporting is advisory only */ }
}

// ─── Health checks ─────────────────────────────────────────────────────

/**
 * The server and the machine as of the last probe, so a failed probe can report rates
 * over the 30s before it rather than totals since boot.
 */
let serverBaseline: { pid: number; thread: ThreadSnapshot | null; machine: MachineCpuTimes | null } | null = null;

async function recordServerBaseline(pid: number | undefined): Promise<void> {
  if (!pid) return;
  serverBaseline = { pid, thread: await readThreadSnapshot(pid), machine: readMachineCpuTimes() };
}

/**
 * What the server is doing while it does not answer: its main thread's wait, the
 * page faults that went to disk and its CPU since the last probe, and how busy the
 * machine was. A failed probe used to say only "timeout", which left a 60s stall with
 * no cause on record once the server was restarted.
 */
async function describeUnresponsiveServer(pid: number | undefined): Promise<string> {
  if (!pid) return "";
  try {
    const thread = await readThreadSnapshot(pid);
    const machine = readMachineCpuTimes();
    const before = serverBaseline?.pid === pid ? serverBaseline : null;
    const parts: string[] = [];
    if (thread) parts.push(describeThreadSnapshot(thread, before?.thread));
    const busy = machineBusyFraction(before?.machine ?? null, machine);
    if (busy !== null) parts.push(`machine cpu ${Math.round(busy * 100)}%`);
    serverBaseline = { pid, thread, machine };
    return parts.filter(Boolean).join(", ");
  } catch {
    return "";
  }
}

function startServerHealthCheck() {
  healthTimer = setInterval(async () => {
    if (shuttingDown || getState() === "stopped") return;
    // The spawn loop can stall before ever producing a child, leaving supervisor
    // and tunnel healthy while nothing serves — invisible to every other probe.
    // Crash backoff also parks serverChild at null, but never longer than
    // BACKOFF_MAX_MS, so only revive past that margin.
    if (!serverChild) {
      if (getState() !== "running") return;
      noServerChildCycles++;
      if (noServerChildCycles * SERVER_HEALTH_INTERVAL_MS >= SERVER_REVIVE_AFTER_MS) {
        noServerChildCycles = 0;
        log("WARN", "No server child while state=running — reviving server");
        spawnServer(_serverArgs, _logFd, REVIVE_REASON)
          .catch((e) => log("ERROR", `Server revive failed: ${e}`));
      }
      return;
    }
    noServerChildCycles = 0;
    // Undo any foreign write to `.server-port` before reading it, or the probe
    // below would health-check a dev server and report our own as fine while
    // the public tunnel serves the wrong instance.
    repairServerPortFile();
    // Probe the SERVER's own loopback port, never `_opts.port` — that is the
    // public port and belongs to the edge. Probing through the edge would make
    // a dead edge look like a dead server and kill a perfectly healthy one
    // every third cycle. Edge liveness is startEdgeProbe's job.
    _resetTargetCache();
    const checkPort = resolveTargetPort();
    if (checkPort === null) {
      // Server has not published a port yet (still booting, or just respawned).
      // Absence of a port is not evidence of ill health.
      healthFailCount = 0;
      return;
    }
    let lastProbe: string;
    try {
      const res = await fetch(`http://127.0.0.1:${checkPort}/api/health`, {
        signal: AbortSignal.timeout(5000),
      });
      if (res.ok) {
        healthFailCount = 0;
        // Still answering long after the kill: the kill failed, and the mark — and the stop note the
        // kill left — would mislabel its next exit.
        healthKillMark = healthProbeAnswered(healthKillMark, Date.now(), (pid) => dropOrderedStop(getPpmDir(), pid));
        await recordServerBaseline(serverChild?.pid);
        return;
      }
      lastProbe = `HTTP ${res.status}`;
    } catch (e) {
      const err = e as { name?: string; code?: string; message?: string } | null;
      lastProbe = err?.name === "TimeoutError" ? "timeout after 5s" : err?.code ?? err?.message ?? String(e);
    }
    // A server not answering while the machine is out of memory is paging, not hung, and
    // killing it frees nothing the culprit holds: those misses do not count, for a while.
    const probeCommit = await readSystemCommit();
    const grace = healthMissCounts(memoryExhausted(probeCommit), healthLowMemorySince, Date.now());
    healthLowMemorySince = grace.lowSince;
    if (!grace.counts && probeCommit) {
      log("WARN", `Server health probe on port ${checkPort} failed (${lastProbe}) with the machine out of memory (${describeCommit(probeCommit)}) — not counted; the server is left running`);
      return;
    }
    healthFailCount++;
    // Read while the server is still not answering: the main thread's wait is the cause.
    const waitingOn = await describeUnresponsiveServer(serverChild?.pid);
    log("WARN", `Server health probe on port ${checkPort} failed (${healthFailCount}/${SERVER_HEALTH_FAIL_THRESHOLD}): ${lastProbe}${waitingOn ? ` — ${waitingOn}` : ""}`);
    if (healthFailCount >= SERVER_HEALTH_FAIL_THRESHOLD && serverChild) {
      log("ERROR", `Server unresponsive for ${healthFailCount}×${SERVER_HEALTH_INTERVAL_MS / 1000}s (last probe: ${lastProbe}) — killing PID ${serverChild.pid}`);
      const pid = serverChild.pid;
      healthKillMark = { pid, at: Date.now() };
      noteOrderedStop(pid, "the health check found it not answering");
      if (process.platform === "win32") {
        // By lineage, never `taskkill /T`: see requestServerShutdown.
        await killTreeByLineage(pid, protectedPids()).catch(() => {});
        // Reap broken-chain orphans too, or the respawned server can't bind the port
        await reapServerOrphans();
      } else {
        try { serverChild.kill("SIGTERM"); } catch {}
        setTimeout(() => { killProcessTree(pid); }, 1000).unref();
      }
      healthFailCount = 0;
      // spawnServer loop handles respawn via exited promise
    }
  }, SERVER_HEALTH_INTERVAL_MS);
}

/**
 * Named-mode identity probe: fetch the public hostname's health and our own
 * loopback health, then compare `instanceId`. A mismatch means someone else's
 * connector is answering our hostname (treat as unreachable, same as a fetch
 * failure); this is what lets a dead-but-adopted named connector be told apart
 * from a live one that Cloudflare has quietly repointed. Falls back to a bare
 * reachability check when either side omits `instanceId` (older server build,
 * or the loopback port isn't resolvable yet) rather than hard-failing.
 */
async function probeNamedTunnelHealth(): Promise<boolean> {
  try {
    // `Connection: close` is load-bearing: this probe runs every 30s for the
    // life of the supervisor, and a pooled keep-alive socket pins us to
    // whatever IP the hostname resolved to when the pool opened it. Observed
    // live: after a deleted CNAME fell back to the zone's wildcard host, the
    // pooled socket kept answering from that host for minutes after the CNAME
    // was restored — the probe never saw the recovery. A fresh connection per
    // probe follows DNS.
    const publicRes = await fetch(`${tunnelUrl}/api/health`, {
      signal: AbortSignal.timeout(10_000),
      headers: { connection: "close" },
    });
    if (!publicRes.ok) return false;
    _resetTargetCache();
    const checkPort = resolveTargetPort();
    if (checkPort === null) return true; // can't compare identity yet — reachability alone is enough for now
    const publicBody = await publicRes.json().catch(() => null) as { data?: { instanceId?: unknown } } | null;
    const localRes = await fetch(`http://127.0.0.1:${checkPort}/api/health`, { signal: AbortSignal.timeout(5000) });
    if (!localRes.ok) return true; // our own server's health is startServerHealthCheck's job, not this probe's
    const localBody = await localRes.json().catch(() => null) as { data?: { instanceId?: unknown } } | null;
    // A 200 alone proves nothing: a deleted CNAME falls back to the zone's
    // wildcard record and an unrelated host answers. Identity decides.
    return publicHostnameIsOurs(publicBody?.data?.instanceId, localBody?.data?.instanceId);
  } catch {
    return false;
  }
}

function startTunnelProbe() {
  // Idempotent: a supervisor that booted with the tunnel switched off never
  // started this, and turning the switch on has to be able to start it then —
  // without leaving a second interval behind on the boots that did start it.
  if (tunnelProbeTimer) return;
  tunnelProbeTimer = setInterval(async () => {
    if (shuttingDown || !tunnelUrl) { tunnelFailCount = 0; return; }
    if (!tunnelChild && !adoptedTunnelPid) { tunnelFailCount = 0; return; }
    // Don't probe when server is intentionally stopped (stopped page serves 503)
    if (getState() === "stopped") { tunnelFailCount = 0; return; }

    // Check if adopted tunnel process is still alive
    if (adoptedTunnelPid && !tunnelChild) {
      try { process.kill(adoptedTunnelPid, 0); } catch {
        log("WARN", "Adopted tunnel process died, respawning");
        adoptedTunnelPid = null;
        tunnelUrl = null;
        // Named URL is pinned — don't flicker it null for the brief respawn window.
        updateStatus(lastSpawnMode === "named" ? { tunnelPid: null } : { shareUrl: null, tunnelPid: null });
        tunnelFailCount = 0;
        spawnTunnel(_opts.port); // live server port, not the startup config port
        return;
      }
    }

    // Skip the URL health probe while the server isn't actually running
    // (crash-loop backoff, paused after max_restarts). The tunnel can't be
    // healthy without an origin — regenerating it would just rotate the URL
    // on every probe window while the real problem is the server.
    if (getState() !== "running" || !serverChild) { tunnelFailCount = 0; return; }

    if (lastSpawnMode === "named") {
      const healthy = await probeNamedTunnelHealth();
      // All state transitions for the restart-once-then-warn budget live in
      // this pure helper — the ONLY place `restartAttempted` (and the
      // warning) is ever cleared is a confirmed-healthy observation here,
      // never a bare spawn success (see spawnTunnel's success writes).
      const { action, nextState } = decideNamedProbeAction(
        healthy,
        { failCount: tunnelFailCount, restartAttempted: namedProbeRestartAttempted },
        TUNNEL_ZOMBIE_THRESHOLD,
      );
      tunnelFailCount = nextState.failCount;
      namedProbeRestartAttempted = nextState.restartAttempted;

      switch (action.type) {
        case "healthy":
          tunnelRestarts = 0;
          // Only write when there's actually a warning to clear — otherwise
          // this fires every healthy 30s tick forever (tmp-write + rename on
          // every single cycle) even though nothing ever changes.
          if (readStatus().tunnelWarning != null) updateStatus({ tunnelWarning: null });
          return;
        case "watch":
          // Say something after ~1 minute even though the connector is left
          // alone until the 5-minute threshold: an unreachable hostname that
          // reports nothing is indistinguishable from a working one.
          if (action.warnEarly && readStatus().tunnelWarning == null) {
            updateStatus({ tunnelWarning: NAMED_WARNING_CHECKING });
          }
          return;
        case "restart-once":
          log("WARN", "Named tunnel unreachable at threshold — restarting the connector once");
          if (tunnelChild) {
            try { tunnelChild.kill(); } catch {}
            // spawnTunnel loop handles respawn via exited promise
          } else if (adoptedTunnelPid) {
            try { process.kill(adoptedTunnelPid, "SIGTERM"); } catch {}
            adoptedTunnelPid = null;
            spawnTunnel(_opts.port); // live server port, not the startup config port
          }
          return;
        case "warn-and-stop":
          // Already tried a restart — the hostname is still dark. Never loop
          // further and never null the pinned URL; just surface the warning.
          log("WARN", "Named tunnel still unreachable after one restart — warning and stopping (shareUrl stays pinned)");
          updateStatus({ tunnelWarning: NAMED_WARNING_UNREACHABLE });
          return;
      }
      return;
    }

    // Quick mode: existing zombie-regen behavior, unchanged.
    const healthy = await fetch(`${tunnelUrl}/api/health`, { signal: AbortSignal.timeout(10_000) })
      .then((res) => res.ok).catch(() => false);
    if (healthy) {
      tunnelFailCount = 0;
      tunnelRestarts = 0;
      return;
    }
    tunnelFailCount++;
    if (tunnelFailCount < TUNNEL_ZOMBIE_THRESHOLD) return;
    log("WARN", `Tunnel URL zombie (${tunnelFailCount} fails ≈ ${tunnelFailCount * (TUNNEL_PROBE_INTERVAL_MS / 1000)}s, process alive but edge dropped), regenerating`);
    if (tunnelChild) {
      try { tunnelChild.kill(); } catch {}
      // spawnTunnel loop handles respawn via exited promise
    } else if (adoptedTunnelPid) {
      try { process.kill(adoptedTunnelPid, "SIGTERM"); } catch {}
      adoptedTunnelPid = null;
      tunnelUrl = null;
      updateStatus({ shareUrl: null, tunnelPid: null });
      spawnTunnel(_opts.port); // live server port, not the startup config port
    }
    tunnelFailCount = 0;
  }, TUNNEL_PROBE_INTERVAL_MS);
}

// ─── Upgrade check ──────────────────────────────────────────────────────
async function checkAvailableVersion() {
  try {
    const { checkForUpdate } = await import("./upgrade.service.ts");
    // Follows this machine's update channel (read fresh from the database each time).
    const result = await checkForUpdate();
    if (result.available && result.latest) {
      updateStatus({ availableVersion: result.latest });
      log("INFO", `New version available on the ${result.channel} channel: ${result.latest} (current: ${result.current})`);
    } else {
      updateStatus({ availableVersion: null });
    }
  } catch (e) {
    log("WARN", `Upgrade check failed: ${e}`);
  }
}

/** Try to adopt an existing tunnel process from status.json (survives upgrade) */
async function adoptTunnel(): Promise<boolean> {
  try {
    const status = readStatus();
    const pid = status.tunnelPid as number;
    const url = status.shareUrl as string;
    if (!pid || !url) {
      log("DEBUG", `adoptTunnel: missing tunnelPid(${pid}) or shareUrl(${url}) in status`);
      return false;
    }
    process.kill(pid, 0); // throws if process is dead
    // Liveness alone is not proof of identity — Windows/Linux both reuse PIDs,
    // and a recycled PID happening to belong to some unrelated process would
    // get "adopted" as the tunnel while the real one (if any) sits orphaned.
    if (!(await isCloudflaredPid(pid))) {
      log("WARN", `adoptTunnel: PID ${pid} is alive but its executable is not cloudflared — refusing to adopt`);
      return false;
    }
    // Named mode's URL is pinned to the configured hostname. A stale quick URL
    // left over from before named was configured (or from a downgrade) must
    // never be adopted as if it were the named tunnel.
    if (namedTunnelMode?.mode === "named") {
      const expected = `https://${namedTunnelMode.hostname}`;
      if (url !== expected) {
        log("WARN", `adoptTunnel: status.shareUrl ${url} does not match configured named hostname ${expected} — refusing to adopt`);
        return false;
      }
    }
    adoptedTunnelPid = pid;
    tunnelUrl = url;
    // Remember which origin port the adopted tunnel targets so spawnServer can
    // bind THERE (not the configured port) and keep the public URL alive.
    if (typeof status.tunnelPort === "number") tunnelPort = status.tunnelPort;
    if (typeof status.tunnelMode === "string") lastSpawnMode = status.tunnelMode as TunnelMode;
    log("INFO", `Adopted existing tunnel (PID: ${pid}, URL: ${url}, origin port: ${tunnelPort ?? "unknown"}, mode: ${lastSpawnMode})`);
    return true;
  } catch (e) {
    log("WARN", `adoptTunnel: tunnel PID ${(readStatus().tunnelPid)} unreachable: ${e}`);
    return false;
  }
}

/** Kill stale tunnel PID from status.json (cleanup after failed adoption) */
async function killStaleTunnel(): Promise<void> {
  try {
    const status = readStatus();
    const pid = status.tunnelPid as number;
    if (pid) {
      // Only a cloudflared: the record can be from a run whose pid now names another program
      // (a dead supervisor's, kept for adoption, when adoption refused it for exactly that).
      if (await isCloudflaredPid(pid)) {
        try { process.kill(pid, "SIGTERM"); } catch {}
        log("INFO", `Killed stale tunnel (PID: ${pid})`);
      } else {
        log("INFO", `Stale tunnel record PID ${pid} is not a cloudflared — leaving it alone`);
      }
    }
  } catch {}
  updateStatus({ tunnelPid: null, shareUrl: null });
}

/**
 * `pgrep -f` pattern matching PPM's own cloudflared, running EITHER mode's
 * long-lived connector. `.*` spans the `--config <path>`/`--origincert` args
 * between bin and `tunnel`. Deliberately does NOT match `tunnel
 * login`/`create`/`route`/`token` — those are short-lived management
 * subcommands the reaper must never SIGTERM mid-flight. Exported so a unit
 * test can assert the match/exclude set without shelling out to pgrep.
 */
export function orphanedTunnelPgrepPattern(bin: string): string {
  return `${bin}.*tunnel (run|--url)`;
}

/** Reap orphaned cloudflared processes left by crashed supervisors or stale
 *  spawn loops. Matches PPM's own cloudflared bin path and SIGTERMs every match
 *  except `keepPid`. POSIX only — on win32 the tunnel is tied to the job object
 *  and torn down with the supervisor. status.json tracks only the newest PID,
 *  so untracked orphans accumulate and saturate the network, false-triggering
 *  zombie regeneration; this sweeps them on startup. */
async function reapOrphanedTunnels(keepPid: number | null): Promise<void> {
  if (process.platform === "win32") return;
  try {
    const { getCloudflaredPath } = await import("./cloudflared.service.ts");
    const bin = getCloudflaredPath();
    const res = Bun.spawnSync(["pgrep", "-f", orphanedTunnelPgrepPattern(bin)]);
    // pgrep exits 1 when nothing matches — not an error.
    const pids = new TextDecoder().decode(res.stdout)
      .split("\n")
      .map((s) => parseInt(s.trim(), 10))
      .filter((p) => Number.isInteger(p) && p !== keepPid && p !== process.pid);
    let killed = 0;
    for (const pid of pids) {
      try { process.kill(pid, "SIGTERM"); killed++; } catch {}
    }
    if (killed > 0) {
      log("INFO", `Reaped ${killed} orphaned cloudflared process(es) (kept ${keepPid ?? "none"})`);
    }
  } catch (e) {
    log("WARN", `reapOrphanedTunnels failed: ${e}`);
  }
}

/**
 * Spawn new supervisor from updated code, wait for it to be healthy, then exit. Also how the
 * supervisor gives back memory a leaking runtime kept (`why` = "memory recycle"): the same handoff,
 * with the same code.
 */
/**
 * After a failed self-replace this supervisor carries on, holding the one-supervisor lock again.
 * If a supervisor still holds it (the replacement outlived the kill), that one runs the database:
 * carrying on beside it would be the two-PPMs case the lock exists to prevent, so this one exits.
 */
async function reclaimSupervisorLock(): Promise<void> {
  let r: Awaited<ReturnType<typeof import("./ppm-instance-locks.ts").reclaimSupervisorInstance>> = null;
  try {
    const { reclaimSupervisorInstance } = await import("./ppm-instance-locks.ts");
    r = await reclaimSupervisorInstance();
  } catch (e) {
    log("WARN", `Could not take the supervisor lock back after a failed self-replace: ${(e as Error).message}`);
    return;
  }
  if (r?.status === "error") log("WARN", `Could not take the supervisor lock back after a failed self-replace (${r.message})`);
  if (r?.status === "busy") {
    log("ERROR", `Self-replace: supervisor PID ${r.holderPid ?? "unknown"} holds this database after all — leaving it to run PPM and exiting (PID ${process.pid})`);
    process.exit(0);
  }
}

async function selfReplace(why: "upgrade" | "memory recycle" = "upgrade"): Promise<{ success: boolean; error?: string }> {
  log("INFO", `Starting self-replace for ${why}`);
  const underSystemd = !!process.env.INVOCATION_ID && process.platform === "linux";
  // launchd sets XPC_SERVICE_NAME to the job label. Same situation as systemd:
  // spawning a detached replacement is invisible to the service manager, so
  // when we exit it respawns its OWN supervisor on top of the replacement —
  // two live instances per upgrade, which is how 7 accumulated.
  const underLaunchd =
    process.platform === "darwin" && process.env.XPC_SERVICE_NAME === PLIST_LABEL;
  const currentSupervisorPid = process.pid;
  /** The replacement, once spawned: a failure after that must not leave it running beside this one. */
  let replacementPid: number | null = null;

  try {
    // Prevent spawnServer crash-restart loop from respawning killed children
    shuttingDown = true;
    notifyStateChange(getState(), "upgrading", "self_replace");
    setState("upgrading");
    updateStatus({ state: "upgrading" });

    // Diagnostic: snapshot the tunnel state being handed to the new supervisor.
    // The new supervisor can only keep the public URL if this pid/url is still
    // alive and gets preserved in status.json (state must stay "upgrading").
    log("INFO", `Self-replace: tunnel handoff pid=${adoptedTunnelPid ?? tunnelChild?.pid ?? null} url=${tunnelUrl}`);

    // Set restarting flag so server child's stopTunnel() skips killing the tunnel
    try { writeFileSync(restartingFlag(), ""); } catch {}

    // Clear probe timer FIRST to prevent race between flush check and queued callback
    if (tunnelProbeTimer) { clearInterval(tunnelProbeTimer); tunnelProbeTimer = null; }

    // Final tunnel liveness check before handing off to new supervisor —
    // if the adopted tunnel died since the last probe, clear status so the
    // new supervisor spawns fresh instead of discovering ESRCH.
    if (adoptedTunnelPid && !tunnelChild) {
      try {
        process.kill(adoptedTunnelPid, 0);
        log("INFO", `Pre-upgrade: adopted tunnel ${adoptedTunnelPid} alive — preserving across upgrade`);
      } catch {
        log("WARN", "Pre-upgrade: adopted tunnel dead, clearing for new supervisor to spawn fresh");
        adoptedTunnelPid = null;
        tunnelUrl = null;
        updateStatus({ shareUrl: null, tunnelPid: null });
      }
    }

    // Kill server child to free the port; keep tunnel alive for domain continuity
    log("INFO", "Stopping server before upgrade (tunnel kept alive)");
    if (serverChild) {
      // requestServerShutdown reaps the whole descendant tree on both platforms.
      // The old `kill(-pid)` here never worked: the server is not a process
      // group leader, so the group kill hit ESRCH and the agents survived.
      await requestServerShutdown(serverChild, "PPM is being upgraded", 2000);
      serverChild = null;
    }
    if (healthTimer) { clearInterval(healthTimer); healthTimer = null; }

    // ── Service-manager path: exit cleanly, let the manager bring us back ──
    // The old approach (spawn a detached replacement + hand off) makes the
    // manager lose track of us: systemd reports "not our child" and dies on
    // daemon-reload, launchd's KeepAlive respawns a second supervisor on top of
    // the replacement. Instead, just exit — the manager restarts us with the
    // new code, as exactly one process.
    if (underSystemd || underLaunchd) {
      log("INFO", `Under ${underSystemd ? "systemd" : "launchd"}: exiting for automatic restart with updated code`);
      if (heartbeatTimer) clearInterval(heartbeatTimer);
      if (upgradeCheckTimer) clearInterval(upgradeCheckTimer);
      if (upgradeDelayTimer) clearTimeout(upgradeDelayTimer);
      if (dbBackupTimer) clearInterval(dbBackupTimer);
      if (dbBackupDelayTimer) clearTimeout(dbBackupDelayTimer);
      if (cloudMonitorTimer) clearInterval(cloudMonitorTimer);
      // Disconnect Cloud WS so new supervisor can reconnect cleanly
      try { cloudWs?.disconnect(); } catch {}
      // Don't kill the tunnel — it lives in its own systemd-run scope / detached
      // session, so it survives teardown and the restarted supervisor adopts it
      // (status.json still says "upgrading", which preserves the public URL).
      process.exit(0);
    }

    // ── Unmanaged path: spawn new supervisor directly (bare `ppm start`) ─
    // Poll until port is actually free (max 10s) — never guess with fixed sleep.
    // The tree-kill above already reaped the server's grandchildren, so the
    // listening socket is released; this loop just waits for the OS to finish
    // tearing it down before the new supervisor binds.
    // Only relevant when NO edge is running — i.e. migrating from a pre-edge
    // build where the server itself held the public port. With an edge alive
    // the port is legitimately occupied by it and the new supervisor adopts it;
    // waiting for the port to free would time out, and the tree-kill below
    // would murder the edge and rotate the public URL — the exact failure this
    // whole design removes.
    if (!edgePid) {
      const portFreeStart = Date.now();
      const portTimeout = process.platform === "win32" ? 3_000 : 10_000;
      while (Date.now() - portFreeStart < portTimeout) {
        const inUse = !(await isPortBindable(_opts.port, _opts.host));
        if (!inUse) break;
        log("DEBUG", `Port ${_opts.port} still in use, waiting...`);
        await Bun.sleep(200);
      }

      // Windows: the tracked-descendant snapshot can miss an orphan (an SDK
      // grandchild spawned after the last snapshot, or whose parent chain already
      // broke). If it still holds the inherited listening socket, the new
      // supervisor can never bind. Resolve the real holder via netstat and
      // tree-kill it so the handoff doesn't dead-end on a zombie port.
      if (process.platform === "win32") {
        const stillInUse = !(await isPortBindable(_opts.port, _opts.host));
        if (stillInUse) {
          const holderPid = findPortListenerPid(_opts.port);
          if (holderPid > 0) {
            log("WARN", `Port ${_opts.port} still held by PID ${holderPid} before self-replace — tree-killing`);
            killProcessTree(holderPid);
            await Bun.sleep(500);
          }
        }
      }
    } else {
      log("INFO", `Edge forwarder (PID: ${edgePid}) holds port ${_opts.port} — leaving it for the new supervisor to adopt`);
    }

    // Spawn new supervisor using saved argv
    const cmd = originalArgv.slice();
    const newLogFd = openSync(logFile(), "a");

    // detached:true is what makes the replacement independent of us: a new job
    // object on Windows, a new session on POSIX. Without the POSIX session,
    // launchd/systemd tears the replacement down along with our process group
    // the moment we exit — it dies seconds after adopting the tunnel.
    const { spawn: nodeSpawn } = require("node:child_process") as typeof import("node:child_process");
    // The replacement takes the one-supervisor lock before anything else; it waits for this hand-over.
    const { handOffSupervisorInstance } = await import("./ppm-instance-locks.ts");
    handOffSupervisorInstance();
    // Gated: never spawn while a port probe is open (see gate).
    const proc = await withProbeSpawnGate(() => nodeSpawn(cmd[0]!, cmd.slice(1), {
      detached: true,
      stdio: ["ignore", newLogFd, newLogFd] as any,
      // The one child that keeps NOTIFY_SOCKET: it becomes the main process (MAINPID= below).
      env: { ...process.env, [STDIO_IS_LOG_ENV]: "1" } as NodeJS.ProcessEnv,
      windowsHide: true,
    }));
    replacementPid = proc.pid ?? null;
    const killNewChild = () => { try { if (proc.pid) process.kill(proc.pid); } catch {} };
    let newChildExit: { code: number | null } | null = null;
    proc.once("exit", (code) => { newChildExit = { code }; });
    proc.unref();
    try { closeSync(newLogFd); } catch {} // child inherited fd, parent can close

    // Poll status.json for the new supervisor's PID (up to 30s), giving up at once if it exits.
    const outcome = await waitForReplacement({
      oldPid: currentSupervisorPid,
      readSupervisorPid: () => {
        try { return JSON.parse(readFileSync(STATUS_FILE(), "utf-8")).supervisorPid as number | undefined; }
        catch { return undefined; }
      },
      exited: () => newChildExit,
      timeoutMs: SELF_REPLACE_TIMEOUT_MS,
      sleep: (ms) => Bun.sleep(ms),
    });
    if (outcome.kind === "replaced") {
      log("INFO", `New supervisor detected (PID: ${outcome.pid}), handing off MainPID to systemd`);
      await sdNotify(`MAINPID=${outcome.pid}`);
      await Bun.sleep(300);
      log("INFO", `Old supervisor exiting`);
      if (heartbeatTimer) clearInterval(heartbeatTimer);
      if (upgradeCheckTimer) clearInterval(upgradeCheckTimer);
      if (upgradeDelayTimer) clearTimeout(upgradeDelayTimer);
      if (dbBackupTimer) clearInterval(dbBackupTimer);
      if (dbBackupDelayTimer) clearTimeout(dbBackupDelayTimer);
      process.exit(0);
    }

    // The new supervisor never took over: this one carries on, and the caller brings the
    // server (and a dead tunnel) back.
    const error = outcome.kind === "exited"
      ? `New supervisor exited (code ${outcome.code}) before taking over`
      : "New supervisor failed to start within 30s";
    log("ERROR", `Self-replace failed: ${error} — keeping this supervisor`);
    killNewChild();
    await reclaimSupervisorLock();
    try { unlinkSync(restartingFlag()); } catch {}
    shuttingDown = false;
    notifyStateChange("upgrading", "running", "upgrade_failed");
    setState("running");
    updateStatus({ state: "running", supervisorPid: process.pid });
    return { success: false, error };
  } catch (e) {
    log("ERROR", `Self-replace error: ${e}`);
    if (replacementPid) { try { process.kill(replacementPid); } catch { /* already gone */ } }
    await reclaimSupervisorLock();
    try { unlinkSync(restartingFlag()); } catch {}
    shuttingDown = false;
    notifyStateChange("upgrading", "running", "upgrade_failed");
    setState("running");
    updateStatus({ state: "running" });
    return { success: false, error: (e as Error).message };
  }
}

// ─── Cloud WS integration ─────────────────────────────────────────────

type CloudWsModule = typeof import("./cloud-ws.service.ts");

/**
 * The Cloud WS module once something has loaded it. Only `connectCloud` and the cloud monitor load
 * it; the upgrade and shutdown paths use this handle and never import afresh. By then npm or bun
 * may have replaced the package under the running process, and on Bun 1.3.x a second import of a
 * file that existed at start and is gone now never settles (the first one rejects). A supervisor
 * upgraded within a minute of starting, before the monitor had loaded the module, imported it
 * twice there (`notifyStateChange`, then the disconnect before `process.exit`) and hung instead of
 * exiting for systemd or launchd to restart it on the new version. Not loaded means not connected.
 */
let cloudWs: CloudWsModule | null = null;
/**
 * The one import, kept whether it worked or not: a failed import is never tried again, because on
 * Bun 1.3.x that second try is the one that never settles (the cloud monitor would then stick a
 * callback each minute). A supervisor that could not load the module runs without Cloud.
 */
let cloudWsLoad: Promise<CloudWsModule> | null = null;

function loadCloudWs(): Promise<CloudWsModule> {
  cloudWsLoad ??= import("./cloud-ws.service.ts").then((m) => (cloudWs = m));
  return cloudWsLoad;
}

/** Notify Cloud of supervisor state change via WS */
async function notifyStateChange(from: string, to: string, reason: string) {
  try {
    const ws = cloudWs;
    if (!ws) return; // never loaded: nothing is connected
    const { send, isConnected } = ws;
    if (isConnected()) {
      send({
        type: "state_change",
        from,
        to,
        reason,
        timestamp: new Date().toISOString(),
      });
    }
  } catch {}
}

/** The actions `connectCloud`'s command switch handles; anything else is refused with a warning. */
const KNOWN_CLOUD_COMMANDS = new Set(["start", "restart", "resume", "stop", "shutdown", "status"]);

/** Connect supervisor to Cloud via WebSocket (if device is linked) */
async function connectCloud(opts: { port: number }, serverArgs: string[], logFd: number): Promise<boolean> {
  try {
    const { getCloudDevice, saveCloudDevice } = await import("./cloud.service.ts");
    const device = getCloudDevice();
    if (!device) return false; // not linked to cloud

    const { connect, onCommand } = await loadCloudWs();
    const { VERSION } = await import("../version.ts");
    // Import getConfigValue for fresh SQLite reads — supervisor's in-memory configService
    // is a separate process singleton and won't see changes made by the server process.
    const { getConfigValue } = await import("./db.service.ts");
    const startTime = Date.now();

    connect({
      cloudUrl: device.cloud_url,
      deviceId: device.device_id,
      secretKey: device.secret_key,
      // A `ppm cloud link` from any process rotates the key; read the file again when Cloud refuses ours.
      reloadCredentials: () => {
        const current = getCloudDevice();
        return current ? { deviceId: current.device_id, secretKey: current.secret_key } : null;
      },
      heartbeatFn: () => {
        const status = readStatus();
        // Re-read device file each heartbeat to pick up name changes
        const currentDevice = getCloudDevice();
        // Read device_name fresh from SQLite — configService.get() is stale in the supervisor
        // process (server process writes to SQLite but can't update supervisor's in-memory cache).
        let configName = "";
        try {
          const raw = getConfigValue("device_name");
          if (raw) configName = JSON.parse(raw) || "";
        } catch {}
        if (configName && currentDevice && configName !== currentDevice.name) {
          currentDevice.name = configName;
          saveCloudDevice(currentDevice);
        }
        return {
          type: "heartbeat" as const,
          tunnelUrl,
          state: getState(),
          // Use server-reported version (source of truth) with supervisor fallback
          appVersion: (status.serverVersion as string) || VERSION,
          availableVersion: (status.availableVersion as string) || null,
          serverPid: serverChild?.pid ?? null,
          uptime: Math.floor((Date.now() - startTime) / 1000),
          deviceName: currentDevice?.name ?? device.name,
          timestamp: new Date().toISOString(),
        };
      },
    });

    // Handle commands from Cloud
    onCommand(async (cmd) => {
      const { send } = await loadCloudWs();
      const sendResult = (success: boolean, error?: string, data?: Record<string, unknown>) => {
        send({
          type: "command_result",
          id: cmd.id,
          success,
          error,
          data,
          timestamp: new Date().toISOString(),
        });
        // The outcome otherwise reaches only Cloud: the log would show the command arriving
        // and nothing about whether it was carried out.
        if (success) log("INFO", `Cloud command ${cmd.action} id=${cmd.id} → ok`);
        else log(KNOWN_CLOUD_COMMANDS.has(cmd.action) ? "INFO" : "WARN", `Cloud command ${cmd.action} id=${cmd.id} → rejected: ${error}`);
      };

      log("INFO", `Cloud command received: ${cmd.action}`);

      // Send immediate ack so Cloud can update UI before processing
      send({
        type: "command_ack",
        id: cmd.id,
        timestamp: new Date().toISOString(),
      });

      switch (cmd.action) {
        case "start":
          if (getState() === "stopped") {
            triggerResume();
            sendResult(true, undefined, { state: "running" });
          } else {
            sendResult(false, `Server already in ${getState()} state`);
          }
          break;

        case "restart":
          if (serverChild) {
            serverRestartRequested = true;
            // Tree-kill (not single-PID kill): on Windows orphaned SDK
            // grandchildren keep the inherited listening-socket handle open
            // and the respawned server can never bind (zombie port).
            requestServerShutdown(serverChild, "a restart asked for from PPM Cloud").catch(() => {});
            sendResult(true);
          } else if (getState() === "paused" || getState() === "stopped") {
            triggerResume();
            sendResult(true);
          } else if (skipMemoryWaitForRestart()) {
            sendResult(true);
          } else {
            sendResult(false, "No server child to restart");
          }
          break;

        case "resume":
          if (getState() === "paused" || getState() === "stopped") {
            triggerResume();
            sendResult(true);
          } else {
            sendResult(false, `Not in paused/stopped state (current: ${getState()})`);
          }
          break;

        case "stop":
          if (getState() === "stopped") {
            sendResult(false, "Already stopped");
          } else {
            sendResult(true);
            softStop();
          }
          break;

        case "shutdown":
          sendResult(true);
          setTimeout(() => {
            shutdown();
            process.exit(0);
          }, 500);
          break;

        case "status":
          sendResult(true, undefined, {
            state: getState(),
            serverPid: serverChild?.pid ?? null,
            tunnelUrl,
            serverRestarts,
            stoppedAt: getState() === "stopped"
              ? readStatus().stoppedAt
              : null,
          });
          break;

        default:
          sendResult(false, `Unknown action: ${cmd.action}`);
      }
    });
    cloudConnected = true;
    return true;
  } catch (e) {
    log("WARN", `Cloud WS setup failed: ${e}`);
    return false;
  }
}

/** Periodically check if cloud-device.json appeared/disappeared and connect/disconnect */
function startCloudMonitor(opts: { port: number }, serverArgs: string[], logFd: number) {
  const CLOUD_MONITOR_INTERVAL_MS = 60_000; // check every 60s
  cloudMonitorTimer = setInterval(async () => {
    if (shuttingDown) return;
    try {
      const { getCloudDevice } = await import("./cloud.service.ts");
      const device = getCloudDevice();
      const { isConnected } = await loadCloudWs();

      if (device && !cloudConnected) {
        // Device linked but WS not connected — connect now
        log("INFO", "Cloud monitor: device linked detected, connecting to cloud");
        await connectCloud(opts, serverArgs, logFd);
      } else if (device && cloudConnected && !isConnected()) {
        // Device linked, we attempted connection but WS is dead — reconnect. Debug: during an
        // outage this fires every minute, and cloud-ws already reported the disconnect.
        log("DEBUG", "Cloud monitor: WS not connected — reconnecting");
        const { disconnect } = await loadCloudWs();
        disconnect();
        cloudConnected = false;
        await connectCloud(opts, serverArgs, logFd);
      } else if (!device && cloudConnected) {
        // Device unlinked — disconnect
        log("INFO", "Cloud monitor: device unlinked, disconnecting from cloud");
        const { disconnect } = await loadCloudWs();
        disconnect();
        cloudConnected = false;
      }
    } catch (e) {
      log("WARN", `Cloud monitor error: ${e}`);
    }
  }, CLOUD_MONITOR_INTERVAL_MS);
}

// ─── Soft stop (server only, supervisor stays alive) ──────────────────
let _softStopRunning = false;
export async function softStop() {
  if (getState() === "stopped" || _softStopRunning) return;
  _softStopRunning = true;

  log("INFO", "Soft stop: killing server, supervisor stays alive");
  notifyStateChange(getState(), "stopped", "user_stop");
  setState("stopped");

  if (serverChild) {
    await requestServerShutdown(serverChild, "ppm stop", 1000);
    serverChild = null;
  }

  // Stop health checks (no server to check)
  if (healthTimer) { clearInterval(healthTimer); healthTimer = null; }

  // Keep: tunnel, Cloud WS, upgrade checks, tunnel probe
  updateStatus({ state: "stopped", pid: null, stoppedAt: new Date().toISOString() });
  // Loopback + OS-assigned: it publishes itself to `.server-port` and the edge
  // routes the public port to it, so the tunnel URL keeps serving.
  startStoppedPage(0, "127.0.0.1");

  // Wait for resume signal
  await waitForResume();

  // Resumed — restart server
  stopStoppedPage();
  await Bun.sleep(200); // brief wait for port release
  notifyStateChange("stopped", "running", "user_start");
  setState("running");
  updateStatus({ state: "running", stoppedAt: null });
  startServerHealthCheck();
  log("INFO", "Resuming server from stopped state");
  _softStopRunning = false;
  spawnServer(_serverArgs, _logFd, resumeAfterStopReason(takeRequest));
}

// ─── Shutdown ──────────────────────────────────────────────────────────
export function shutdown() {
  if (shuttingDown) return;
  shuttingDown = true;
  cancelNamedRetry();
  log("INFO", "Supervisor shutting down");

  // Unblock if paused
  triggerResume();

  // Disconnect Cloud WS (only one loaded already can be connected; see `cloudWs`)
  try { cloudWs?.disconnect(); } catch {}

  if (healthTimer) clearInterval(healthTimer);
  if (tunnelProbeTimer) clearInterval(tunnelProbeTimer);
  if (heartbeatTimer) clearInterval(heartbeatTimer);
  if (upgradeCheckTimer) clearInterval(upgradeCheckTimer);
  if (upgradeDelayTimer) clearTimeout(upgradeDelayTimer);
  if (dbBackupTimer) clearInterval(dbBackupTimer);
  if (dbBackupDelayTimer) clearTimeout(dbBackupDelayTimer);
  if (cloudMonitorTimer) clearInterval(cloudMonitorTimer);
  if (descendantSnapshotTimer) clearInterval(descendantSnapshotTimer);

  if (serverChild) {
    log("INFO", `Killing server child (PID: ${serverChild.pid})`);
    const pid = serverChild.pid;
    noteOrderedStop(pid, "the supervisor shut down (ppm stop --kill, or its service stopping)");
    if (process.platform === "win32") {
      // Blocking, because this function exits before an await would return; by lineage,
      // so a reused PID in the server tree cannot take this supervisor down mid-shutdown.
      killTreeByLineageSync(pid, [process.pid]);
    } else {
      try { serverChild.kill("SIGTERM"); } catch {}
      setTimeout(() => { killProcessTree(pid); }, 2000).unref();
    }
  }
  if (tunnelChild) {
    log("INFO", `Killing tunnel child (PID: ${tunnelChild.pid})`);
    try { tunnelChild.kill("SIGKILL"); } catch {}
  }
  stopShareHost();
  if (adoptedTunnelPid) {
    log("INFO", `Killing adopted tunnel (PID: ${adoptedTunnelPid})`);
    try { process.kill(adoptedTunnelPid, "SIGKILL"); } catch {}
  }
  // Same treatment as the tunnel: the edge is detached, so a plain supervisor
  // exit would leave it holding the public port. The self-replace upgrade path
  // exits without calling shutdown(), which is exactly why the edge survives
  // an upgrade but not a stop.
  stopEdgeRecycleWatch();
  if (edgePid) {
    log("INFO", `Killing edge forwarder (PID: ${edgePid})`);
    try { process.kill(edgePid, "SIGKILL"); } catch {}
    edgePid = null;
  }
}

// ─── Main entry ────────────────────────────────────────────────────────
export async function runSupervisor(opts: {
  minimal?: boolean;
  port: number;
  host: string;
  profile?: string;
  share: boolean;
}) {
  const ppmDir = getPpmDir();
  if (!existsSync(ppmDir)) mkdirSync(ppmDir, { recursive: true });

  // One supervisor per database, taken before this process touches status.json or spawns anything
  // (`ppm-instance-locks.ts`). The lock dies with the process, so a crash never leaves it behind.
  {
    const { claimSupervisorInstance, dbFileForProfile } = await import("./ppm-instance-locks.ts");
    const dbFile = dbFileForProfile(opts.profile);
    let claim = await claimSupervisorInstance(dbFile);
    // Under systemd or launchd, exiting only makes the manager start this again every few seconds
    // for as long as the other one runs (Restart=always, KeepAlive). Wait for the lock instead,
    // holding nothing, and take over when the other supervisor goes.
    const underServiceManager = (process.platform === "linux" && !!process.env.INVOCATION_ID)
      || (process.platform === "darwin" && process.env.XPC_SERVICE_NAME === PLIST_LABEL);
    if (claim.status === "busy" && underServiceManager) {
      log("WARN", `Another supervisor${claim.holderPid ? ` (PID ${claim.holderPid})` : ""} already runs PPM on ${dbFile} — waiting for it to exit before starting`);
      while (claim.status === "busy") {
        // Type=notify gives a start 60 s (TimeoutStartSec): each wait asks for more, so systemd
        // does not kill and restart this while it waits. No-op off systemd.
        await sdNotify(`EXTEND_TIMEOUT_USEC=${90_000_000}`);
        await sdNotify("STATUS=Waiting for another PPM supervisor on this database to exit");
        claim = await claimSupervisorInstance(dbFile, 60_000);
      }
      log("INFO", `The other supervisor exited — this one (PID ${process.pid}) starts PPM on ${dbFile}`);
    }
    if (claim.status === "busy") {
      log("ERROR", `Another supervisor${claim.holderPid ? ` (PID ${claim.holderPid})` : ""} already runs PPM on ${dbFile} — this one (PID ${process.pid}) exits without starting anything`);
      process.exit(0);
    }
    if (claim.status === "error") log("WARN", `Could not take the supervisor lock for ${dbFile} (${claim.message}); starting without it`);
  }

  // Clean up flags from previous upgrade/restart
  try { unlinkSync(restartingFlag()); } catch {}
  try { unlinkSync(serverShutdownFile()); } catch {}

  // A Windows binary upgrade can't delete the running .exe, so it renames the
  // old one aside; this fresh process (old one now gone) removes the leftover.
  if (isCompiledBinary()) {
    cleanupStaleBinaryUpgradeArtifacts(resolve(process.execPath, ".."), process.platform);
  }

  // Save original argv for self-replace
  originalArgv = [...process.argv];

  const logFd = openSync(logFile(), "a");
  startLogRotation();
  log("INFO", `Supervisor started (PID: ${process.pid}, port: ${opts.port}, share: ${opts.share})`);
  // Before any child is spawned: every child inherits these, the server included.
  await logPriorityRaise("supervisor", (m) => log("WARN", m));
  // ...and on Windows they would inherit every socket too: a bind probe or health check
  // open at spawn time stayed open in a long-lived child (see the module).
  installSpawnHandleGuard();
  (await import("./memory-diagnostics.ts")).startMemoryDiagnostics({ role: "supervisor" });

  // ── Systemd self-heal: if the unit file is stale (e.g. still has
  // Restart=on-failure), we were likely spawned by the old Bun.spawn()
  // upgrade path and systemd can't track us ("not our child").  Restart=always
  // won't trigger on exit because systemd never notices we exited.
  // Fix: regenerate the unit, then restart *through* systemd so it spawns a
  // properly-tracked child.  The restart runs in a separate systemd-run scope
  // so it survives our cgroup teardown.
  const underSystemd = !!process.env.INVOCATION_ID && process.platform === "linux";
  if (underSystemd) {
    try {
      const { isAutoStartUnitStale, enableAutoStart } = await import("./autostart-register.ts");
      if (isAutoStartUnitStale()) {
        log("INFO", "Stale systemd unit detected — regenerating and restarting through systemd for proper process tracking");
        await enableAutoStart(
          { port: opts.port, host: opts.host, share: opts.share, profile: opts.profile, minimal: opts.minimal },
          { skipStart: true },
        );
        // Schedule restart in a separate scope (survives our cgroup teardown)
        Bun.spawn({
          cmd: ["systemd-run", "--user", "--scope", "--quiet", "--collect",
                "--", "systemctl", "--user", "restart", "ppm.service"],
          stdio: ["ignore", "ignore", "ignore"],
        }).unref();
        // Give systemd-run a moment to register the scope, then exit
        await Bun.sleep(1000);
        process.exit(0);
      }
    } catch (e) {
      log("WARN", `Systemd self-heal failed (non-fatal): ${e}`);
    }
  }

  // ── Windows: a task registered by an older PPM starts PPM at logon only. Re-register it so
  // its watchdog trigger (`__ensure_supervisor__` every 2 minutes) brings PPM back after the
  // supervisor itself dies, which nothing inside PPM can do. No admin needed; an isolated
  // PPM_HOME never touches the real task (`enableAutoStart` refuses).
  if (process.platform === "win32") {
    try {
      const { staleWindowsTaskConfig, enableAutoStart } = await import("./autostart-register.ts");
      const stale = staleWindowsTaskConfig();
      if (stale) {
        await enableAutoStart(stale, { skipStart: true });
        log("INFO", "Autostart task re-registered with the watchdog trigger (PPM is started again within 2 minutes if it goes down)");
      }
    } catch (e) {
      log("WARN", `Autostart task re-registration failed (non-fatal): ${e}`);
    }
  }

  // Global exception handlers — supervisor must never crash
  process.on("uncaughtException", (err) => {
    log("ERROR", `Uncaught exception: ${err.stack || err.message}`);
  });
  process.on("unhandledRejection", (reason) => {
    log("ERROR", `Unhandled rejection: ${reason}`);
  });

  // Full write to clear stale data — but preserve tunnel info during self-replace upgrade
  // so the new supervisor can adopt the existing tunnel and keep the domain.
  writeFileSync(PID_FILE(), String(process.pid));
  const prevStatus = readStatus();
  const isUpgrade = prevStatus.state === "upgrading";
  // Read before the rewrite below erases what the previous run left: whether it died, and of what.
  const bootInfo = {
    bootAt: ((up) => (up === null ? null : Date.now() - up * 1000))(machineUptimeS()),
    statusWrittenAt: statusWrittenAt(),
  };
  // Not awaited here: asking the OS for its low-memory reports takes seconds on a struggling
  // machine, and `ppm start` gives a new supervisor ten seconds to publish its server. Only the
  // first server's start reason needs it, and the edge and the tunnel come up meanwhile.
  const previousDeathP = isUpgrade
    ? Promise.resolve(null)
    : readPreviousRunDeath(prevStatus, getPpmDir(), bootInfo).then((death) => {
      if (death) log("WARN", `Previous run did not stop — ${death.kind}: ${death.detail ?? "no detail"}`);
      return death;
    });
  // A supervisor that died (out of memory, killed) leaves its detached edge and tunnel running,
  // still serving the public port and URL: keep their records, as an upgrade does, so they are
  // adopted rather than replaced. Adoption checks each one's identity and liveness itself.
  const keepDetached = isUpgrade || previousSupervisorDied(prevStatus, bootInfo);
  writeStatus({
    supervisorPid: process.pid, port: opts.port, host: opts.host, availableVersion: null,
    // Which database this supervisor's server runs on: the CLI's process commands and its
    // discovery act on a supervisor only when it serves the profile they were given.
    profile: opts.profile ?? null,
    minimalMode: !!opts.minimal,
    state: "running", pausedAt: null, pauseReason: null, lastCrashError: null,
    pid: null,
    tunnelPid: keepDetached ? (prevStatus.tunnelPid ?? null) : null,
    shareUrl: keepDetached ? (prevStatus.shareUrl ?? null) : null,
    tunnelPort: keepDetached ? (prevStatus.tunnelPort ?? null) : null,
    // The edge is detached and survives self-replace exactly like the tunnel,
    // so its PID must survive this wholesale rewrite or the new supervisor
    // would spawn a second edge and collide on the public port.
    edgePid: keepDetached ? (prevStatus.edgePid ?? null) : null,
    // tunnelMode/tunnelWarning survive an upgrade the same way tunnelPid/shareUrl
    // do above — otherwise a live named tunnel would report as unset mode with
    // no warning history the instant the new supervisor takes over.
    tunnelMode: keepDetached ? (prevStatus.tunnelMode ?? null) : null,
    tunnelWarning: keepDetached ? (prevStatus.tunnelWarning ?? null) : null,
    // Unconditional (not upgrade-gated): every boot of this code understands
    // "retunnel" — its ABSENCE is how phase 3's UI detects a pre-upgrade
    // supervisor that predates the retunnel command entirely.
    capabilities: ["retunnel", "reshare"],
    serverPort: null, // republished by the server on every spawn
  });
  // Diagnostic: a cold start (isUpgrade=false) always nulls the tunnel and forces
  // a fresh URL. A genuine upgrade must arrive here with state "upgrading" AND a
  // live tunnelPid for the public URL to survive — log both to catch which path ran.
  log("INFO", `Startup: isUpgrade=${isUpgrade} keepDetached=${keepDetached} prevState=${prevStatus.state} prevTunnelPid=${prevStatus.tunnelPid ?? null} prevShareUrl=${prevStatus.shareUrl ?? null}`);

  // Build __serve__ args. Port 0 = OS-assigned, bound to loopback only: the
  // edge is the sole public listener, and the server publishes whatever port it
  // got to `.server-port`.
  const serverArgs = [
    "__serve__", "0", "127.0.0.1",
    opts.profile ?? "",
  ];
  if (opts.minimal) serverArgs.push("--minimal");
  // Strip trailing empty args
  while (serverArgs.length > 0 && serverArgs[serverArgs.length - 1] === "") serverArgs.pop();

  // Save module-level refs for softStop()
  _serverArgs = serverArgs;
  _logFd = logFd;
  _opts = { port: opts.port, host: opts.host, share: opts.share };

  // Signal handlers — force exit after 5s if process.exit doesn't work
  const forceShutdown = (signal: string) => {
    log("INFO", `${signal} received`);
    shutdown();
    // Safety net: force kill self if process.exit(0) doesn't terminate
    setTimeout(() => {
      log("WARN", `Force exit after ${signal} — process.exit(0) did not terminate`);
      try { process.kill(process.pid, "SIGKILL"); } catch {}
    }, 5000).unref();
    process.exit(0);
  };
  process.on("SIGTERM", () => forceShutdown("SIGTERM"));
  process.on("SIGINT", () => forceShutdown("SIGINT"));

  // SIGUSR2 = command file dispatch OR graceful server restart
  process.on("SIGUSR2", async () => {
    // Check for command file first (soft_stop, resume, retunnel)
    const cmd = readAndDeleteCmd();
    if (cmd) {
      if (cmd.action === "soft_stop") {
        log("INFO", `SIGUSR2: soft_stop command received${requesterNote(cmd.requestedBy)}`);
        softStop();
        return;
      }
      if (cmd.action === "resume") {
        log("INFO", `SIGUSR2: resume command received${requesterNote(cmd.requestedBy)}`);
        if (getState() === "stopped" || getState() === "paused") {
          triggerResume();
        }
        return;
      }
      if (cmd.action === "reshare") {
        log("INFO", "SIGUSR2: reshare command received");
        void reloadShareHost();
        return;
      }
      if (cmd.action === "retunnel") {
        log("INFO", "SIGUSR2: retunnel command received");
        namedTunnelMode = await readTunnelConfigFresh();
        // A deliberate corrective action (e.g. the user just fixed DNS) gets a
        // fresh one-restart budget rather than inheriting a stale exhausted one —
        // both the flag and the fail counter, or a nearly-full counter carried
        // over from the outage trips "restart once" after a handful of probes.
        namedProbeRestartAttempted = false;
        tunnelFailCount = 0;
        // A deliberate retunnel supersedes any pending automatic retry, and
        // restarts the ladder so a later transient failure gets a full budget.
        cancelNamedRetry();
        namedRetryAttempt = 0;
        // `retunnel` is also how the master switch is applied without a
        // restart, so it has to be able to mean "stop" and not only "respawn".
        tunnelSharingEnabled = _opts.share && namedTunnelMode.enabled;
        if (tunnelSharingEnabled) {
          startTunnelProbe();
          restartTunnel(_opts.port);
        } else {
          log("INFO", "Tunnel switched off — tearing down the running tunnel");
          stopTunnelForDisable();
        }
        // In `shared` mode the share host rides on this tunnel: hand it over to (or take it
        // back from) PPM's connector, which the branch above has just restarted or stopped.
        void reconcileShareHost({ ppmRestarting: tunnelSharingEnabled });
        // No fall-through to the restart below: that restarted the server on every flip of
        // the public-tunnel switch and cut every running chat. A bare `ppm restart` racing an
        // unclaimed `retunnel` still restarts: the retunnel's own SIGUSR2 then finds no file.
        return;
      }
    }

    // Default: restart server
    if (getState() === "paused") {
      log("INFO", "SIGUSR2 received while paused, resuming server");
      triggerResume();
      return;
    }
    if (getState() === "stopped") {
      log("INFO", "SIGUSR2 received while stopped, resuming server");
      triggerResume();
      return;
    }
    // A bare signal carries no words: `ppm restart` leaves its caller in the restart request.
    log("INFO", `SIGUSR2 received, restarting server only${requesterNote(peekRestartRequester(getPpmDir()))}`);
    if (serverChild) {
      serverRestartRequested = true; // flag so spawnServer skips backoff
      requestServerShutdown(serverChild, "ppm restart").catch(() => {});
    } else if (skipMemoryWaitForRestart()) {
      // A spawn is already pending behind the wait for memory; it starts now.
    } else {
      // Nothing to bounce — the spawn loop is gone. Without this `ppm restart`
      // silently no-ops and only `stop --kill` + `start` recovers.
      log("WARN", "No server child to restart — spawning one");
      noServerChildCycles = 0;
      spawnServer(serverArgs, logFd, restartWithoutChildReason(takeRequest)).catch((e) => log("ERROR", `Server respawn failed: ${e}`));
    }
  });

  // SIGUSR1 = self-replace for upgrade
  process.on("SIGUSR1", async () => {
    log("INFO", "SIGUSR1 received, starting self-replace for upgrade");
    const result = await selfReplace();
    if (!result.success) {
      log("ERROR", `Self-replace failed: ${result.error}, restarting children`);
      respawnServerAfterFailedUpgrade(serverArgs, logFd);
      // Tunnel was kept alive during selfReplace; only respawn if dead
      if (tunnelSharingEnabled && !tunnelChild && !tunnelUrl) spawnTunnel(_opts.port);
    }
  });

  // Windows: track the server's descendants so stop/upgrade/restart can reap
  // orphans that escape taskkill /T (spawnServer reaps before every bind).
  if (process.platform === "win32") {
    descendantSnapshotTimer = setInterval(() => {
      const pid = serverChild?.pid;
      if (pid && !shuttingDown) snapshotServerDescendants(pid).catch(() => {});
    }, 30_000);
  }

  // Start health checks
  startServerHealthCheck();
  startProcessRecycle(serverArgs, logFd);

  // ── Resume-from-sleep detection ────────────────────────────────────────
  // A setInterval that fires much later than its period means the host was
  // suspended (hibernate/sleep). On resume the cloudflared QUIC link is usually
  // dead — its trycloudflare hostname is withdrawn (ERR_NAME_NOT_RESOLVED) — and
  // an orphaned socket may block the port, triggering a crash cascade that
  // exhausts the restart budget and pauses the server. Detect the wall-clock
  // gap, reset the budgets, unpause, and regenerate the tunnel so we self-heal
  // to a working URL instead of staying dark.
  const RESUME_TICK_MS = 30_000;
  const RESUME_GAP_MS = 90_000; // fired >3× late ⇒ treat as resume-from-sleep
  let lastResumeTick = Date.now();
  heartbeatTimer = setInterval(() => {
    const now = Date.now();
    const gap = now - lastResumeTick;
    lastResumeTick = now;
    if (gap < RESUME_GAP_MS || shuttingDown) return;
    log("WARN", `Wall-clock gap ${Math.round(gap / 1000)}s — likely resume from sleep; resetting restart budgets + regenerating tunnel`);
    serverRestarts = 0;
    tunnelRestarts = 0;
    healthFailCount = 0;
    tunnelFailCount = 0;
    // If paused solely from the post-resume failure cascade, resume the server.
    if (getState() === "paused") triggerResume();
    // The old quick-tunnel session MAY be dead after resume, but cloudflared
    // self-heals transient QUIC drops on its own. Only force a fresh tunnel if
    // we haven't just rotated — otherwise a laptop that sleeps/wakes constantly
    // regenerates hundreds of quick tunnels/day, tripping trycloudflare's
    // per-IP rate limit so NO tunnel can register. The tunnel probe still
    // regenerates a genuinely-zombied URL (edge dropped) within ~5min.
    if (getState() === "running" && (tunnelUrl || tunnelChild || adoptedTunnelPid)) {
      const sinceRegen = now - lastTunnelRegenAt;
      if (sinceRegen >= TUNNEL_REGEN_MIN_INTERVAL_MS) {
        restartTunnel(_opts.port);
      } else {
        log("INFO", `Resume: tunnel regen skipped (last regen ${Math.round(sinceRegen / 1000)}s ago); probe will heal if truly dead`);
      }
    }
  }, RESUME_TICK_MS);

  // Snapshot the config database on a schedule. The supervisor is the only
  // always-on process, so this is the one place a periodic snapshot survives
  // both server restarts and crash-backoff windows.
  //
  // The start-up snapshot is not redundant with the hourly one: a machine that
  // is only powered on for short sessions, or a supervisor that sat paused
  // after exhausting its restart budget, would otherwise take no snapshot at
  // all for as long as that lasted.
  dbBackupDelayTimer = setTimeout(() => {
    void runDbBackupTick("start");
    dbBackupTimer = setInterval(() => void runDbBackupTick("hourly"), DB_BACKUP_INTERVAL_MS);
  }, DB_BACKUP_START_DELAY_MS);

  // Start upgrade check timer (5min initial delay, then every 15min)
  upgradeDelayTimer = setTimeout(() => {
    checkAvailableVersion();
    upgradeCheckTimer = setInterval(checkAvailableVersion, UPGRADE_CHECK_INTERVAL_MS);
  }, UPGRADE_SKIP_INITIAL_MS);

  // Windows: poll command file since SIGUSR2 is not available
  if (process.platform === "win32") {
    setInterval(() => {
      const cmd = readAndDeleteCmd();
      if (!cmd) return;
      if (cmd.action === "soft_stop") {
        log("INFO", `Windows command: soft_stop${requesterNote(cmd.requestedBy)}`);
        softStop();
      }
      else if (cmd.action === "resume") {
        log("INFO", `Windows command: resume${requesterNote(cmd.requestedBy)}`);
        if (getState() === "stopped" || getState() === "paused") triggerResume();
      }
      else if (cmd.action === "restart") {
        log("INFO", `Windows command: restart server only${requesterNote(cmd.requestedBy ?? peekRestartRequester(getPpmDir()))}`);
        if (getState() === "paused" || getState() === "stopped") {
          triggerResume();
        } else if (skipMemoryWaitForRestart()) {
          // A spawn is already pending behind the wait for memory; it starts now.
        } else if (serverChild) {
          serverRestartRequested = true;
          // Tree-kill + reap — single-PID kill orphans SDK grandchildren that
          // hold the inherited listening-socket handle (zombie port → the
          // respawned server can't bind and `ppm restart` times out).
          requestServerShutdown(serverChild, "ppm restart").catch(() => {});
        }
      }
      else if (cmd.action === "retunnel") {
        log("INFO", "Windows command: retunnel");
        // No POSIX-style fall-through ambiguity here — every command on this
        // poll loop is an explicit file, one command per tick, already claimed
        // atomically by readAndDeleteCmd. Just retunnel; don't also trigger
        // the unrelated "restart" branch.
        readTunnelConfigFresh().then((cfg) => {
          namedTunnelMode = cfg;
          // A deliberate corrective action gets a fresh one-restart budget
          // rather than inheriting a stale exhausted one (flag AND counter).
          namedProbeRestartAttempted = false;
          tunnelFailCount = 0;
          cancelNamedRetry();
          namedRetryAttempt = 0;
          // Same dual meaning as the POSIX path: this is how the master switch
          // is applied live, so it must also be able to mean "stop".
          tunnelSharingEnabled = _opts.share && cfg.enabled;
          if (tunnelSharingEnabled) {
            startTunnelProbe();
            restartTunnel(_opts.port);
          } else {
            log("INFO", "Tunnel switched off — tearing down the running tunnel");
            stopTunnelForDisable();
          }
          void reconcileShareHost({ ppmRestarting: tunnelSharingEnabled });
        });
      }
      else if (cmd.action === "reshare") {
        log("INFO", "Windows command: reshare");
        void reloadShareHost();
      }
      else if (cmd.action === "upgrade") {
        log("INFO", `Windows command: upgrade, starting self-replace${requesterNote(cmd.requestedBy)}`);
        selfReplace().then((result) => {
          if (!result.success) {
            log("ERROR", `Self-replace failed: ${result.error}, restarting children`);
            respawnServerAfterFailedUpgrade(serverArgs, logFd);
            if (tunnelSharingEnabled && !tunnelChild && !tunnelUrl) spawnTunnel(_opts.port);
          }
        });
      }
    }, 1000);
  }

  // Connect to Cloud via WebSocket (if device is linked) + start monitoring
  connectCloud(opts, serverArgs, logFd);
  startCloudMonitor(opts, serverArgs, logFd);

  // Signal readiness to systemd (Type=notify). No-op on non-systemd platforms.
  // Must happen AFTER signal handlers + status.json are set up so systemd
  // can race-freely promote us to MainPID and forward SIGUSR1/TERM.
  await sdNotify("READY=1");

  // Adopt tunnel BEFORE spawning the server: spawnServer prefers the adopted
  // tunnel's origin port (public URL continuity), so adoption state must be
  // settled first — the old order raced spawnServer's port selection.
  let tunnelAdopted = false;
  // Populate the cache BEFORE adoptTunnel/probe — an adopted tunnel skips
  // spawnTunnel entirely for this whole generation, so without this the
  // cache would stay null (adoptTunnel's named-hostname gate always refuses,
  // and the probe can never tell named from quick) until the next spawn.
  // It also carries the master switch, so it is read before the gate rather
  // than inside it.
  // This read must not be able to decide whether the edge below gets spawned.
  // It already did once: a `systemctl restart` brought this process up while
  // the outgoing one still held the database's write lock, the rejection ended
  // startup right here, and PPM ran for eight minutes with nothing listening on
  // its public port — the server child came back on the health check, which has
  // no equivalent for an edge that was never started in the first place.
  //
  // The fallback is sharing OFF, not the resolver's default: an absent config
  // row means "on" (it predates the master switch), so defaulting would publish
  // a tunnel for someone who had switched sharing off and whose config merely
  // could not be read.
  try {
    namedTunnelMode = await readTunnelConfigFresh();
  } catch (e) {
    log("ERROR", `Tunnel config unreadable — continuing with sharing off: ${e}`);
    namedTunnelMode = resolveTunnelConfig({ enabled: false });
  }
  tunnelSharingEnabled = opts.share && namedTunnelMode.enabled;
  if (opts.share && !tunnelSharingEnabled) {
    log("INFO", "Tunnel off (tunnel.enabled = false) — no cloudflared will be started");
  }
  if (tunnelSharingEnabled) {
    // Defensive — already `false` at module init, but a fresh boot must never
    // start with an inherited restart-once budget "spent".
    namedProbeRestartAttempted = false;
    startTunnelProbe();
    // Try adopting tunnel kept alive from previous upgrade; spawn new if dead.
    // Not when it routes by hostname for the review address: the previous
    // supervisor chose those routes, the previous worker's port among them.
    const routesByHostname = ppmConnectorRoutesByHostname(namedTunnelMode);
    if (routesByHostname) log("INFO", "Tunnel routes the review address too — starting a fresh one with this supervisor's routes");
    tunnelAdopted = !routesByHostname && (await adoptTunnel());
    if (tunnelAdopted) {
      log("INFO", "Tunnel adopted from previous instance — public URL preserved");
    } else {
      log("WARN", "Tunnel adoption failed/skipped — spawning FRESH tunnel (public URL will change)");
      await killStaleTunnel(); // kill orphaned tunnel before spawning new one
    }
    // Sweep leftover cloudflared orphans (crashed supervisors / pre-fix stale
    // loops) so they don't saturate the network and false-trigger regeneration.
    await reapOrphanedTunnels(tunnelAdopted ? adoptedTunnelPid : null);
  } else if (opts.share) {
    // Switched off while a tunnel from an earlier boot is still alive: nothing
    // adopts or probes it now, so it would go on serving a stale origin with no
    // supervisor watching it.
    await killStaleTunnel();
    await reapOrphanedTunnels(null);
  }

  // The edge owns the public port, so it must exist before anything else tries
  // to use that port — and it must be started BEFORE the server child. The
  // edge's listening socket lives in the edge process, so a server spawned
  // afterwards cannot inherit it; reversing this order would put the socket in
  // reach of the server's chat/tool/MCP descendants and reintroduce the very
  // zombie-port failure the edge exists to prevent.
  //
  // Prefer the port the adopted tunnel already points at: binding anywhere else
  // would strand cloudflared on a dead origin and force a URL rotation.
  const publicPort = tunnelAdopted && tunnelPort !== null ? tunnelPort : opts.port;
  if (publicPort !== opts.port) {
    log("INFO", `Edge takes tunnel origin port ${publicPort} over configured ${opts.port} (public URL continuity)`);
  }

  // Adoption MUST be attempted before any bind probe. `ensureBindablePort`
  // treats a PPM process holding the port as debris to reclaim and tree-kills
  // it — which, for a healthy adopted edge, would destroy the one thing keeping
  // the public URL alive across the upgrade. Probe only when there is no edge.
  let boundPublicPort = publicPort;
  if (!(await adoptEdge(publicPort, opts.host))) {
    boundPublicPort = await ensureBindablePort(publicPort, opts.host);
    if (boundPublicPort !== publicPort) {
      log("WARN", `Public port ${publicPort} unbindable — edge moved to ${boundPublicPort}. This is now the ONLY thing that can rotate the public URL.`);
    }
    await spawnEdge(boundPublicPort, opts.host, logFd);
  }
  _opts.port = boundPublicPort;
  updateStatus({ port: boundPublicPort });
  startEdgeProbe(boundPublicPort, opts.host, logFd);

  // Sanity check, not a port-move trigger: if the edge could not take the port
  // the adopted tunnel points at, that tunnel is now aimed at a dead origin and
  // would serve nothing. Drop it so the fresh-tunnel path below replaces it.
  // Unreachable in normal operation — reaching it means a zombie held the
  // public port, which is the one remaining way the public URL can rotate.
  if (tunnelAdopted && tunnelPort !== null && tunnelPort !== boundPublicPort) {
    log("WARN", `Adopted tunnel targets origin ${tunnelPort} but the edge bound ${boundPublicPort} — the public URL cannot be preserved, replacing the tunnel`);
    if (adoptedTunnelPid) { try { process.kill(adoptedTunnelPid, "SIGTERM"); } catch {} adoptedTunnelPid = null; }
    tunnelUrl = null;
    tunnelPort = null;
    updateStatus({ shareUrl: null, tunnelPid: null, tunnelPort: null });
    tunnelAdopted = false;
  }

  // The share host before PPM's tunnel: in `shared` mode PPM's connector routes the
  // share hostname to the worker, so the worker's port has to be known when it spawns.
  // After the orphan sweep above, which would otherwise take the share connector too.
  await initShareHost({
    logFd,
    ppmTunnel: () => ({ config: namedTunnelMode, linkOn: tunnelSharingEnabled }),
    restartPpmConnector: () => {
      if (tunnelSharingEnabled) restartTunnel(_opts.port);
    },
    gate: withProbeSpawnGate,
  }, prevStatus.shareHostPid, { ppmRestarting: true });

  // Spawn server + (fresh) tunnel in parallel
  const promises: Promise<void>[] = [spawnServer(serverArgs, logFd, initialStartReason({ isUpgrade, uptimeS: machineUptimeS(), takeRequest, previousDeath: await previousDeathP }))];
  const tunnelLoopStarted = tunnelSharingEnabled && !tunnelAdopted;
  if (tunnelLoopStarted) promises.push(spawnTunnel(_opts.port));

  await Promise.all(promises);

  // If upgrading, selfReplace handles process.exit — wait for it
  if (getState() === "upgrading") {
    log("INFO", "Server loop exited during upgrade, waiting for selfReplace to finish");
    await new Promise(() => {}); // selfReplace will call process.exit()
  }

  // If we get here, both loops exited (shutdown or max restarts)
  if (shuttingDown) log("INFO", "Supervisor exiting");
  else log("FATAL", `Supervisor exiting unexpectedly (exit 1, state=${getState()}, server loop ended, tunnel loop ${tunnelLoopStarted ? "ended" : "never started here (adopted or switched off)"})`);
  process.exit(shuttingDown ? 0 : 1);
}

// ─── CLI entry point ───────────────────────────────────────────────────
if (process.argv.includes("__supervise__")) {
  const idx = process.argv.indexOf("__supervise__");
  const port = parseInt(process.argv[idx + 1] ?? "8080", 10);
  const host = process.argv[idx + 2] ?? "0.0.0.0";
  const profileRaw = process.argv[idx + 3];
  const profile = profileRaw && profileRaw !== "_" && !profileRaw.startsWith("--") ? profileRaw : undefined;
  // Tunnel always enabled — cloudflared shares the server publicly. `--share` is a deprecated no-op
  // (see src/server/index.ts:227, src/index.ts:27). Supervisor must not gate on it.
  const share = true;

  // Every line of this process — its own and those of the tunnel, upgrade and cloud code it
  // hosts, which log through `console.*` — goes to ppm.log, and to the journal through stderr.
  installFileLogSink({ echo: "stderr", routeConsole: true });

  // Set DB profile for supervisor (needed to read config)
  if (profile) {
    const { setDbProfile } = await import("./db.service.ts");
    setDbProfile(profile);
  }
  const { startLogLevelSync } = await import("./log-level-config.ts");
  startLogLevelSync();

  runSupervisor({ port, host, profile, share, minimal: process.argv.includes("--minimal") });
}
