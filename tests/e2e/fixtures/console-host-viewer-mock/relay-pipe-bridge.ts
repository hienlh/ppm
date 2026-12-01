/**
 * Plays PPM's relay for the viewer's end-to-end test against the real console host in developer
 * mode: serves the relay stand-in page at `/relay/` and carries `/ws/console-host-relay` to the
 * developer relay pipe, one WebSocket message per pipe record (`u32 BE length || frame`), bytes
 * untouched — the same contract PPM's own relay follows.
 *
 * Env: PORT (default 5490), RELAY_PAGE_DIR, PIPE (default the developer pipe).
 */
import { connect, type Socket } from "node:net";
import { existsSync, readFileSync } from "node:fs";
import { extname, join } from "node:path";

const PORT = Number(process.env.PORT ?? 5490);
const DIR = process.env.RELAY_PAGE_DIR!;
const PIPE = process.env.PIPE ?? "\\\\.\\pipe\\ppm-console-host-relay-dev";
const MAX_RECORD = 4 * 1024 * 1024;
const TYPES: Record<string, string> = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2" };

type Data = { pipe?: Socket; buf: Buffer };

Bun.serve<Data>({
  port: PORT,
  hostname: "127.0.0.1",
  fetch(req, server) {
    const url = new URL(req.url);
    if (url.pathname === "/ws/console-host-relay") {
      return server.upgrade(req, { data: { buf: Buffer.alloc(0) } }) ? undefined : new Response("upgrade failed", { status: 400 });
    }
    if (url.pathname.startsWith("/relay/")) {
      const rel = url.pathname.slice("/relay/".length) || "index.html";
      const p = join(DIR, rel);
      if (rel.includes("..") || !existsSync(p)) return new Response("not found", { status: 404 });
      return new Response(readFileSync(p), { headers: { "content-type": TYPES[extname(p)] ?? "application/octet-stream" } });
    }
    return new Response("not found", { status: 404 });
  },
  websocket: {
    open(ws) {
      const pipe = connect(PIPE);
      ws.data.pipe = pipe;
      pipe.on("data", (chunk: Buffer) => {
        let buf = Buffer.concat([ws.data.buf, chunk]);
        while (buf.length >= 4) {
          const len = buf.readUInt32BE(0);
          if (len === 0 || len > MAX_RECORD) { ws.close(); pipe.destroy(); return; }
          if (buf.length < 4 + len) break;
          ws.send(new Uint8Array(buf.subarray(4, 4 + len)));
          buf = buf.subarray(4 + len);
        }
        ws.data.buf = buf;
      });
      pipe.on("close", () => ws.close());
      pipe.on("error", (e) => { console.log(`pipe error: ${e.message}`); ws.close(); });
    },
    message(ws, msg) {
      if (typeof msg === "string") { ws.close(); return; }
      const frame = Buffer.from(msg);
      const head = Buffer.alloc(4);
      head.writeUInt32BE(frame.length);
      ws.data.pipe?.write(Buffer.concat([head, frame]));
    },
    close(ws) { ws.data.pipe?.destroy(); },
  },
});
console.log(`relay bridge on http://localhost:${PORT} -> ${PIPE}`);
