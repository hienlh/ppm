# Supervisor Tunnels, Share-Host & Cloud-WS Handoff (`p15-supervisor-tunnels`)

Handoff for `951f774a` from the `main@8e6a0e29` P10 Network audit. Server-side network routes, startup adoption/Tailscale re-apply, shutdown cleanup, and cross-module tunnel wiring live on `p15-net-gaps`; this document scopes the remaining **supervisor-side** runtime (Group B).

---

## Current Rust Hook Points

- [`ppm-server/src/supervisor/mod.rs`](../ppm-server/src/supervisor/mod.rs)
  - Lines `109–117`: `pub trait TunnelHook` (`on_retunnel(&self, home, public_port)`, `on_reshare(&self, home)`) and `NoopTunnelHook`.
  - Lines `1008–1016`: `CmdAction::Reshare` and `CmdAction::Retunnel` dispatch into `self.tunnel_hook`.
  - Line `2065`: `status.json` already advertises `"capabilities": ["retunnel", "reshare"]` and preserves `tunnelPid`, `shareUrl`, `tunnelPort`, `tunnelMode`, `tunnelWarning` on upgrade/crash recovery (`2059–2064`), while `watchdog.rs:570` / `supervisor/mod.rs:398` already protect `["edgePid", "tunnelPid", "shareHostPid", "shareHostTunnelPid"]`.
  - Line `2083` & `2155–2168`: `read_tunnel_enabled_setting(&home)` currently returns `false` when `ppm-rs.db` cannot be opened; TS `resolveTunnelConfig(undefined).enabled` defaults to **`true`** (fresh start before DB creation should default enabled).
  - Line `2134`: `tunnel_hook: Arc::new(NoopTunnelHook)` — no `cloudflared`, no `__share_host__` worker, and no `cloud-ws` client are ever started.
- [`ppm-server/src/main.rs`](../ppm-server/src/main.rs)
  - Lines `228–236`: dispatches `__supervise__` and `__edge__`, but has no `__share_host__ <port>` subcommand yet.
- Reusable Rust network modules already implemented on `main`:
  - `network/cloudflared.rs` (`ensure_cloudflared`, `quick_tunnel_args_to`, `ensure_quick_tunnel_config`)
  - `network/tunnel_service.rs` (`resolve_tunnel_config`, `extract_app_tunnel_url`)
  - `network/named_tunnel_core.rs` (`ensure_named_tunnel_config`, `token_shape_valid`, `read_origin_cert_state`)
  - `network/share_host.rs` (`resolve_share_host_config`, `read_share_host_live`, `origin_of`)
  - `network/cloud.rs` (`get_cloud_device`, `save_cloud_device`, `get_cloud_auth`)
  - `network/supervisor_state.rs` (`read_status`, `update_status_if_exists`)

---

## 1. Supervisor Quick & Named Tunnel Supervision (`retunnel`)

**TS reference (`b22b8718`):**
- `src/services/supervisor.ts` (`spawnTunnel` lines `1253–1281+`, retunnel dispatch lines `2651–2679`, `2821–2847`, probe/restart/adoption loops)
- `src/services/named-tunnel/named-tunnel-runtime.ts` (`readTunnelConfigFresh`, `chooseTunnelSpawn`)
- `src/services/named-tunnel/named-tunnel-args.ts` (`namedRunArgs` + ingress file writing, including extra routes when share-host is in `shared` mode)
- `src/services/named-tunnel/named-tunnel-readiness.ts` (readiness detection on `cloudflared` stderr)
- `src/services/named-tunnel/named-tunnel-probe-state.ts` (probe state machine & dead-connector detection)
- `src/services/named-tunnel/named-tunnel-retry.ts` (automatic retry loop back to named mode after fallback-to-quick)
- `src/services/named-tunnel/network-ready.ts` (network readiness wait before retrying named tunnel)

