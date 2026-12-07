// The usage API Settings' refresh button reads (ppm/51), faked behind api.anthropic.com for both listeners.
// Tokens are `sk-ant-oat-p51-<side>-<kind>`: `alice` answers the 5-hour figure last set through /p51/set,
// `broken` a 500, `limited` a 429 with `retry-after: 120`. /p51/count says how often each token was asked.
import assert from "node:assert/strict";
assert.equal(process.env.HOME, "/scratch/home");
import net from "node:net";
import http from "node:http";
const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (req.url !== "api.anthropic.com:443") { socket.destroy(); return; }
  const upstream = net.connect(18443, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18444, "127.0.0.1");
const counts = {};
let five = 10;
Bun.serve({ hostname: "127.0.0.1", port: 18443, tls: { key: Bun.file("/scratch/peer.key"), cert: Bun.file("/scratch/peer.pem") }, async fetch(request) {
  const url = new URL(request.url);
  if (url.pathname === "/health") return new Response("ok");
  if (url.pathname === "/p51/count") return Response.json(counts);
  if (url.pathname === "/p51/set") { five = Number(url.searchParams.get("five")); return Response.json({ five }); }
  const token = (request.headers.get("authorization") ?? "").replace(/^Bearer /, "");
  const m = /^sk-ant-oat-p51-(ts|rs)-(alice|broken|limited)$/.exec(token);
  if (!m) return Response.json({ error: "invalid fixture token" }, { status: 401 });
  const [, side, kind] = m;
  if (url.pathname === "/api/oauth/profile") return Response.json({ account: { uuid: "p51-" + side + "-" + kind, email: kind + "@p51.invalid", display_name: kind }, organization: { name: "P51", uuid: "p51-org-" + kind } });
  if (url.pathname === "/api/oauth/usage") {
    counts[token] = (counts[token] ?? 0) + 1;
    if (kind === "broken") return Response.json({ error: "fixture outage" }, { status: 500 });
    if (kind === "limited") return Response.json({ error: "rate limited" }, { status: 429, headers: { "retry-after": "120" } });
    return Response.json({ five_hour: { utilization: five, resets_at: "2030-01-01T00:00:00Z" }, seven_day: { utilization: 6, resets_at: "2030-01-06T00:00:00Z" } });
  }
  return Response.json({ error: "unknown fixture route" }, { status: 404 });
} });
