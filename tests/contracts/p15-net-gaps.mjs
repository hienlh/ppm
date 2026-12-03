import { compare, compareSides, call, check, finish, HOMES, tokens } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, mkdirSync, copyFileSync, chmodSync } from "node:fs";
import { join } from "node:path";

// Install fake cloudflared in both scratch homes (never touch real Cloudflare tunnels/DNS).
for (const side of ["ts", "rs"]) {
  const binDir = join(HOMES[side], "bin");
  mkdirSync(binDir, { recursive: true });
  const dst = join(binDir, "cloudflared");
  copyFileSync("/contracts/fake-cloudflared.sh", dst);
  chmodSync(dst, 0o755);
}

// Local loopback fake PPM Cloud API for device-name rename sync parity.
let renameMode = "ok"; // "ok" | "error-500"
let devSeq = 0;
const devices = new Map();
const renameCalls = [];

const fakeCloud = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  async fetch(req) {
    const u = new URL(req.url);
    if (req.method === "POST" && u.pathname === "/api/devices") {
      const body = await req.json();
      const id = `dev-${body.name || "default"}-${++devSeq}`;
      const secret_key = `sec-${devSeq}`;
      devices.set(id, { id, secret_key, name: body.name });
      return Response.json({ id, secret_key });
    }
    const devMatch = u.pathname.match(/^\/api\/devices\/([^/]+)$/);
    if (req.method === "PUT" && devMatch) {
      const body = await req.json();
      renameCalls.push({ id: devMatch[1], name: body.name });
      if (renameMode === "error-500") return new Response("cloud boom", { status: 500 });
      const dev = devices.get(devMatch[1]);
      if (!dev) return new Response("not found", { status: 404 });
      dev.name = body.name;
      return Response.json({ id: dev.id, name: dev.name });
    }
    if (req.method === "DELETE" && devMatch) {
      devices.delete(devMatch[1]);
      return Response.json({ ok: true });
    }
    const hbMatch = u.pathname.match(/^\/api\/devices\/([^/]+)\/heartbeat$/);
    if (req.method === "POST" && hbMatch) {
      return Response.json({ ok: true });
    }
    return new Response("not found", { status: 404 });
  },
});

const cloudUrl = `http://127.0.0.1:${fakeCloud.port}`;

const tunnelRowOf = (body) => {
  const rows = body?.data;
  if (!Array.isArray(rows)) return null;
  return rows.find((r) => Array.isArray(r) && r[0] === "Tunnel")?.[1] ?? null;
};

