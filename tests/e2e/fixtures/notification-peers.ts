// Disposable ntfy and Telegram Bot API peers for the notification contract, one pair per server under test.
// They listen on ephemeral loopback ports inside the contract's private network namespace and write
// /scratch/peers.json = { <label>: { ntfy, telegram, push, fcm: <port> } } once every one is up.
// `push` is a Web Push service over HTTPS (the certificate the runner made, which both servers trust): it decrypts
// what it is sent with the subscription's key and verifies the VAPID token. `fcm` is Google's OAuth endpoint and
// FCM HTTP v1 in one, verifying the service account's RS256 assertion.
// Each peer records what it was sent at GET /__requests, and Telegram takes updates at POST /__push.
import { createECDH, createPublicKey, createDecipheriv, hkdfSync, verify as cryptoVerify } from "node:crypto";
const labels = ["rust", "ts"];
const b64u = (b: Buffer | Uint8Array) => Buffer.from(b).toString("base64url");
const good = "good-token";

function ntfyPeer() {
  const seen: unknown[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      const auth = req.headers.get("authorization");
      if (url.pathname === "/__requests") return Response.json(seen);
      if (url.pathname === "/v1/health") return Response.json({ healthy: true });
      if (url.pathname === "/v1/account") {
        if (auth && auth !== `Bearer ${good}`) return Response.json({ code: 40101, http: 401, error: "unauthorized" }, { status: 401 });
        return Response.json({});
      }
      if (url.pathname === "/" && req.method === "POST") {
        const body = await req.json();
        seen.push({ body, auth });
        if (body.topic === "locked") return Response.json({ code: 40301, http: 403, error: "forbidden" }, { status: 403 });
        return Response.json({ id: "fixture", event: "message" });
      }
      return new Response("not found", { status: 404 });
    },
  });
  return { port: server.port };
}

function telegramPeer() {
  const seen: unknown[] = [];
  const updates: any[] = [];
  const waiters: (() => void)[] = [];
  let nextId = 100;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 60,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/__requests") return Response.json(seen);
      if (url.pathname === "/__push" && req.method === "POST") {
        updates.push({ update_id: nextId++, message: await req.json() });
        for (const wake of waiters.splice(0)) wake();
        return Response.json({ ok: true });
      }
      const match = /^\/bot([^/]+)\/(\w+)$/.exec(url.pathname);
      if (!match || req.method !== "POST") return new Response("not found", { status: 404 });
      const [, token, method] = match;
      const body = await req.json();
      if (method === "getUpdates") {
        const offset = Number(body.offset) || 0;
        while (updates.length && updates[0].update_id < offset) updates.shift();
        if (!updates.length && body.timeout > 0) {
          await new Promise<void>((resolve) => {
            waiters.push(resolve);
            setTimeout(resolve, Math.min(body.timeout, 3) * 1000);
          });
        }
        seen.push({ method, offset: body.offset, timeout: body.timeout });
        return Response.json({ ok: true, result: updates.filter((u) => u.update_id >= offset) });
      }
      seen.push({ method, body });
      if (method === "getMe") {
        if (token.endsWith("bad")) return Response.json({ ok: false, error_code: 401, description: "Unauthorized" }, { status: 401 });
        return Response.json({ ok: true, result: { id: 1, is_bot: true, first_name: "Fixture", username: "fixture_bot" } });
      }
      if (method === "sendMessage") {
        if (String(body.chat_id) === "13") return Response.json({ ok: false, error_code: 403, description: "Forbidden: bot was blocked by the user" }, { status: 403 });
        return Response.json({ ok: true, result: { message_id: 1 } });
      }
      return Response.json({ ok: false, error_code: 404, description: "Not Found" }, { status: 404 });
    },
  });
  return { port: server.port };
}