**Exact parity points:**
1. **Fresh DB read every time:** Read `settings('tunnel')` fresh from SQLite on boot, start of `spawnTunnel`, and every `retunnel` (never rely on a stale cached config). Default `enabled = true` when row/DB absent.
2. **Master switch (`tunnel.enabled`):** When `false`, stop any running PPM `cloudflared`, write `shareUrl: null, tunnelPid: null, tunnelMode: null, tunnelWarning: null` to `status.json`, and do not respawn. When toggled back to `true` via `retunnel`, spawn immediately.
3. **Quick vs Named argv & generation counter:**
   - Use a monotonic `tunnelGeneration` so concurrent `retunnel` / exit / retry callbacks never spawn two connectors simultaneously.
   - Quick mode: `cloudflared::quick_tunnel_args_to(&home, &format!("http://127.0.0.1:{public_port}"))`; extract `https://<slug>.trycloudflare.com` (skipping `api.trycloudflare.com`) and publish `shareUrl`, `tunnelPid`, `tunnelPort`, `tunnelMode: "quick"`, `tunnelWarning`.
   - Named mode: `cloudflared tunnel run --token <token>` (or ingress config file when carrying `shared` share-host routes — see section 2); wait for connector registration readiness, publish `shareUrl: "https://<hostname>"`, `tunnelMode: "named"`, `tunnelPid`, `tunnelWarning: null`.
   - If named mode fails to start, fall back to quick tunnel with `tunnelWarning` set and schedule named retry (`named-tunnel-retry.ts` + `network-ready.ts`); a deliberate `retunnel` cancels any pending retry.
4. **Adoption across upgrade / supervisor crash:** When `keepDetached` is true and `prev_status.tunnelPid` is an alive `cloudflared` matching `tunnelPort` & current `tunnelMode` & `tunnel.enabled`, adopt it instead of killing & re-rolling the quick URL; otherwise reap leftover and respawn.
5. **Health probing & clean shutdown:** Probe tunnel liveness periodically; on unexpected exit or probe failure, respawn with backoff. On hard supervisor shutdown (not upgrade), stop the tunnel and clear `shareUrl`/`tunnelPid`.

---

## 2. Share-Host Gateway Worker & Supervision (`__share_host__`, `reshare`)