try {
  // ── 1. Live quick tunnel wired into proxy settings, logs/environment, design-shares/address & CF-Connecting-IP rate limit ──
  await compare("proxy settings before tunnel start", "/api/settings/proxy", "GET", undefined, { expectStatus: 200 });
  await compare("design-share address before tunnel start", "/api/design-shares/address", "GET", undefined, { expectStatus: 200 });

  {
    const [et, er] = [await call("ts", "/api/logs/environment"), await call("rs", "/api/logs/environment")];
    const [tt, tr] = [tunnelRowOf(et.body), tunnelRowOf(er.body)];
    check("logs/environment Tunnel row matches before start", tt === tr && typeof tt === "string" && tt.includes("quick tunnel, not running"), { ts: tt, rs: tr });
  }

  // Start fake quick tunnel on both servers
  const [stTs, stRs] = [await call("ts", "/api/tunnel/start", "POST"), await call("rs", "/api/tunnel/start", "POST")];
  check("quick tunnel started on both servers", stTs.status === 200 && stRs.status === 200 && typeof stTs.body?.data?.url === "string" && stTs.body.data.url === stRs.body?.data?.url, { ts: stTs.body, rs: stRs.body });
  const liveUrl = stTs.body.data.url;
  const liveHost = new URL(liveUrl).host.toLowerCase();

  // GET & PUT /api/settings/proxy must expose live tunnelUrl, proxyEndpoint, openAiEndpoint
  {
    const [pt, pr] = [await call("ts", "/api/settings/proxy"), await call("rs", "/api/settings/proxy")];
    check(
      "GET /api/settings/proxy reflects live tunnelUrl and endpoints on both",
      pt.status === 200 && pr.status === 200
        && pt.body.data.tunnelUrl === liveUrl && pr.body.data.tunnelUrl === liveUrl
        && pt.body.data.proxyEndpoint === `${liveUrl}/proxy/v1/messages` && pr.body.data.proxyEndpoint === `${liveUrl}/proxy/v1/messages`
        && pt.body.data.openAiEndpoint === `${liveUrl}/proxy/v1/chat/completions` && pr.body.data.openAiEndpoint === `${liveUrl}/proxy/v1/chat/completions`,
      { ts: pt.body, rs: pr.body },
    );
    const [ut, ur] = [
      await call("ts", "/api/settings/proxy", "PUT", { enabled: false }),
      await call("rs", "/api/settings/proxy", "PUT", { enabled: false }),
    ];
    check(
      "PUT /api/settings/proxy also reflects live tunnelUrl and endpoints on both",
      ut.status === 200 && ur.status === 200
        && ut.body.data.tunnelUrl === liveUrl && ur.body.data.tunnelUrl === liveUrl
        && ut.body.data.proxyEndpoint === `${liveUrl}/proxy/v1/messages` && ur.body.data.proxyEndpoint === `${liveUrl}/proxy/v1/messages`
        && ut.body.data.openAiEndpoint === `${liveUrl}/proxy/v1/chat/completions` && ur.body.data.openAiEndpoint === `${liveUrl}/proxy/v1/chat/completions`,
      { ts: ut.body, rs: ur.body },
    );
  }

  // GET /api/logs/environment reflects running tunnel (no ", not running")
  {
    const [et, er] = [await call("ts", "/api/logs/environment"), await call("rs", "/api/logs/environment")];
    const [tt, tr] = [tunnelRowOf(et.body), tunnelRowOf(er.body)];
    check(
      "logs/environment Tunnel row drops ', not running' while quick tunnel is active",
      tt === tr && typeof tt === "string" && tt.includes("quick tunnel") && !tt.includes("not running"),
      { ts: tt, rs: tr },
    );
  }

  // GET /api/design-shares/address reports unsupervised quick tunnel (and refreshes forwarded hosts cache!)
  await compare("design-share address reports active unsupervised quick tunnel", "/api/design-shares/address", "GET", undefined, { expectStatus: 200 });
  {
    const [at, ar] = [await call("ts", "/api/design-shares/address"), await call("rs", "/api/design-shares/address")];
    check(
      "design-share address has kind=quick and live url on both",
      at.body.data?.kind === "quick" && ar.body.data?.kind === "quick" && at.body.data?.url === liveUrl && ar.body.data?.url === liveUrl,
      { ts: at.body, rs: ar.body },
    );
  }

  // Guest /s/:code/comments rate limit uses CF-Connecting-IP ONLY for own live tunnel host (and ignores forged Host)
  {
    const hitComments = (side, host, ip) =>
      call(side, "/s/not-a-valid-code/comments", "GET", undefined, {
        login: false,
        headers: { host, "cf-connecting-ip": ip },
      });

    // Exhaust 120/min budget for IP 203.0.113.10 on own tunnel host
    let lastTs = 0;
    let lastRs = 0;
    for (let i = 0; i < 121; i++) {
      const [a, b] = await Promise.all([
        hitComments("ts", liveHost, "203.0.113.10"),
        hitComments("rs", liveHost, "203.0.113.10"),
      ]);
      lastTs = a.status;
      lastRs = b.status;
    }
    check("121st read from same CF-Connecting-IP on own tunnel host hits 429 on both", lastTs === 429 && lastRs === 429, { ts: lastTs, rs: lastRs });

    // A different CF-Connecting-IP on own tunnel host has its own fresh bucket (404, not 429)
    const [isoTs, isoRs] = await Promise.all([
      hitComments("ts", liveHost, "203.0.113.11"),
      hitComments("rs", liveHost, "203.0.113.11"),
    ]);
    check("distinct CF-Connecting-IP on own tunnel host stays unthrottled (404) on both", isoTs.status === 404 && isoRs.status === 404, { ts: isoTs.status, rs: isoRs.status });

    // Forged Host does NOT trust CF-Connecting-IP: all spoofed IPs share the single "local" bucket
    let forgedTs = 0;
    let forgedRs = 0;
    for (let i = 0; i < 121; i++) {
      const [a, b] = await Promise.all([
        hitComments("ts", "evil.example.com", "203.0.113.20"),
        hitComments("rs", "evil.example.com", "203.0.113.20"),
      ]);
      forgedTs = a.status;
      forgedRs = b.status;
    }
    const [spoofTs, spoofRs] = await Promise.all([
      hitComments("ts", "evil.example.com", "203.0.113.21"),
      hitComments("rs", "evil.example.com", "203.0.113.21"),
    ]);
    check(
      "forged Host ignores CF-Connecting-IP so second spoofed IP still hits shared local 429 on both",
      forgedTs === 429 && forgedRs === 429 && spoofTs.status === 429 && spoofRs.status === 429,
      { forgedTs, forgedRs, spoofTs: spoofTs.status, spoofRs: spoofRs.status },
    );
  }

  // Stop quick tunnel and verify proxy settings, logs/environment, and design-share address clear back to stopped
  await compare("stop quick tunnel", "/api/tunnel/stop", "POST", undefined, { expectStatus: 200 });
  await compare("proxy settings after tunnel stop", "/api/settings/proxy", "GET", undefined, { expectStatus: 200 });
  await compare("design-share address after tunnel stop", "/api/design-shares/address", "GET", undefined, { expectStatus: 200 });
  {
    const [et, er] = [await call("ts", "/api/logs/environment"), await call("rs", "/api/logs/environment")];
    const [tt, tr] = [tunnelRowOf(et.body), tunnelRowOf(er.body)];
    check("logs/environment reports not running again after stop", tt === tr && typeof tt === "string" && tt.includes("quick tunnel, not running"), { ts: tt, rs: tr });
  }

  // ── 2. PUT /api/settings/device-name cloud rename sync parity ──
  await compare("device-name when unlinked -> cloud_synced=false", "/api/settings/device-name", "PUT", { device_name: "local-only" }, { expectStatus: 200 });

  await compare("cloud login against fake loopback cloud", "/api/cloud/login", "POST", {
    access_token: "tok-dev",
    refresh_token: "ref-dev",
    email: "dev@example.test",
    cloud_url: cloudUrl,
  }, { expectStatus: 200 });

  const [lkTs, lkRs] = [
    await call("ts", "/api/cloud/link", "POST", { name: "box-init" }),
    await call("rs", "/api/cloud/link", "POST", { name: "box-init" }),
  ];
  check("linked both sides to fake cloud", lkTs.status === 200 && lkRs.status === 200, { ts: lkTs.body, rs: lkRs.body });

  renameCalls.length = 0;
  await compare("device-name when linked -> cloud_synced=true", "/api/settings/device-name", "PUT", { device_name: "  my-workstation  " }, { expectStatus: 200 });
  {
    const tsDev = JSON.parse(readFileSync(join(HOMES.ts, "cloud-device.json"), "utf8"));
    const rsDev = JSON.parse(readFileSync(join(HOMES.rs, "cloud-device.json"), "utf8"));
    check(
      "both servers PUT /api/devices/:id and update cloud-device.json",
      renameCalls.length === 2 && renameCalls.every((c) => c.name === "my-workstation") && tsDev.name === "my-workstation" && rsDev.name === "my-workstation",
      { renameCalls, tsDev: tsDev.name, rsDev: rsDev.name },
    );
  }

  renameMode = "error-500";
  await compare("device-name when cloud returns 500 -> 200 with cloud_synced=false and cloud_error", "/api/settings/device-name", "PUT", { device_name: "fallback-name" }, { expectStatus: 200 });
  renameMode = "ok";

  renameCalls.length = 0;
  await compare("blank device-name skips cloud sync", "/api/settings/device-name", "PUT", { device_name: "   " }, { expectStatus: 200 });
  check("blank device-name made zero cloud rename requests", renameCalls.length === 0, { renameCalls });

  await compare("cloud unlink cleanup", "/api/cloud/unlink", "POST", undefined, { expectStatus: 200 });

  // ── 3. Single shared access-password lockout across password change, db export, and account test-export ──
  // 3 wrong guesses on PUT /api/settings/auth/password -> 403 "Current password is wrong"
  for (let i = 0; i < 3; i++) {
    await compare(`shared lock guess ${i + 1} via auth/password`, "/api/settings/auth/password", "PUT", {
      current: `wrong-${i}`,
      password: "newpassword",
      confirm: "newpassword",
    }, { expectStatus: 403 });
  }
  // 4th wrong guess on POST /api/db/connections/export -> 403 "Wrong PPM password"
  await compare("shared lock guess 4 via db/connections/export", "/api/db/connections/export", "POST", {
    ppmPassword: "wrong-3",
  }, { expectStatus: 403 });
  // 5th wrong guess on POST /api/accounts/test-export -> 429 lockout!
  await compare("shared lock guess 5 via accounts/test-export triggers 429", "/api/accounts/test-export", "POST", {
    accountIds: ["a1"],
    includeRefreshToken: false,
    ppmPassword: "wrong-4",
  }, { expectStatus: 429 });
  // Now even the RIGHT password is locked with 429 on BOTH auth/password and db/connections/export
  await compareSides("locked: right password refused on auth/password", "/api/settings/auth/password", "PUT", {
    ts: { current: tokens.ts, password: "newpassword", confirm: "newpassword" },
    rs: { current: tokens.rs, password: "newpassword", confirm: "newpassword" },
  }, { expectStatus: 429 });
  await compareSides("locked: right password refused on db/connections/export", "/api/db/connections/export", "POST", {
    ts: { ppmPassword: tokens.ts },
    rs: { ppmPassword: tokens.rs },
  }, { expectStatus: 429 });
} finally {
  fakeCloud.stop(true);
}

finish("p15-net-gaps");
