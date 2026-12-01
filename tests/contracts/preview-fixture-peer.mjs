import assert from "node:assert/strict";
assert.equal(process.env.HOME, "/scratch/home");
import net from "node:net";
import http from "node:http";
import { appendFileSync, existsSync, readFileSync } from "node:fs";

const FAIL_HOSTS_FILE = "/scratch/fail-probe-hosts";

function shouldFailHost(host) {
  if (!existsSync(FAIL_HOSTS_FILE)) return false;
  const lines = readFileSync(FAIL_HOSTS_FILE, "utf8").split("\n").map((s) => s.trim()).filter(Boolean);
  return lines.includes(host);
}

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  const [host, portStr] = String(req.url ?? "").split(":");
  const allowed = portStr === "443" && (host === "github.com" || /^[a-z0-9-]+\.trycloudflare\.com$/i.test(host));
  if (!allowed || shouldFailHost(host)) {
    socket.destroy();
    return;
  }
  const upstream = net.connect(18445, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18446, "127.0.0.1");

Bun.serve({
  hostname: "127.0.0.1",
  port: 18445,
  tls: {
    key: Bun.file("/scratch/peer.key"),
    cert: Bun.file("/scratch/peer.pem"),
  },
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/health") return new Response("ok");
    if (/^\/cloudflare\/cloudflared\/releases\/latest\/download\/cloudflared-linux-(amd64|arm64)$/.test(url.pathname)) {
      appendFileSync("/scratch/cf-downloads.log", `${url.pathname}\n`);
      return new Response(Bun.file("/contracts/fake-cloudflared.sh"), {
        status: 200,
        headers: { "content-type": "application/octet-stream" },
      });
    }
    if (request.method === "HEAD") {
      appendFileSync("/scratch/cf-probes.log", `${request.headers.get("host")}\n`);
      return new Response(null, { status: 200 });
    }
    return new Response("not found", { status: 404 });
  },
});
