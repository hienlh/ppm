import { compare, call, check, finish, HOMES } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, unlinkSync, mkdirSync, chmodSync, copyFileSync } from "node:fs";
import { basename, join } from "node:path";
import { hostname as osHostname } from "node:os";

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

const writeCertBoth = (payload) => {
  for (const side of ["ts", "rs"]) {
    const p = CERTS[side];
    if (payload == null) {
      try { unlinkSync(p); } catch {}
    } else {
      const b64 = Buffer.from(JSON.stringify(payload)).toString("base64");
      writeFileSync(p, `-----BEGIN ARGO TUNNEL TOKEN-----\n${b64}\n-----END ARGO TUNNEL TOKEN-----\n`);
    }
  }
};

const clearCmds = () => {
  for (const side of ["ts", "rs"]) {
    try { unlinkSync(join(HOMES[side], ".supervisor-cmd")); } catch {}
  }
};

const writeStatusBoth = (obj) => {
  for (const side of ["ts", "rs"]) {
    const p = join(HOMES[side], "status.json");
    if (obj == null) {
      try { unlinkSync(p); } catch {}
    } else {
      writeFileSync(p, JSON.stringify(obj));
    }
  }
};

const hostSan = osHostname().toLowerCase().replace(/[^a-z0-9-]/g, "-");
const expectedName = (prefix, home) => {
  const dir = basename(home).toLowerCase().replace(/^\.+/, "").replace(/[^a-z0-9-]/g, "-");
  return `${prefix}-${hostSan}-${dir || "alt"}`.slice(0, 32);
};
const SHARE_TS = expectedName("ppm-share", HOMES.ts);
const SHARE_RS = expectedName("ppm-share", HOMES.rs);
const PPM_TS = expectedName("ppm", HOMES.ts);
const PPM_RS = expectedName("ppm", HOMES.rs);
const normTunnelName = (r) => {
  const text = JSON.stringify(r)
    .replaceAll(SHARE_TS, "<SHARE_TUNNEL>")
    .replaceAll(SHARE_RS, "<SHARE_TUNNEL>")
    .replaceAll(PPM_TS, "<PPM_TUNNEL>")
    .replaceAll(PPM_RS, "<PPM_TUNNEL>");
  return JSON.parse(text);
};

const ZONE_A = "a".repeat(32);
const ACCT_A = "b".repeat(32);

// Dummy alive process trapping SIGUSR2 so reload signals do not kill it
const fakeSup = Bun.spawn(["sh", "-c", 'trap "" USR2; while true; do sleep 1; done'], { stdout: "ignore", stderr: "ignore", stdin: "ignore" });

