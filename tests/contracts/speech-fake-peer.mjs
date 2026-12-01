// Synthetic HTTPS proxy + gated streaming upstream for p10-speech (huggingface.co + github.com).
// Zero real network access; stage gates controlled over localhost:18465.
import assert from "node:assert/strict";
import net from "node:net";
import http from "node:http";
import https from "node:https";
import { readFileSync } from "node:fs";

assert.equal(process.env.HOME, "/scratch/home");

const ALLOWED = new Set(["huggingface.co:443", "github.com:443"]);

const state = {
  hits: 0,
  activeDownloads: 0,
  stage: 1,
  totalBytes: 65536,
};

let waiters = [];
function notifyWaiters() {
  const keep = [];
  for (const w of waiters) {
    if (state.stage >= w.need) w.resolve();
    else keep.push(w);
  }
  waiters = keep;
}
function waitForStage(need) {
  if (state.stage >= need) return Promise.resolve();
  return new Promise((resolve) => waiters.push({ need, resolve }));
}

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (!ALLOWED.has(req.url)) {
    socket.destroy();
    return;
  }
  const upstream = net.connect(18463, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18464, "127.0.0.1");

const tlsServer = https.createServer(
  {
    key: readFileSync("/scratch/speech-peer.key"),
    cert: readFileSync("/scratch/speech-peer.pem"),
  },
  async (req, res) => {
    const pathname = (req.url || "/").split("?")[0];
    if (pathname === "/health") {
      res.writeHead(200, { "Content-Length": "2" });
      res.end("ok");
      return;
    }
    if (pathname.endsWith("/ggml-silero-v5.1.2.bin")) {
      state.hits++;
      state.activeDownloads++;
      const total = state.totalBytes;
      const c1 = Buffer.alloc(16384, 0x41);
      const c2 = Buffer.alloc(16384, 0x42);
      const restLen = Math.max(0, total - c1.length - c2.length);
      const c3 = Buffer.alloc(restLen, 0x43);
      res.writeHead(200, {
        "Content-Length": String(total),
        "Content-Type": "application/octet-stream",
      });
      res.flushHeaders();
      try {
        res.write(c1);
        await waitForStage(2);
        res.write(c2);
        await waitForStage(3);
        res.end(c3);
      } catch {
        res.destroy();
      } finally {
        state.activeDownloads = Math.max(0, state.activeDownloads - 1);
      }
      return;
    }
    res.writeHead(404, { "Content-Length": "9" });
    res.end("not found");
  },
);
tlsServer.listen(18463, "127.0.0.1");

Bun.serve({
  hostname: "127.0.0.1",
  port: 18465,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/state" && request.method === "GET") {
      return Response.json(state);
    }
    if (url.pathname === "/state" && request.method === "POST") {
      const patch = await request.json();
      if (patch.reset) {
        state.hits = 0;
        state.stage = 1;
        notifyWaiters();
      }
      if (typeof patch.totalBytes === "number") state.totalBytes = patch.totalBytes;
      if (typeof patch.stage === "number") {
        state.stage = patch.stage;
        notifyWaiters();
      }
      return Response.json(state);
    }
    return new Response("not found", { status: 404 });
  },
});
