import { compare, call, check, finish, globalEvents, HOMES } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, existsSync, unlinkSync, mkdirSync, chmodSync, copyFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

const CERTS = {
  ts: join(HOMES.ts, "origin-cert.pem"),
  rs: join(HOMES.rs, "origin-cert.pem"),
};

// Install fake cloudflared in both scratch homes
for (const side of ["ts", "rs"]) {
  const binDir = join(HOMES[side], "bin");
  mkdirSync(binDir, { recursive: true });
  const dst = join(binDir, "cloudflared");
  copyFileSync("/contracts/fake-cloudflared.sh", dst);
  chmodSync(dst, 0o755);
}

const setCfApiState = (obj) => writeFileSync("/scratch/cf-api-state.json", JSON.stringify(obj));

const writeCert = (side, payload) => {
  const p = CERTS[side];
  if (payload == null) {
    try { unlinkSync(p); } catch {}
    return;
  }
  if (typeof payload === "string") {
    writeFileSync(p, payload);
    return;
  }
  const b64 = Buffer.from(JSON.stringify(payload)).toString("base64");
  writeFileSync(p, `-----BEGIN ARGO TUNNEL TOKEN-----\n${b64}\n-----END ARGO TUNNEL TOKEN-----\n`);
};

const writeCertBoth = (payload) => { writeCert("ts", payload); writeCert("rs", payload); };

const ZONE_A = "a".repeat(32);
const ACCT_A = "b".repeat(32);
const ZONE_B = "c".repeat(32);

// Mask per-side tunnelName suffix (-reference vs -rust) when comparing responses
const normTunnelName = (r) => {
  const text = JSON.stringify(r)
    .replaceAll("-reference", "-HOME")
    .replaceAll("-rust", "-HOME");
  return JSON.parse(text);
};

// Dummy alive process acting as a fake supervisor PID for reload/confirm tests (traps SIGUSR2 so reload signal does not kill it)
const fakeSup = Bun.spawn(["sh", "-c", 'trap "" USR2; while true; do sleep 1; done'], { stdout: "ignore", stderr: "ignore", stdin: "ignore" });
const events = await globalEvents();