try {
  // 1. Auth guard
  await compare("unauthenticated /api/share-host/status", "/api/share-host/status", "GET", undefined, { login: false, expectStatus: 401 });

  // 2. Initial status (unsupervised, disabled, quick)
  await compare("initial status", "/api/share-host/status", "GET", undefined, { expectStatus: 200 });

  // 3. Cross-origin guard on mutating routes
  for (const path of ["/api/share-host/enabled", "/api/share-host/quick", "/api/share-host/setup"]) {
    const [ct, cr] = [
      await call("ts", path, "POST", {}, { headers: { origin: "https://evil.example" } }),
      await call("rs", path, "POST", {}, { headers: { origin: "https://evil.example" } }),
    ];
    check(`cross-origin rejected ${path} -> 403`,
      ct.status === 403 && cr.status === 403 && JSON.stringify(ct.body) === JSON.stringify(cr.body),
      { ts: { status: ct.status, body: ct.body }, rs: { status: cr.status, body: cr.body } });
  }

  // 4. POST /enabled validation & supervisor states
  await compare("enabled non-boolean -> 400", "/api/share-host/enabled", "POST", { enabled: "yes" }, { expectStatus: 400 });
  await compare("enable without supervisor", "/api/share-host/enabled", "POST", { enabled: true }, { expectStatus: 200 });

  // Outdated supervisor (alive PID, missing "reshare" cap)
  writeStatusBoth({ supervisorPid: fakeSup.pid, capabilities: ["retunnel"] });
  await compare("status with outdated supervisor", "/api/share-host/status", "GET", undefined, { expectStatus: 200 });
  await compare("enable with outdated supervisor", "/api/share-host/enabled", "POST", { enabled: true }, { expectStatus: 200 });

  // Modern supervisor (has "reshare" cap) + live worker & connector PIDs
  writeStatusBoth({
    supervisorPid: fakeSup.pid,
    capabilities: ["retunnel", "reshare"],
    shareHostPid: fakeSup.pid,
    shareHostTunnelPid: fakeSup.pid,
    shareHostUrl: "https://live-share.trycloudflare.com/some/path",
    shareHostWarning: "reconnecting soon",
  });
  clearCmds();
  await compare("enable with modern supervisor -> applied=true", "/api/share-host/enabled", "POST", { enabled: true }, { expectStatus: 200 });
  check(".supervisor-cmd reshare written on both",
    JSON.parse(readFileSync(join(HOMES.ts, ".supervisor-cmd"), "utf8")).action === "reshare"
    && JSON.parse(readFileSync(join(HOMES.rs, ".supervisor-cmd"), "utf8")).action === "reshare");
  clearCmds();

  // Status reflects live worker, connected, origin-normalized URL, warning, canApply
  await compare("status reflects live quick share host", "/api/share-host/status", "GET", undefined, { expectStatus: 200 });

  // 5. GET /zone without cert -> 400; with valid cert -> share.<zone>
  await compare("zone without cert -> 400", "/api/share-host/zone", "GET", undefined, { expectStatus: 400 });
  writeCertBoth({ zoneID: ZONE_A, accountID: ACCT_A, apiToken: "valid-cf-token" });
  setCfApiState({ verifyMode: "valid", zoneName: "example.test", tunnels: [], dnsRecords: {} });
  await compare("zone with valid cert -> 200", "/api/share-host/zone", "GET", undefined, { expectStatus: 200 });

  // 6. POST /setup validation & collision checks
  await compare("setup invalid mode -> 400", "/api/share-host/setup", "POST", { mode: "quick", hostname: "share.example.test" }, { expectStatus: 400 });
  await compare("setup missing hostname -> 400", "/api/share-host/setup", "POST", { mode: "named", hostname: "  " }, { expectStatus: 400 });
  await compare("setup shared before ppm named -> 400", "/api/share-host/setup", "POST", { mode: "shared", hostname: "share.example.test" }, { expectStatus: 400 });
  await compare("setup apex rejected -> 400", "/api/share-host/setup", "POST", { mode: "named", hostname: "example.test" }, { expectStatus: 400 });
  await compare("setup wrong zone -> 400", "/api/share-host/setup", "POST", { mode: "named", hostname: "share.other.test" }, { expectStatus: 400 });

  // Foreign DNS record collision
  setCfApiState({
    verifyMode: "valid",
    zoneName: "example.test",
    tunnels: [],
    dnsRecords: { "taken.example.test": [{ content: "foreign-tunnel.cfargotunnel.com" }] },
  });
  await compare("setup foreign DNS collision -> 400", "/api/share-host/setup", "POST", { mode: "named", hostname: "taken.example.test" }, { expectStatus: 400 });

  // Active share tunnel running elsewhere -> 409
  setCfApiState({
    verifyMode: "valid",
    zoneName: "example.test",
    tunnels: [{ id: "22222222-2222-2222-2222-222222222222", anyName: true, connections: [{}] }],
    dnsRecords: {},
  });
  await compare("setup active share tunnel elsewhere -> 409", "/api/share-host/setup", "POST", { mode: "named", hostname: "share.example.test" }, { normalize: normTunnelName, expectStatus: 409 });

  // 7. Named share host happy path
  setCfApiState({ verifyMode: "valid", zoneName: "example.test", tunnels: [], dnsRecords: {} });
  clearCmds();
  await compare("setup named share host -> 200", "/api/share-host/setup", "POST", { mode: "named", hostname: "share.example.test" }, { normalize: normTunnelName, expectStatus: 200 });
  clearCmds();
  // Remove live quick tunnel pid to verify stable URL fallback (`https://share.example.test`)
  writeStatusBoth({ supervisorPid: fakeSup.pid, capabilities: ["retunnel", "reshare"], shareHostPid: fakeSup.pid });
  await compare("status after named setup (stable url fallback)", "/api/share-host/status", "GET", undefined, { normalize: normTunnelName, expectStatus: 200 });

  // 8. POST /quick switches back to quick
  await compare("switch to quick address -> 200", "/api/share-host/quick", "POST", undefined, { expectStatus: 200 });
  clearCmds();
  await compare("status after quick switch", "/api/share-host/status", "GET", undefined, { expectStatus: 200 });

  // 9. Set up PPM's own named tunnel (`ppm.example.test`), then test `shared` share-host mode
  await compare("setup ppm named tunnel first", "/api/tunnel/named/setup", "POST", { hostname: "ppm.example.test" }, { normalize: normTunnelName, expectStatus: 200 });
  clearCmds();

  // Picking PPM's own hostname for share host -> 400
  await compare("setup using ppm own hostname -> 400", "/api/share-host/setup", "POST", { mode: "shared", hostname: "ppm.example.test" }, { expectStatus: 400 });

  // Shared mode when PPM's tunnel missing on CF -> 400
  setCfApiState({ verifyMode: "valid", zoneName: "example.test", tunnels: [], dnsRecords: {} });
  await compare("setup shared when ppm tunnel missing -> 400", "/api/share-host/setup", "POST", { mode: "shared", hostname: "share.example.test" }, { normalize: normTunnelName, expectStatus: 400 });

  // Shared mode happy path reusing our previous share.example.test DNS (pointing at our named share tunnel -> allowed overwrite!)
  setCfApiState({
    verifyMode: "valid",
    zoneName: "example.test",
    tunnels: [{ id: "33333333-3333-3333-3333-333333333333", anyName: true, connections: [] }],
    dnsRecords: { "share.example.test": [{ content: "33333333-3333-3333-3333-333333333333.cfargotunnel.com" }] },
  });
  await compare("setup shared share host -> 200", "/api/share-host/setup", "POST", { mode: "shared", hostname: "share.example.test" }, { normalize: normTunnelName, expectStatus: 200 });
  clearCmds();
  await compare("status after shared setup", "/api/share-host/status", "GET", undefined, { normalize: normTunnelName, expectStatus: 200 });

  // 10. Switch off -> running/connected/url/warning all cleared
  await compare("disable share host -> 200", "/api/share-host/enabled", "POST", { enabled: false }, { expectStatus: 200 });
  clearCmds();
  await compare("status after disable", "/api/share-host/status", "GET", undefined, { normalize: normTunnelName, expectStatus: 200 });
} finally {
  try { fakeSup.kill(); } catch {}
  writeCertBoth(null);
  writeStatusBoth(null);
  clearCmds();
}

finish("p10-share-host");
