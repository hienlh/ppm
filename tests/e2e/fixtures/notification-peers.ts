// Disposable ntfy and Telegram Bot API peers for the notification contract, one pair per server under test.
// They listen on ephemeral loopback ports inside the contract's private network namespace and write
// /scratch/peers.json = { <label>: { ntfy: <port>, telegram: <port> } } once every one is up.
// Each peer records what it was sent at GET /__requests, and Telegram takes updates at POST /__push.
const labels = ["rust", "ts"];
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

const peers: Record<string, unknown> = {};
for (const label of labels) peers[label] = { ntfy: ntfyPeer().port, telegram: telegramPeer().port };
await Bun.write("/scratch/peers.json.tmp", JSON.stringify(peers));
(await import("node:fs")).renameSync("/scratch/peers.json.tmp", "/scratch/peers.json");
setInterval(() => {}, 1 << 30);