**TS reference (`b22b8718`):**
- `src/services/share-host/CLAUDE.md` (critical invariants!)
- `src/services/share-host/share-host-gateway.ts` (HTTP filter: allows ONLY `/s`, `/s/*` with `GET/HEAD/POST/PATCH/DELETE` and `/assets/share-[A-Za-z0-9_-]+(?:\.[A-Za-z0-9]+)+` with `GET/HEAD`; strips `Authorization`, `Cookie`, hop-by-hop headers; preserves `Host` and raw compressed body without decompressing; 404 everything else; retries briefly against `.server-port` during PPM restart)
- `src/services/share-host/share-host-worker.ts` (`<bin> __share_host__ <preferredPort>` loopback-only server on `127.0.0.1`; falls back to port `0` if preferred port taken; atomically publishes bound port to `.share-host-port`; spawns no children so socket isn't inherited; exits if parent supervisor dies on POSIX via `/proc/self/stat` or Windows job object)
- `src/services/share-host/share-host-args.ts` (connector argv & ingress files for `quick`, `named`, and `shared` modes)
- `src/services/share-host/share-host-connector.ts` (single `cloudflared` runner with backoff & exit handling)
- `src/services/share-host/share-host-supervision.ts` (`initShareHost`, `reconcileShareHost`, `reloadShareHost` on `reshare`, `stopShareHost`, `routesForPpmConnector`, `notePpmConnectorReady`)

**Exact parity points (critical Cloudflare invariant from `share-host/CLAUDE.md`):**
1. **Never run two connectors on one tunnel token:** In `shared` mode (share-host reusing PPM's named tunnel), **exactly one** connector runs at a time:
   - While PPM's public link is **on**: PPM's own connector carries BOTH hostnames (`routesForPpmConnector`: PPM hostname → `127.0.0.1:<public_port>`, share hostname → `127.0.0.1:<share_worker_port>`), and the share-host's own connector is **stopped**.
   - While PPM's public link is **off**: PPM's connector is stopped, and share-host runs its own connector (`shared-own`) routing only the share hostname → `127.0.0.1:<share_worker_port>`.
   - A `retunnel` hands the tunnel cleanly between the two (stop old connector before starting new).
2. **`status.json` fields:** Publish `shareHostPid`, `shareHostPort`, `shareHostTunnelPid`, `shareHostUrl`, `shareHostWarning` so `network/share_host.rs`, `design_share/address.rs`, `design_share/limits.rs`, and `web_browser/settings.rs` reflect live state immediately.
3. **`--minimal` mode:** Never start share-host worker or connector in `--minimal` mode (even on `reshare`/`retunnel`).
4. **Config freshness:** `reshare` re-reads `settings('share_host')` fresh from SQLite; `retunnel` re-reads `settings('tunnel')` and then reconciles share-host (`reconcileShareHost`).

---

## 3. Supervisor Cloud WebSocket Client (`cloud-ws`)

**TS reference (`b22b8718`):**
- `src/services/cloud-ws.service.ts` (320 lines: persistent WS connection to PPM Cloud, exponential backoff `[1,2,4,8,15,30,60]s` + jitter, 50-message outbound queue, 60s WS heartbeat, credential reload on auth-rejected close code)
- `src/services/supervisor.ts` lines `2023`, `2147–2406` (`connectCloud`, `heartbeatFn`, `state_change` events, remote `command` handling)

**Exact parity points:**
1. **Connection & auth:** Connect when `<home>/cloud-device.json` exists; reload `cloud-device.json` if Cloud closes with credential-rejection code (key rotated via `ppm cloud link`). Disconnect on unlink/shutdown.
2. **Heartbeat & `state_change`:** Send 60s `heartbeat` frames carrying `{ type: "heartbeat", tunnelUrl, state, appVersion, availableVersion, serverPid, uptime, deviceName, timestamp }` (reading `device_name` fresh from SQLite and syncing to `cloud-device.json` if changed), and emit `state_change` on supervisor state transitions.
3. **Remote commands:** Handle `KNOWN_CLOUD_COMMANDS = {"start", "restart", "resume", "stop", "shutdown", "status"}` — immediately send `command_ack`, execute via supervisor lifecycle, then send `command_result` (`success`, `error`, `data`); reject unknown actions cleanly.

---

## Verification Expectations (Fake Binaries Only)

- **Never** touch real Cloudflare tunnels, DNS records, Tailscale tailnets, or PPM Cloud accounts.
- Use fake `cloudflared` (e.g. `tests/contracts/fake-cloudflared.sh`) and a local mock HTTP/WS cloud server on loopback.
- Verify:
  1. Supervisor boot with `--share` starts quick tunnel → populates `status.json` `shareUrl`/`tunnelPid`/`tunnelMode`, and `POST /api/tunnel/enabled { enabled: false }` (`retunnel`) stops it and nulls `shareUrl`.
  2. `retunnel` switching quick ↔ named (fake `cloudflared` args + readiness + fallback-to-quick warning).
  3. `__share_host__` gateway allows `/s/*` & `/assets/share-*.js` (stripping `Authorization`/`Cookie`, preserving `Host` & `CF-Connecting-IP`) and returns `404` for `/api/*`, `/`, `/ws/*`.
  4. `reshare` starts/stops worker + connector (`quick`, `named`, and `shared` single-connector handoff across `retunnel`).
  5. Cloud WS heartbeat, `state_change`, and `command` (`status`/`restart`/`stop`/`resume` + unknown refusal) against a local loopback WS mock.
