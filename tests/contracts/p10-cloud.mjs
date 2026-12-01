import { compare, call, check, finish, HOMES } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, existsSync, unlinkSync, statSync, mkdirSync, copyFileSync, chmodSync } from "node:fs";
import { join } from "node:path";

// Install fake cloudflared in both scratch homes for tunnel-driven heartbeat tests
for (const side of ["ts", "rs"]) {
  const binDir = join(HOMES[side], "bin");
  mkdirSync(binDir, { recursive: true });
  const dst = join(binDir, "cloudflared");
  copyFileSync("/contracts/fake-cloudflared.sh", dst);
  chmodSync(dst, 0o755);
}

// In-process loopback fake PPM Cloud API (isolated per-side via machine_id/device_id)
let mode = "ok"; // "ok" | "reg-500" | "alias-401"
let devSeq = 0;
const devices = new Map(); // device_id -> { id, secret_key, name, slug }
const heartbeats = [];
const deletedIds = [];
let requireRefreshedToken = false;

const fakeCloud = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  async fetch(req) {
    const u = new URL(req.url);
    const auth = req.headers.get("authorization") ?? "";

    if (req.method === "POST" && u.pathname === "/auth/refresh") {
      const body = await req.json();
      if (body.refresh_token === "valid-refresh") {
        return Response.json({
          ok: true,
          access_token: "refreshed-access-token",
          refresh_token: "valid-refresh-2",
          email: "dev@example.test",
        });
      }
      return new Response("invalid refresh", { status: 401 });
    }

    if (req.method === "POST" && u.pathname === "/api/devices") {
      if (mode === "reg-500") return new Response("upstream boom", { status: 500 });
      if (requireRefreshedToken && auth !== "Bearer refreshed-access-token") {
        return new Response("expired", { status: 401 });
      }
      const body = await req.json();
      // Deterministic per-name device id so TS and Rust compare identically
      const id = `dev-${body.name || "default"}`;
      const secret_key = `sec-${++devSeq}`;
      devices.set(id, { id, secret_key, name: body.name, slug: null });
      return Response.json({ id, secret_key });
    }

    const delMatch = u.pathname.match(/^\/api\/devices\/([^/]+)$/);
    if (req.method === "DELETE" && delMatch) {
      deletedIds.push(delMatch[1]);
      devices.delete(delMatch[1]);
      return Response.json({ ok: true });
    }

    const hbMatch = u.pathname.match(/^\/api\/devices\/([^/]+)\/heartbeat$/);
    if (req.method === "POST" && hbMatch) {
      const body = await req.json();
      heartbeats.push({ device_id: hbMatch[1], ...body });
      return Response.json({ ok: true });
    }

    const slugMatch = u.pathname.match(/^\/api\/devices\/([^/]+)\/slug$/);
    if (slugMatch) {
      const id = slugMatch[1];
      const dev = devices.get(id);
      if (req.method === "GET") {
        if (mode === "alias-401") return new Response("unauthorized", { status: 401 });
        if (!dev) return new Response("not found", { status: 404 });
        return Response.json({ slug: dev.slug });
      }
      if (req.method === "PATCH") {
        const body = await req.json();
        if (!dev) return Response.json({ error: "Device not found" }, { status: 404 });
        if (body.slug === "taken") return Response.json({ error: "Slug already taken" }, { status: 409 });
        dev.slug = body.slug ?? null;
        return Response.json({ slug: dev.slug });
      }
    }

    return new Response("not found", { status: 404 });
  },
});

const CLOUD_URL = `http://127.0.0.1:${fakeCloud.port}`;