/** A Web Push service. Each endpoint path names how it answers; `/__register` hands it the receiver's keys. */
function pushPeer() {
  const seen: any[] = [];
  const receivers: Record<string, { ecdh: ReturnType<typeof createECDH>; auth: Buffer }> = {};
  let vapid = "";
  const decrypt = (name: string, body: Buffer) => {
    const r = receivers[name];
    if (!r) throw Error("no receiver " + name);
    const salt = body.subarray(0, 16);
    const idLen = body[20];
    const sender = body.subarray(21, 21 + idLen);
    const sealed = body.subarray(21 + idLen);
    const receiverPublic = r.ecdh.getPublicKey();
    const secret = r.ecdh.computeSecret(sender);
    const ikm = Buffer.from(hkdfSync("sha256", secret, r.auth, Buffer.concat([Buffer.from("WebPush: info\0"), receiverPublic, sender]), 32));
    const key = Buffer.from(hkdfSync("sha256", ikm, salt, Buffer.from("Content-Encoding: aes128gcm\0"), 16));
    const nonce = Buffer.from(hkdfSync("sha256", ikm, salt, Buffer.from("Content-Encoding: nonce\0"), 12));
    const d = createDecipheriv("aes-128-gcm", key, nonce);
    d.setAuthTag(sealed.subarray(sealed.length - 16));
    const plain = Buffer.concat([d.update(sealed.subarray(0, sealed.length - 16)), d.final()]);
    return { record: body.readUInt32BE(16), header: idLen, plain, delimiter: plain[plain.length - 1] };
  };
  const checkVapid = (authorization: string | null) => {
    const m = /^vapid t=([\w-]+)\.([\w-]+)\.([\w-]+), k=([\w-]+)$/.exec(authorization ?? "");
    if (!m) return { vapid: "malformed" };
    const [, head, claims, sig, k] = m;
    if (k !== vapid) return { vapid: "wrong key" };
    const raw = Buffer.from(k, "base64url");
    const key = createPublicKey({ key: { kty: "EC", crv: "P-256", x: b64u(raw.subarray(1, 33)), y: b64u(raw.subarray(33)) }, format: "jwk" });
    const good = cryptoVerify("sha256", Buffer.from(head + "." + claims), { key, dsaEncoding: "ieee-p1363" }, Buffer.from(sig, "base64url"));
    const h = JSON.parse(Buffer.from(head, "base64url").toString());
    const c = JSON.parse(Buffer.from(claims, "base64url").toString());
    const lifetime = c.exp - Math.floor(Date.now() / 1000);
    return { vapid: good ? "valid" : "bad signature", header: h, claimKeys: Object.keys(c).sort(), aud: c.aud, sub: c.sub, lifetimeOk: lifetime > 12 * 3600 - 60 && lifetime <= 12 * 3600 };
  };
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    tls: { cert: Bun.file("/scratch/push-cert.pem"), key: Bun.file("/scratch/push-key.pem") },
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/__requests") return Response.json(seen);
      if (url.pathname === "/__vapid") { vapid = (await req.json()).publicKey; return Response.json({ ok: true }); }
      if (url.pathname === "/__register") {
        const { name, d, auth } = await req.json();
        const ecdh = createECDH("prime256v1");
        ecdh.setPrivateKey(Buffer.from(d, "base64url"));
        receivers[name] = { ecdh, auth: Buffer.from(auth, "base64url") };
        return Response.json({ ok: true });
      }
      const match = /^\/push\/(\w+)$/.exec(url.pathname);
      if (!match || req.method !== "POST") return new Response("not found", { status: 404 });
      const name = match[1];
      const body = Buffer.from(await req.arrayBuffer());
      const entry: any = {
        name,
        query: url.search,
        headers: { contentType: req.headers.get("content-type"), contentEncoding: req.headers.get("content-encoding"), ttl: req.headers.get("ttl"), urgency: req.headers.get("urgency") },
        ...checkVapid(req.headers.get("authorization")),
      };
      try {
        const d = decrypt(name.replace(/(gone|missing|busy|redirect|broken|brackets)$/, "") || name, body);
        entry.record = d.record;
        entry.keyIdLength = d.header;
        entry.delimiter = d.delimiter;
        entry.payload = JSON.parse(d.plain.subarray(0, d.plain.length - 1).toString());
      } catch (e) {
        entry.payload = "undecryptable: " + (e as Error).message;
      }
      seen.push(entry);
      if (name.endsWith("gone")) return new Response("", { status: 410 });
      if (name.endsWith("missing")) return new Response("", { status: 404 });
      if (name.endsWith("busy")) return new Response("slow down", { status: 429 });
      if (name.endsWith("broken")) return new Response("é".repeat(300), { status: 500 });
      if (name.endsWith("redirect")) return new Response("", { status: 302, headers: { Location: "/push/elsewhere" } });
      return new Response("", { status: 201 });
    },
  });
  return { port: server.port };
}

/** `data.ppm` as JSON when it is plain JSON (TypeScript's); null for an encrypted body or no `ppm` (ppm-rs's). */
function plainPpm(raw: unknown): unknown {
  if (typeof raw !== "string" || !raw.startsWith("{")) return null;
  try { return JSON.parse(raw); } catch { return null; }
}