try {
  // 1. Auth check
  await compare("unauthenticated /api/tunnel", "/api/tunnel", "GET", undefined, { login: false, expectStatus: 401 });

  // 2. GET /api/tunnel initial state
  await compare("initial tunnel status", "/api/tunnel", "GET", undefined, { expectStatus: 200 });

  // 3. POST /api/tunnel/enabled validation + toggle off/on
  await compare("enabled non-boolean", "/api/tunnel/enabled", "POST", { enabled: "yes" }, { expectStatus: 400 });
  await compare("disable public tunnel", "/api/tunnel/enabled", "POST", { enabled: false }, { expectStatus: 200 });
  await compare("status shows enabled=false", "/api/tunnel", "GET", undefined, { expectStatus: 200 });
  await compare("start while disabled -> 409", "/api/tunnel/start", "POST", undefined, { expectStatus: 409 });
  await compare("re-enable public tunnel", "/api/tunnel/enabled", "POST", { enabled: true }, { expectStatus: 200 });

  // 4. Quick tunnel start / reuse / /api/info / stop
  await compare("start quick tunnel", "/api/tunnel/start", "POST", undefined, { expectStatus: 200 });
  await compare("reuse quick tunnel", "/api/tunnel/start", "POST", undefined, { expectStatus: 200 });
  await compare("tunnel status active", "/api/tunnel", "GET", undefined, { expectStatus: 200 });
  {
    const [it, ir] = [await call("ts", "/api/info", "GET", undefined, { login: false }), await call("rs", "/api/info", "GET", undefined, { login: false })];
    check("/api/info reflects tunnel_active=true", it.body.data.tunnel_active === true && ir.body.data.tunnel_active === true, { ts: it.body, rs: ir.body });
  }
  await compare("stop quick tunnel", "/api/tunnel/stop", "POST", undefined, { expectStatus: 200 });
  await compare("tunnel status inactive after stop", "/api/tunnel", "GET", undefined, { expectStatus: 200 });

  // 5. Named tunnel status + dismiss + unsupported methods return 404 (not 405) matching Hono
  await compare("named status initial", "/api/tunnel/named/status", "GET", undefined, { expectStatus: 200 });
  for (const m of ["POST", "PUT", "PATCH", "DELETE"]) {
    await compare(`named status ${m} -> 404`, "/api/tunnel/named/status", m, undefined, { expectStatus: 404 });
  }
  await compare("named dismiss", "/api/tunnel/named/dismiss", "POST", undefined, { expectStatus: 200 });
  await compare("named status dismissed=true", "/api/tunnel/named/status", "GET", undefined, { expectStatus: 200 });

  // 6. Cross-origin guard on mutating named-tunnel routes
  for (const path of ["/api/tunnel/named/login", "/api/tunnel/named/login/cancel", "/api/tunnel/named/setup", "/api/tunnel/named/disable"]) {
    const [ct, cr] = [
      await call("ts", path, "POST", {}, { headers: { origin: "https://evil.example" } }),
      await call("rs", path, "POST", {}, { headers: { origin: "https://evil.example" } }),
    ];
    check(`cross-origin rejected ${path} -> 403`,
      ct.status === 403 && cr.status === 403 && JSON.stringify(ct.body) === JSON.stringify(cr.body),
      { ts: { status: ct.status, body: ct.body }, rs: { status: cr.status, body: cr.body } });
  }

  // 7. Zone read without cert / invalid cert
  await compare("zone without cert -> 400", "/api/tunnel/named/zone", "GET", undefined, { expectStatus: 400 });
  writeCertBoth("not a valid pem");
  await compare("named status invalid cert", "/api/tunnel/named/status", "GET", undefined, { expectStatus: 200 });
  await compare("zone with invalid cert -> 400", "/api/tunnel/named/zone", "GET", undefined, { expectStatus: 400 });
  writeCertBoth(null);

  // 8. Login spawn -> URL broadcast -> idempotent second call -> cancel
  events.clear();
  await compare("start login spawns cloudflared", "/api/tunnel/named/login", "POST", undefined, { expectStatus: 200 });
  check("both servers broadcast tunnel:login_url", await events.seen("tunnel:login_url"));
  await compare("second login returns active snapshot", "/api/tunnel/named/login", "POST", undefined, { expectStatus: 200 });
  await compare("cancel login", "/api/tunnel/named/login/cancel", "POST", undefined, { expectStatus: 200 });
  check("both servers broadcast tunnel:login_state cancelled", await events.seen("tunnel:login_state"));

  // 9. Login cert-present shortcuts: unreachable (keeps cert), valid (already logged in), relogin (moves cert aside)
  writeCertBoth({ zoneID: ZONE_A, accountID: ACCT_A, apiToken: "valid-cf-token" });
  setCfApiState({ verifyMode: "unreachable", zoneName: "example.test" });
  await compare("login verify unreachable -> error snapshot", "/api/tunnel/named/login", "POST", undefined, { expectStatus: 200 });
  check("unreachable does not rename cert aside", existsSync(CERTS.ts) && existsSync(CERTS.rs));

  setCfApiState({ verifyMode: "valid", zoneName: "example.test" });
  await compare("login verify valid -> already logged in", "/api/tunnel/named/login", "POST", undefined, { expectStatus: 200 });

  // ?relogin=1 moves cert aside and spawns login
  events.clear();
  await compare("relogin moves cert aside and spawns", "/api/tunnel/named/login?relogin=1", "POST", undefined, { expectStatus: 200 });
  check("relogin renamed cert aside on both", !existsSync(CERTS.ts) && !existsSync(CERTS.rs));
  // Wait for both sides to capture the login URL before cancelling, matching step 8 so login.url stays deterministic.
  if (!(await events.seen("tunnel:login_url"))) {
    throw new Error("timed out waiting for tunnel:login_url after relogin");
  }
  await compare("cancel relogin", "/api/tunnel/named/login/cancel", "POST", undefined, { expectStatus: 200 });

  // Restore valid cert for zone & setup tests
  writeCertBoth({ zoneID: ZONE_A, accountID: ACCT_A, apiToken: "valid-cf-token" });

  // 10. Zone info with valid cert
  await compare("zone info ok", "/api/tunnel/named/zone", "GET", undefined, { expectStatus: 200 });

  // 11. Setup validation & error cases
  await compare("setup invalid JSON", "/api/tunnel/named/setup", "POST", { raw: "{bad", type: "application/json" }, { expectStatus: 400 });
  await compare("setup empty hostname", "/api/tunnel/named/setup", "POST", { hostname: "  " }, { expectStatus: 400 });
  await compare("setup apex rejected", "/api/tunnel/named/setup", "POST", { hostname: "example.test" }, { expectStatus: 400 });
  await compare("setup www rejected", "/api/tunnel/named/setup", "POST", { hostname: "www.example.test" }, { expectStatus: 400 });
  await compare("setup two-level rejected", "/api/tunnel/named/setup", "POST", { hostname: "a.b.example.test" }, { expectStatus: 400 });
  await compare("setup wrong zone rejected", "/api/tunnel/named/setup", "POST", { hostname: "ppm.other.test" }, { expectStatus: 400 });

  // Foreign DNS record collision
  setCfApiState({
    verifyMode: "valid",
    zoneName: "example.test",
    dnsRecords: { "taken.example.test": [{ content: "other-tunnel.cfargotunnel.com" }] },
  });
  await compare("setup DNS collision -> 400", "/api/tunnel/named/setup", "POST", { hostname: "taken.example.test" }, { expectStatus: 400 });

  // Active tunnel owned by another instance -> 409
  setCfApiState({
    verifyMode: "valid",
    zoneName: "example.test",
    tunnels: [{ id: "11111111-1111-1111-1111-111111111111", anyName: true, connections: [{}] }],
  });
  await compare("setup active tunnel elsewhere -> 409", "/api/tunnel/named/setup", "POST", { hostname: "ppm.example.test" }, { normalize: normTunnelName, expectStatus: 409 });

  // Happy path setup without retunnel capability -> saves config and returns pending
  setCfApiState({ verifyMode: "valid", zoneName: "example.test", tunnels: [], dnsRecords: {} });
  events.clear();
  await compare("setup named tunnel (no retunnel cap)", "/api/tunnel/named/setup", "POST", { hostname: "ppm.example.test" }, { normalize: normTunnelName, expectStatus: 200 });
  check("setup broadcast tunnel:setup_step", await events.seen("tunnel:setup_step"));
  check("setup broadcast tunnel:setup_pending", await events.seen("tunnel:setup_pending"));

  // Check named status reflects saved config (masked token, mode=named, certState=ok)
  await compare("named status after setup", "/api/tunnel/named/status", "GET", undefined, { normalize: normTunnelName, expectStatus: 200 });

  // POST /api/tunnel/start blocked in named mode (409)
  await compare("quick start blocked in named mode -> 409", "/api/tunnel/start", "POST", undefined, { expectStatus: 409 });

  // Cert mismatch detection when cert switches to a different zoneID
  writeCertBoth({ zoneID: ZONE_B, accountID: ACCT_A, apiToken: "other-token" });
  await compare("named status cert mismatch", "/api/tunnel/named/status", "GET", undefined, { normalize: normTunnelName, expectStatus: 200 });
  await compare("zone rejected on cert mismatch -> 400", "/api/tunnel/named/zone", "GET", undefined, { expectStatus: 400 });
  writeCertBoth({ zoneID: ZONE_A, accountID: ACCT_A, apiToken: "valid-cf-token" });

  // Supervisor reload + background confirmation -> tunnel:setup_done!
  for (const side of ["ts", "rs"]) {
    writeFileSync(join(HOMES[side], "status.json"), JSON.stringify({
      supervisorPid: fakeSup.pid,
      capabilities: ["retunnel"],
      tunnelMode: "quick",
      shareUrl: "https://old.trycloudflare.com",
    }));
  }
  events.clear();
  await compare("setup with supervisor retunnel cap", "/api/tunnel/named/setup", "POST", { hostname: "app.example.test" }, { normalize: normTunnelName, expectStatus: 200 });
  // Verify .supervisor-cmd was written on both sides
  check(".supervisor-cmd retunnel written on both",
    JSON.parse(readFileSync(join(HOMES.ts, ".supervisor-cmd"), "utf8")).action === "retunnel"
    && JSON.parse(readFileSync(join(HOMES.rs, ".supervisor-cmd"), "utf8")).action === "retunnel");

  // Simulate supervisor completing the reload by updating status.json
  for (const side of ["ts", "rs"]) {
    try { unlinkSync(join(HOMES[side], ".supervisor-cmd")); } catch {}
    writeFileSync(join(HOMES[side], "status.json"), JSON.stringify({
      supervisorPid: fakeSup.pid,
      capabilities: ["retunnel"],
      tunnelMode: "named",
      shareUrl: "https://app.example.test",
    }));
  }
  check("both servers confirm reload and broadcast tunnel:setup_done", await events.seen("tunnel:setup_done"));

  // 12. Disable named tunnel -> mode back to quick
  await compare("disable named tunnel", "/api/tunnel/named/disable", "POST", undefined, { expectStatus: 200 });
  await compare("named status after disable", "/api/tunnel/named/status", "GET", undefined, { normalize: normTunnelName, expectStatus: 200 });
} finally {
  events.close();
  try { fakeSup.kill(); } catch {}
}

finish("p10-tunnel");