try {
  // 1. Auth guard + wrong method 404
  await compare("unauthenticated /api/cloud/status", "/api/cloud/status", "GET", undefined, { login: false, expectStatus: 401 });
  await compare("POST /api/cloud/status -> 404", "/api/cloud/status", "POST", undefined, { expectStatus: 404 });
  await compare("DELETE /api/cloud/login-url -> 404", "/api/cloud/login-url", "DELETE", undefined, { expectStatus: 404 });

  // 2. Initial status & login-url
  await compare("initial status", "/api/cloud/status", "GET", undefined, { expectStatus: 200 });
  await compare("default login-url", "/api/cloud/login-url", "GET", undefined, { expectStatus: 200 });

  // 3. Login validation & save
  await compare("login missing email -> 400", "/api/cloud/login", "POST", { access_token: "tok" }, { expectStatus: 400 });
  await compare("login missing token -> 400", "/api/cloud/login", "POST", { email: "dev@example.test" }, { expectStatus: 400 });
  await compare("login with loopback cloud_url -> 200", "/api/cloud/login", "POST", {
    access_token: "tok-initial",
    email: "dev@example.test",
    cloud_url: CLOUD_URL,
  }, { expectStatus: 200 });

  check("cloud-auth.json saved with 0600 on both homes",
    existsSync(join(HOMES.ts, "cloud-auth.json"))
    && existsSync(join(HOMES.rs, "cloud-auth.json"))
    && (statSync(join(HOMES.ts, "cloud-auth.json")).mode & 0o777) === 0o600
    && (statSync(join(HOMES.rs, "cloud-auth.json")).mode & 0o777) === 0o600);

  await compare("status after login", "/api/cloud/status", "GET", undefined, { expectStatus: 200 });

  // 4. Alias before linking -> 400
  await compare("get alias before link -> 400", "/api/cloud/alias", "GET", undefined, { expectStatus: 400 });
  await compare("patch alias missing slug -> 400", "/api/cloud/alias", "PATCH", {}, { expectStatus: 400 });
  await compare("patch alias empty string -> 400", "/api/cloud/alias", "PATCH", { slug: "" }, { expectStatus: 400 });
  await compare("patch alias before link -> 400", "/api/cloud/alias", "PATCH", { slug: "my-box" }, { expectStatus: 400 });

  // 5. Link error & 401 auto-refresh
  mode = "reg-500";
  await compare("link upstream 500 -> 500", "/api/cloud/link", "POST", { name: "fail-box" }, { expectStatus: 500 });
  mode = "ok";

  // Inject refresh_token into cloud-auth.json on both homes and require refresh on fakeCloud
  for (const side of ["ts", "rs"]) {
    const p = join(HOMES[side], "cloud-auth.json");
    const cur = JSON.parse(readFileSync(p, "utf8"));
    cur.access_token = "expired-token";
    cur.refresh_token = "valid-refresh";
    writeFileSync(p, JSON.stringify(cur));
  }
  requireRefreshedToken = true;
  await compare("link refreshes expired 401 token -> 200", "/api/cloud/link", "POST", { name: "dev-box" }, { expectStatus: 200 });
  requireRefreshedToken = false;
  check("cloud-auth.json updated with refreshed token on both",
    JSON.parse(readFileSync(join(HOMES.ts, "cloud-auth.json"), "utf8")).access_token === "refreshed-access-token"
    && JSON.parse(readFileSync(join(HOMES.rs, "cloud-auth.json"), "utf8")).access_token === "refreshed-access-token");

  check("cloud-device.json saved with 0600 and machine-id persisted on both",
    existsSync(join(HOMES.ts, "cloud-device.json"))
    && existsSync(join(HOMES.rs, "cloud-device.json"))
    && (statSync(join(HOMES.rs, "cloud-device.json")).mode & 0o777) === 0o600
    && existsSync(join(HOMES.ts, "machine-id"))
    && existsSync(join(HOMES.rs, "machine-id")));

  await compare("status after link", "/api/cloud/status", "GET", undefined, { expectStatus: 200 });

  // 6. Alias get / set / conflict / 401 / clear
  await compare("get alias initial null -> 200", "/api/cloud/alias", "GET", undefined, { expectStatus: 200 });
  await compare("patch alias taken -> 400", "/api/cloud/alias", "PATCH", { slug: "taken" }, { expectStatus: 400 });
  await compare("patch alias set -> 200", "/api/cloud/alias", "PATCH", { slug: "my-box" }, { expectStatus: 200 });
  await compare("get alias after set -> 200", "/api/cloud/alias", "GET", undefined, { expectStatus: 200 });
  mode = "alias-401";
  await compare("get alias 401 -> 400 Session expired", "/api/cloud/alias", "GET", undefined, { expectStatus: 400 });
  mode = "ok";
  await compare("patch alias null removes slug -> 200", "/api/cloud/alias", "PATCH", { slug: null }, { expectStatus: 200 });
  await compare("get alias after remove -> 200", "/api/cloud/alias", "GET", undefined, { expectStatus: 200 });

  // 6b. Tunnel-driven heartbeat for already-linked device:
  // Link was done while tunnel was down (synced=false). Starting a fake quick tunnel must trigger
  // heartbeat with URL #1 on both servers; stopping + restarting must report ONLY URL #2 afterward.
  heartbeats.length = 0;
  const [st1Ts, st1Rs] = await compare("start quick tunnel #1 while already linked", "/api/tunnel/start", "POST", undefined, { expectStatus: 200 });
  const url1 = st1Ts.body?.data?.url;
  let hb1Ok = false;
  for (let i = 0; i < 40; i++) {
    if (heartbeats.filter((h) => h.tunnel_url === url1 && h.device_id === "dev-dev-box").length >= 2) {
      hb1Ok = true;
      break;
    }
    await Bun.sleep(50);
  }
  check("starting tunnel for already-linked device triggers heartbeat with URL #1 on both servers",
    hb1Ok && url1 === st1Rs.body?.data?.url,
    { url1, heartbeats: [...heartbeats] });

  await compare("stop quick tunnel #1", "/api/tunnel/stop", "POST", undefined, { expectStatus: 200 });
  heartbeats.length = 0;

  const [st2Ts, st2Rs] = await compare("restart quick tunnel #2", "/api/tunnel/start", "POST", undefined, { expectStatus: 200 });
  const url2 = st2Ts.body?.data?.url;
  let hb2Ok = false;
  for (let i = 0; i < 40; i++) {
    if (heartbeats.filter((h) => h.tunnel_url === url2 && h.device_id === "dev-dev-box").length >= 2) {
      hb2Ok = true;
      break;
    }
    await Bun.sleep(50);
  }
  await Bun.sleep(150);
  check("restarting tunnel reports only URL #2 (never stale URL #1) on both servers",
    hb2Ok && url2 !== url1 && url2 === st2Rs.body?.data?.url
    && heartbeats.every((h) => h.tunnel_url === url2),
    { url1, url2, heartbeats: [...heartbeats] });

  await compare("stop quick tunnel #2", "/api/tunnel/stop", "POST", undefined, { expectStatus: 200 });

  // 7. Link with active tunnel triggers immediate heartbeat with degraded tunnel health
  for (const side of ["ts", "rs"]) {
    writeFileSync(join(HOMES[side], "status.json"), JSON.stringify({
      shareUrl: "https://ppm.example.test",
      tunnelMode: "named",
      tunnelWarning: "probe failed",
    }));
  }
  heartbeats.length = 0;
  await compare("link with active tunnel -> synced=true", "/api/cloud/link", "POST", { name: "synced-box" }, { expectStatus: 200 });
  let bothHeartbeats = false;
  for (let i = 0; i < 40; i++) {
    if (heartbeats.length >= 2) { bothHeartbeats = true; break; }
    await Bun.sleep(50);
  }
  check("both servers send degraded heartbeat with tunnel_mode and tunnel_warning",
    bothHeartbeats
    && heartbeats.every((h) => h.device_id === "dev-synced-box"
      && h.tunnel_url === "https://ppm.example.test"
      && h.status === "degraded"
      && h.tunnel_mode === "named"
      && h.tunnel_warning === "probe failed"
      && h.name === "synced-box"
      && typeof h.secret_key === "string" && h.secret_key.length > 0),
    heartbeats);

  await compare("status shows active tunnel", "/api/cloud/status", "GET", undefined, { expectStatus: 200 });

  // 8. Unlink deletes remote & local device, idempotent when already unlinked
  deletedIds.length = 0;
  await compare("unlink device -> 200", "/api/cloud/unlink", "POST", undefined, { expectStatus: 200 });
  check("cloud-device.json removed on both and DELETE sent",
    !existsSync(join(HOMES.ts, "cloud-device.json"))
    && !existsSync(join(HOMES.rs, "cloud-device.json"))
    && deletedIds.filter((id) => id === "dev-synced-box").length === 2,
    deletedIds);
  await compare("unlink again when unlinked -> 200", "/api/cloud/unlink", "POST", undefined, { expectStatus: 200 });
  await compare("status after unlink", "/api/cloud/status", "GET", undefined, { expectStatus: 200 });

  // 9. Logout removes auth & blocks link
  await compare("logout -> 200", "/api/cloud/logout", "POST", undefined, { expectStatus: 200 });
  check("cloud-auth.json removed on both",
    !existsSync(join(HOMES.ts, "cloud-auth.json")) && !existsSync(join(HOMES.rs, "cloud-auth.json")));
  await compare("link when logged out -> 500", "/api/cloud/link", "POST", { name: "x" }, { expectStatus: 500 });
  await compare("status after logout", "/api/cloud/status", "GET", undefined, { expectStatus: 200 });
} finally {
  fakeCloud.stop(true);
  for (const side of ["ts", "rs"]) {
    for (const f of ["cloud-auth.json", "cloud-device.json", "machine-id", "status.json"]) {
      try { unlinkSync(join(HOMES[side], f)); } catch {}
    }
  }
}

finish("p10-cloud");