/** Google's OAuth token endpoint and FCM HTTP v1, in one. A registration token's prefix says how FCM answers it. */
function fcmPeer() {
  const sends: any[] = [];
  const tokens: any[] = [];
  const valid = new Set<string>();
  let publicKey: any = null;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/__requests") return Response.json({ tokens, sends });
      if (url.pathname === "/__config") { publicKey = createPublicKey((await req.json()).publicKeyPem); return Response.json({ ok: true }); }
      if (url.pathname === "/__revoke") { valid.clear(); return Response.json({ ok: true }); }
      if (url.pathname === "/token" && req.method === "POST") {
        const form = new URLSearchParams(await req.text());
        const [head, claims, sig] = (form.get("assertion") ?? "..").split(".");
        const h = JSON.parse(Buffer.from(head, "base64url").toString() || "{}");
        const c = JSON.parse(Buffer.from(claims, "base64url").toString() || "{}");
        const good = !!publicKey && cryptoVerify("sha256", Buffer.from(head + "." + claims), publicKey, Buffer.from(sig, "base64url"));
        const entry = { grant: form.get("grant_type"), contentType: req.headers.get("content-type"), signature: good, header: h, claimKeys: Object.keys(c).sort(), iss: c.iss, scope: c.scope, aud: c.aud, lifetime: c.exp - c.iat, iatFresh: Math.abs(c.iat - Date.now() / 1000) < 120 };
        tokens.push(entry);
        if (!good || String(c.iss).includes("denied")) return Response.json({ error: "invalid_grant", error_description: "never shown" }, { status: 400 });
        const access = "tok-" + tokens.length;
        valid.add(access);
        return Response.json({ access_token: access, token_type: "Bearer", expires_in: String(c.iss).includes("short") ? 300 : 3600 });
      }
      const match = /^\/v1\/projects\/([^/]+)\/messages:send$/.exec(url.pathname);
      if (!match || req.method !== "POST") return new Response("not found", { status: 404 });
      const body = await req.json();
      const bearer = (req.headers.get("authorization") ?? "").replace(/^Bearer /, "");
      sends.push({ project: decodeURIComponent(match[1]), authorized: valid.has(bearer), contentType: req.headers.get("content-type"), token: body.message?.token, keys: Object.keys(body.message ?? {}).sort(), android: body.message?.android, data: body.message?.data && { keys: Object.keys(body.message.data), ppm: plainPpm(body.message.data.ppm), raw: body.message.data.ppm, ppmBytes: Buffer.byteLength(body.message.data.ppm ?? "") } });
      if (!valid.has(bearer)) return Response.json({ error: { code: 401, status: "UNAUTHENTICATED", message: "secret detail" } }, { status: 401 });
      const token: string = body.message.token;
      if (token.startsWith("gone")) return Response.json({ error: { code: 404, status: "NOT_FOUND", message: "x", details: [{ "@type": "t", errorCode: "UNREGISTERED" }] } }, { status: 404 });
      if (token.startsWith("badtoken")) return Response.json({ error: { code: 400, status: "INVALID_ARGUMENT", message: "The registration token is not a valid FCM registration token", details: [{ errorCode: "INVALID_ARGUMENT", fieldViolations: [{ field: "message.token" }] }] } }, { status: 400 });
      if (token.startsWith("badother")) return Response.json({ error: { code: 400, status: "INVALID_ARGUMENT", message: "Request contains an invalid argument", details: [{ fieldViolations: [{ field: "message.data" }] }] } }, { status: 400 });
      if (token.startsWith("down")) return Response.json({ error: { code: 503, status: "UNAVAILABLE", message: "x" } }, { status: 503 });
      if (token.startsWith("mixed")) return Response.json({ error: { code: 403, status: "lower_case" } }, { status: 403 });
      return Response.json({ name: "projects/p/messages/1" });
    },
  });
  return { port: server.port };
}

const peers: Record<string, unknown> = {};
for (const label of labels) peers[label] = { ntfy: ntfyPeer().port, telegram: telegramPeer().port, push: pushPeer().port, fcm: fcmPeer().port };
await Bun.write("/scratch/peers.json.tmp", JSON.stringify(peers));
(await import("node:fs")).renameSync("/scratch/peers.json.tmp", "/scratch/peers.json");
setInterval(() => {}, 1 << 30);
