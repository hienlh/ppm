// Synthetic HTTPS proxy + upstream for p10-settings (registry.npmjs.org for POST /api/settings/design/skill).
import assert from "node:assert/strict";
import net from "node:net";
import http from "node:http";
import https from "node:https";
import { readFileSync } from "node:fs";

assert.equal(process.env.HOME, "/scratch/home");

const ALLOWED = new Set(["registry.npmjs.org:443"]);

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (!ALLOWED.has(req.url)) {
    socket.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    return;
  }
  const upstream = net.connect(18473, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18474, "127.0.0.1");

const tlsServer = https.createServer(
  {
    key: readFileSync("/scratch/settings-peer.key"),
    cert: readFileSync("/scratch/settings-peer.pem"),
  },
  (req, res) => {
    const pathname = (req.url || "/").split("?")[0];
    if (pathname === "/health") {
      res.writeHead(200, { "Content-Length": "2" });
      res.end("ok");
      return;
    }
    if (pathname.endsWith("/ui-ux-pro-max-cli-2.15.0.tgz")) {
      const payload = Buffer.from("synthetic-tarball-bytes-for-checksum-gate");
      res.writeHead(200, {
        "Content-Length": String(payload.length),
        "Content-Type": "application/octet-stream",
      });
      res.end(payload);
      return;
    }
    res.writeHead(404, { "Content-Length": "9" });
    res.end("not found");
  },
);
tlsServer.listen(18473, "127.0.0.1");
