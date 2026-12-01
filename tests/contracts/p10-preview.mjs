import { compare, call, check, finish, HOMES } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, existsSync, unlinkSync } from "node:fs";
import { join } from "node:path";
import { brotliCompressSync } from "node:zlib";

const setMode = (mode) => {
  for (const side of ["ts", "rs"]) {
    const p = join(HOMES[side], "fake-cf-mode");
    if (mode == null) { try { unlinkSync(p); } catch {} }
    else writeFileSync(p, mode);
  }
};

const setFailProbeHosts = (hosts) => {
  const p = "/scratch/fail-probe-hosts";
  if (!hosts || hosts.length === 0) { try { unlinkSync(p); } catch {} }
  else writeFileSync(p, hosts.join("\n") + "\n");
};

const readLaunches = (side) => {
  const p = join(HOMES[side], "fake-cf-launches.log");
  if (!existsSync(p)) return [];
  return readFileSync(p, "utf8").trim().split("\n").filter(Boolean).map((line) => {
    const [url, originUrl, pid] = line.split("\t");
    return { url, originUrl, pid: Number(pid) };
  });
};

const normList = (r) => {
  if (Array.isArray(r.body?.data)) {
    for (const item of r.body.data) {
      if (typeof item.startedAt === "number" && item.startedAt > 1_700_000_000_000) item.startedAt = "TS";
    }
  }
  return r;
};

// Local loopback dev server for verifying HTTP proxy, large uploads (>64 MiB), SSE streaming, Brotli HTML, and WebSocket HMR echo.
const brotliHtml = brotliCompressSync(Buffer.from("<html><head><title>Brotli</title></head><body><!--BROTLI-PREVIEW-OK--></body></html>"));
let sseRelease = [];
const devServer = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(req, server) {
    const u = new URL(req.url);
    if (u.pathname === "/br") {
      return new Response(brotliHtml, {
        headers: {
          "content-type": "text/html; charset=utf-8",
          "content-encoding": "br",
        },
      });
    }
    if (u.pathname === "/ws") {
      const proto = req.headers.get("sec-websocket-protocol")?.split(",")[0]?.trim();
      const ok = server.upgrade(req, {
        headers: proto ? { "Sec-WebSocket-Protocol": proto } : undefined,
        data: { proto: proto ?? "" },
      });
      return ok ? undefined : new Response("upgrade failed", { status: 400 });
    }
    if (u.pathname === "/redirect") {
      return new Response(null, {
        status: 302,
        headers: { location: `http://localhost:${devServer.port}/dest?ok=1` },
      });
    }
    if (u.pathname === "/upload" && req.method === "POST") {
      return (async () => {
        const reader = req.body.getReader();
        const hasher = new Bun.CryptoHasher("sha256");
        let total = 0;
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          total += value.byteLength;
          hasher.update(value);
        }
        return Response.json({ total, sha256: hasher.digest("hex") });
      })();
    }
    if (u.pathname === "/sse") {
      let ctrl;
      const stream = new ReadableStream({
        start(c) {
          ctrl = c;
          c.enqueue(new TextEncoder().encode("event: tick\ndata: first-event\n\n"));
        },
      });
      sseRelease.push(() => { try { ctrl.close(); } catch {} });
      return new Response(stream, {
        headers: {
          "content-type": "text/event-stream",
          "cache-control": "no-cache",
        },
      });
    }
    return new Response(JSON.stringify({
      host: req.headers.get("host"),
      origin: req.headers.get("origin"),
      referer: req.headers.get("referer"),
      path: u.pathname + u.search,
    }), {
      headers: { "content-type": "application/json" },
    });
  },
  websocket: {
    message(ws, msg) {
      if (typeof msg === "string") ws.send(`echo:${msg}`);
      else ws.send(msg);
    },
    close() {},
  },
});

let ephemeralServer = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch() { return new Response("ephemeral"); },
});

// Close-delimited >50 MiB HTML server ending in a unique marker.
const largePad = Buffer.alloc(256 * 1024, 0x62); // 256 KiB of 'b'
const LARGE_CHUNKS = 208; // 52 MiB > 50 MiB
const largeHtmlServer = Bun.listen({
  hostname: "127.0.0.1",
  port: 0,
  socket: {
    open(socket) { socket.data = { started: false, sent: 0, buf: null, offset: 0 }; },
    data(socket) {
      if (socket.data.started) return;
      socket.data.started = true;
      const head = Buffer.from("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n<html><head><title>Big</title></head><body>");
      const tail = Buffer.from("<!--PREVIEW-52MIB-END--></body></html>");
      socket.data.flush = () => {
        while (true) {
          if (!socket.data.buf) {
            if (socket.data.sent === 0) { socket.data.buf = head; socket.data.offset = 0; socket.data.sent = 1; }
            else if (socket.data.sent <= LARGE_CHUNKS) { socket.data.buf = largePad; socket.data.offset = 0; socket.data.sent++; }
            else if (socket.data.sent === LARGE_CHUNKS + 1) { socket.data.buf = tail; socket.data.offset = 0; socket.data.sent++; }
            else { socket.end(); return; }
          }
          const slice = socket.data.buf.subarray(socket.data.offset);
          const n = socket.write(slice);
          if (n < slice.length) { socket.data.offset += n; return; }
          socket.data.buf = null;
        }
      };
      socket.data.flush();
    },
    drain(socket) { socket.data?.flush?.(); },
    error() {},
    close() {},
  },
});
const largeHtmlPort = largeHtmlServer.port;

// Scratch upstream for (a) truncated Content-Length iframe HTML, (b) long-lived iframe HTML cancel-close check,
// and (c) delayed normal + instrumented iframe responses to a raw TCP client that half-closes with shutdown(SHUT_WR).
let cancelUpstreamClosed = 0;
const streamEdgeServer = Bun.listen({
  hostname: "127.0.0.1",
  port: 0,
  socket: {
    open(socket) { socket.data = { handled: false, kind: null, timer: null }; },
    data(socket, chunk) {
      if (socket.data.handled) return;
      const reqText = new TextDecoder().decode(chunk);
      socket.data.handled = true;
      if (reqText.startsWith("GET /truncated")) {
        socket.data.kind = "truncated";
        socket.write("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 10000\r\nConnection: close\r\n\r\n<html><head></head><body>partial");
        socket.end();
      } else if (reqText.startsWith("GET /hold")) {
        socket.data.kind = "hold";
        socket.write("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n1e\r\n<html><head></head><body>open\n\r\n");
        socket.data.timer = setInterval(() => {
          try { socket.write("8\r\n<!--.-->\r\n"); } catch {}
        }, 80);
      } else if (reqText.startsWith("GET /delayed-text")) {
        socket.data.timer = setTimeout(() => {
          try {
            socket.write("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 17\r\nConnection: close\r\n\r\ndelayed-plain-ok\n");
            socket.end();
          } catch {}
        }, 150);
      } else if (reqText.startsWith("GET /delayed-html")) {
        const body = "<html><head><title>D</title></head><body>delay-ok</body></html>";
        socket.data.timer = setTimeout(() => {
          try {
            socket.write(`HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: ${body.length}\r\nConnection: close\r\n\r\n${body}`);
            socket.end();
          } catch {}
        }, 150);
      } else {
        socket.write("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        socket.end();
      }
    },
    close(socket) {
      if (socket.data?.timer) { clearInterval(socket.data.timer); clearTimeout(socket.data.timer); }
      if (socket.data?.kind === "hold") cancelUpstreamClosed++;
    },
    error(socket) {
      if (socket.data?.timer) { clearInterval(socket.data.timer); clearTimeout(socket.data.timer); }
    },
  },
});
const streamEdgePort = streamEdgeServer.port;

try {
  // 1. Auth guard
  await compare("unauthenticated list", "/api/preview/tunnels", "GET", undefined, { login: false, expectStatus: 401 });

  // 2. Empty list
  await compare("initial list", "/api/preview/tunnels", "GET", undefined, { expectStatus: 200 });

  // 3. Invalid ports
  await compare("missing port", "/api/preview/tunnel", "POST", {}, { expectStatus: 400 });
  await compare("malformed json", "/api/preview/tunnel", "POST", { raw: "{bad", type: "application/json" }, { expectStatus: 400 });
  await compare("port zero", "/api/preview/tunnel", "POST", { port: 0 }, { expectStatus: 400 });
  await compare("negative port", "/api/preview/tunnel", "POST", { port: -5 }, { expectStatus: 400 });
  await compare("port too high", "/api/preview/tunnel", "POST", { port: 65536 }, { expectStatus: 400 });

  // 4. Delete missing / non-numeric
  await compare("delete non-numeric", "/api/preview/tunnel/notaport", "DELETE", undefined, { expectStatus: 404 });
  await compare("delete unknown port", "/api/preview/tunnel/41001", "DELETE", undefined, { expectStatus: 404 });

  // 5. Fresh install: neither scratch home has bin/cloudflared yet; both must download it on demand from fake upstream!
  check("no preinstalled cloudflared on ts", !existsSync(join(HOMES.ts, "bin", "cloudflared")));
  check("no preinstalled cloudflared on rs", !existsSync(join(HOMES.rs, "bin", "cloudflared")));

  // Also test long multibyte UTF-8 stderr diagnostics on this first spawn!
  setMode("multibyte-stderr");
  await compare("fresh-install download + multibyte stderr", "/api/preview/tunnel", "POST", { port: devServer.port }, { expectStatus: 200 });
  setMode(null);

  check("cloudflared downloaded on ts", existsSync(join(HOMES.ts, "bin", "cloudflared")));
  check("cloudflared downloaded on rs", existsSync(join(HOMES.rs, "bin", "cloudflared")));
  const downloads = existsSync("/scratch/cf-downloads.log")
    ? readFileSync("/scratch/cf-downloads.log", "utf8").trim().split("\n").filter(Boolean)
    : [];
  check("both servers downloaded cloudflared from fake upstream", downloads.length === 2, downloads);

  // 6. Reuse running tunnel (must not spawn a second cloudflared)
  await compare("reuse tunnel", "/api/preview/tunnel", "POST", { port: devServer.port }, { expectStatus: 200 });
  check("single launch on ts", readLaunches("ts").length === 1, readLaunches("ts"));
  check("single launch on rs", readLaunches("rs").length === 1, readLaunches("rs"));
  check("quick config exists on ts", existsSync(join(HOMES.ts, "cloudflared-quick.yml")));
  check("quick config exists on rs", existsSync(join(HOMES.rs, "cloudflared-quick.yml")));

  // 7. List shows the running tunnel
  await compare("list 1 tunnel", "/api/preview/tunnels", "GET", undefined, { normalize: normList, expectStatus: 200 });

  // 8. Verify forward hop: 421, HTTP rewrite, Location rewrite, >64 MiB POST upload, SSE streaming, WebSocket echo!
  const tsHop = readLaunches("ts")[0].originUrl;
  const rsHop = readLaunches("rs")[0].originUrl;
  const pubHost = "preview-tunnel-1.trycloudflare.com";

  // 8a. 421 on wrong host
  {
    const [a421, b421] = await Promise.all([
      fetch(`${tsHop}/echo`, { headers: { host: "evil.example" } }),
      fetch(`${rsHop}/echo`, { headers: { host: "evil.example" } }),
    ]);
    check("hop 421 on wrong host", a421.status === 421 && b421.status === 421, { ts: a421.status, rs: b421.status });
  }

  // 8b. HTTP Host/Origin/Referer + Location rewrite
  {
    const [aOk, bOk] = await Promise.all([
      fetch(`${tsHop}/echo?a=1`, {
        headers: { host: pubHost, origin: `https://${pubHost}`, referer: `https://${pubHost}/page` },
      }),
      fetch(`${rsHop}/echo?a=1`, {
        headers: { host: pubHost, origin: `https://${pubHost}`, referer: `https://${pubHost}/page` },
      }),
    ]);
    const [ja, jb] = [await aOk.json(), await bOk.json()];
    check("hop proxies and rewrites Host/Origin/Referer",
      aOk.status === 200 && bOk.status === 200 && JSON.stringify(ja) === JSON.stringify(jb)
      && ja.host === `localhost:${devServer.port}` && ja.origin === `http://localhost:${devServer.port}`
      && ja.referer === `http://localhost:${devServer.port}/page`,
      { ts: ja, rs: jb });

    const [aRedir, bRedir] = await Promise.all([
      fetch(`${tsHop}/redirect`, { headers: { host: pubHost }, redirect: "manual" }),
      fetch(`${rsHop}/redirect`, { headers: { host: pubHost }, redirect: "manual" }),
    ]);
    check("hop rewrites localhost Location",
      aRedir.status === 302 && bRedir.status === 302
      && aRedir.headers.get("location") === "/dest?ok=1" && bRedir.headers.get("location") === "/dest?ok=1",
      { ts: aRedir.headers.get("location"), rs: bRedir.headers.get("location") });
  }

  // 8c. >64 MiB POST upload streamed without truncation or silent empty body
  {
    const uploadSize = 66 * 1024 * 1024; // 66 MiB > 64 MiB
    const chunk = new Uint8Array(1024 * 1024);
    chunk.fill(0x5a);
    const makeStream = () => {
      let sent = 0;
      return new ReadableStream({
        pull(controller) {
          if (sent >= uploadSize) { controller.close(); return; }
          sent += chunk.byteLength;
          controller.enqueue(chunk);
        },
      });
    };
    const [upTs, upRs] = await Promise.all([
      fetch(`${tsHop}/upload`, { method: "POST", headers: { host: pubHost, "content-length": String(uploadSize) }, body: makeStream() }).then((r) => r.json()),
      fetch(`${rsHop}/upload`, { method: "POST", headers: { host: pubHost, "content-length": String(uploadSize) }, body: makeStream() }).then((r) => r.json()),
    ]);
    check("hop forwards >64 MiB POST without truncation",
      upTs.total === uploadSize && upRs.total === uploadSize && upTs.sha256 === upRs.sha256,
      { ts: upTs, rs: upRs });
  }

  // 8d. SSE first event arrives BEFORE upstream closes
  {
    const readFirstEvent = async (hopUrl) => {
      const ac = new AbortController();
      const res = await fetch(`${hopUrl}/sse`, { headers: { host: pubHost }, signal: ac.signal });
      const reader = res.body.getReader();
      const dec = new TextDecoder();
      const { value } = await Promise.race([
        reader.read(),
        Bun.sleep(2000).then(() => { throw new Error("SSE first event timed out"); }),
      ]);
      const text = dec.decode(value);
      ac.abort();
      return { status: res.status, text };
    };
    const [sseTs, sseRs] = await Promise.all([readFirstEvent(tsHop), readFirstEvent(rsHop)]);
    check("hop streams SSE first event before upstream closes",
      sseTs.status === 200 && sseRs.status === 200
      && sseTs.text.includes("data: first-event") && sseRs.text.includes("data: first-event"),
      { ts: sseTs, rs: sseRs });
    for (const release of sseRelease) release();
    sseRelease = [];
  }

  // 8e. WebSocket upgrade through the hop: subprotocol, text frame, binary frame, clean close
  {
    const runWsEcho = (hopUrl) => new Promise((resolve, reject) => {
      const wsUrl = hopUrl.replace(/^http:/, "ws:") + "/ws";
      const ws = new WebSocket(wsUrl, {
        headers: { host: pubHost, origin: `https://${pubHost}` },
        protocols: ["vite-hmr"],
      });
      ws.binaryType = "arraybuffer";
      const timer = setTimeout(() => { ws.close(); reject(new Error("ws timeout")); }, 5000);
      const received = [];
      let negotiated = "";
      ws.addEventListener("open", () => {
        negotiated = ws.protocol;
        ws.send("hello-hmr");
        ws.send(new Uint8Array([1, 2, 3, 4]));
      });
      ws.addEventListener("message", (ev) => {
        if (typeof ev.data === "string") received.push({ kind: "text", v: ev.data });
        else received.push({ kind: "bin", v: Array.from(new Uint8Array(ev.data)) });
        if (received.length === 2) ws.close(1000, "done");
      });
      ws.addEventListener("close", (ev) => {
        clearTimeout(timer);
        resolve({ protocol: negotiated, received, code: ev.code });
      });
      ws.addEventListener("error", () => { clearTimeout(timer); reject(new Error("ws error")); });
    });
    const [wsTs, wsRs] = await Promise.all([runWsEcho(tsHop), runWsEcho(rsHop)]);
    check("hop bridges WebSocket subprotocol, text/binary frames, and close",
      wsTs.protocol === "vite-hmr" && wsRs.protocol === "vite-hmr"
      && JSON.stringify(wsTs.received) === JSON.stringify(wsRs.received)
      && wsTs.received[0]?.v === "echo:hello-hmr"
      && JSON.stringify(wsTs.received[1]?.v) === "[1,2,3,4]"
      && wsTs.code === 1000 && wsRs.code === 1000,
      { ts: wsTs, rs: wsRs });
  }

  // 8f. Iframe document instrumentation: Brotli HTML + close-delimited >50 MiB HTML ending in unique marker
  await compare("register framer for iframe checks", "/api/tunnels/frame-ancestors", "POST", { origin: "https://ppm.preview.test" }, { expectStatus: 200 });
  {
    const [aBr, bBr] = await Promise.all([
      fetch(`${tsHop}/br`, { headers: { host: pubHost, accept: "text/html", "sec-fetch-dest": "iframe" } }),
      fetch(`${rsHop}/br`, { headers: { host: pubHost, accept: "text/html", "sec-fetch-dest": "iframe" } }),
    ]);
    const [tBrA, tBrB] = [await aBr.text(), await bBr.text()];
    check("hop preserves readable Brotli HTML with marker",
      aBr.status === 200 && bBr.status === 200
      && tBrA.includes("<!--BROTLI-PREVIEW-OK-->") && tBrB.includes("<!--BROTLI-PREVIEW-OK-->")
      && tBrA.includes("/__ppm_preview_navigation__.js") && tBrB.includes("/__ppm_preview_navigation__.js"),
      { ts: tBrA.slice(0, 180), rs: tBrB.slice(0, 180) });
  }
  await compare("start tunnel for 52 MiB close-delimited HTML", "/api/preview/tunnel", "POST", { port: largeHtmlPort }, { expectStatus: 200 });
  {
    const tsBig = readLaunches("ts").at(-1);
    const rsBig = readLaunches("rs").at(-1);
    const bigHost = new URL(tsBig.url).host;
    const readStream = async (side, hopUrl, timeoutMs) => {
      try {
        const res = await fetch(`${hopUrl}/`, { headers: { host: bigHost, accept: "text/html", "sec-fetch-dest": "iframe" }, signal: AbortSignal.timeout(timeoutMs) });
        const reader = res.body.getReader();
        const dec = new TextDecoder();
        let total = 0;
        let head = "";
        let tail = "";
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          total += value.byteLength;
          const chunk = dec.decode(value, { stream: true });
          if (head.length < 300) head += chunk.slice(0, 300 - head.length);
          tail = (tail + chunk).slice(-200);
        }
        return { ok: true, status: res.status, total, head, tail };
      } catch (e) {
        return { ok: false, error: e?.name ?? String(e) };
      }
    };
    const bigTs = await readStream("ts", tsBig.originUrl, 1500);
    const bigRs = await readStream("rs", rsBig.originUrl, 10000);
    // Documented deviation: Bun 1.3.11's HTMLRewriter.transform(new Response(res.body)) stalls on streamed/close-delimited HTML
    // in TS forward-hop.ts:209-212, while Rust streams the full 52 MiB close-delimited document with nav script and trailing marker intact.
    check("ts reference stalls on streamed 52 MiB close-delimited iframe HTML (documented Bun HTMLRewriter bug)",
      !bigTs.ok && bigTs.error === "TimeoutError",
      bigTs);
    check("rust streams close-delimited >50 MiB iframe HTML with nav script and trailing marker intact",
      bigRs.ok && bigRs.status === 200 && bigRs.total > 52 * 1024 * 1024
      && bigRs.head.includes("/__ppm_preview_navigation__.js")
      && bigRs.tail.includes("<!--PREVIEW-52MIB-END-->"),
      { ok: bigRs.ok, status: bigRs.status, total: bigRs.total, tail: bigRs.tail?.slice(-60) });
    await compare("stop 52 MiB HTML tunnel", `/api/preview/tunnel/${largeHtmlPort}`, "DELETE", undefined, { expectStatus: 200 });
  }

  // 8g. Truncated Content-Length iframe HTML must NEVER report clean completion; client cancel must close long-lived upstream!
  await compare("start tunnel for stream-edge server", "/api/preview/tunnel", "POST", { port: streamEdgePort }, { expectStatus: 200 });
  {
    const tsEdge = readLaunches("ts").at(-1);
    const rsEdge = readLaunches("rs").at(-1);
    const edgeHost = new URL(tsEdge.url).host;

    // Raw TCP probe + fetch probe for truncated Content-Length iframe HTML.
    // Captures exact status/framing on both peers and distinguishes an explicit 502 gateway error or
    // incomplete framing (no terminal chunk / short Content-Length) from an incorrectly successful partial 200.
    const rawTruncatedProbe = async (hopUrl) => {
      const port = Number(new URL(hopUrl).port);
      const reqBytes = `GET /truncated HTTP/1.1\r\nHost: ${edgeHost}\r\nAccept: text/html\r\nSec-Fetch-Dest: iframe\r\nConnection: close\r\n\r\n`;
      const py = `
import socket, sys, json
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=3.0)
s.sendall(sys.argv[2].encode("latin1"))
chunks = []
err = None
try:
    while True:
        d = s.recv(65536)
        if not d:
            break
        chunks.append(d)
except Exception as e:
    err = type(e).__name__
raw = b"".join(chunks)
sep = raw.find(b"\\r\\n\\r\\n")
if sep == -1:
    print(json.dumps({"status": None, "transferEncoding": None, "contentLength": None, "bodyBytes": 0, "hasTerminalChunk": False, "error": err}))
else:
    head = raw[:sep].decode("latin1", errors="replace").split("\\r\\n")
    body = raw[sep+4:]
    status = int(head[0].split(" ")[1]) if len(head[0].split(" ")) >= 2 and head[0].split(" ")[1].isdigit() else None
    hdrs = {}
    for line in head[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            hdrs[k.strip().lower()] = v.strip().lower()
    te = hdrs.get("transfer-encoding")
    cl = int(hdrs["content-length"]) if hdrs.get("content-length", "").isdigit() else None
    has_term = (body == b"0\\r\\n\\r\\n") or body.endswith(b"\\r\\n0\\r\\n\\r\\n")
    print(json.dumps({"status": status, "transferEncoding": te, "contentLength": cl, "bodyBytes": len(body), "hasTerminalChunk": has_term, "error": err}))
`;
      const proc = Bun.spawn(["python3", "-c", py, String(port), reqBytes], { stdout: "pipe", stderr: "pipe" });
      const [out, err, code] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      if (code !== 0) throw new Error(`rawTruncatedProbe exit ${code}: ${err}`);
      return JSON.parse(out.trim());
    };

    const fetchTruncatedProbe = async (hopUrl) => {
      try {
        const res = await fetch(`${hopUrl}/truncated`, { headers: { host: edgeHost, accept: "text/html", "sec-fetch-dest": "iframe" }, signal: AbortSignal.timeout(3000) });
        const text = await res.text();
        return { threw: false, status: res.status, len: text.length };
      } catch (e) {
        return { threw: true, status: null, error: e?.name ?? String(e) };
      }
    };

    const isValidTruncatedWire = (p) => {
      // Explicit gateway error (e.g. 502) or closed before headers is valid.
      if (p.status === 502 || p.status === null) return true;
      // A 200 response is ONLY valid if framing is explicitly incomplete (no terminal chunk or short Content-Length).
      if (p.status === 200) {
        if (p.transferEncoding?.includes("chunked")) return !p.hasTerminalChunk;
        if (p.contentLength !== null) return p.bodyBytes < p.contentLength;
        return false; // close-delimited 200 would look cleanly complete!
      }
      return false;
    };
    const isValidTruncatedFetch = (f) => f.threw || f.status === 502;

    const [wireTs, wireRs, fetchTs, fetchRs] = await Promise.all([
      rawTruncatedProbe(tsEdge.originUrl),
      rawTruncatedProbe(rsEdge.originUrl),
      fetchTruncatedProbe(tsEdge.originUrl),
      fetchTruncatedProbe(rsEdge.originUrl),
    ]);
    check("truncated Content-Length iframe HTML wire framing never reports clean 200 completion on either server",
      isValidTruncatedWire(wireTs) && isValidTruncatedWire(wireRs)
      && wireRs.status === 200 && wireRs.transferEncoding?.includes("chunked") && !wireRs.hasTerminalChunk,
      { ts: wireTs, rs: wireRs });
    check("truncated Content-Length iframe HTML fetch either rejects stream or returns explicit 502 (never clean 200)",
      isValidTruncatedFetch(fetchTs) && isValidTruncatedFetch(fetchRs),
      { ts: fetchTs, rs: fetchRs });

    // Cancel a long-lived upstream response and verify the upstream socket closes promptly.
    const checkCancelClosesUpstream = async (hopUrl) => {
      const before = cancelUpstreamClosed;
      const ac = new AbortController();
      const res = await fetch(`${hopUrl}/hold`, { headers: { host: edgeHost, accept: "text/html", "sec-fetch-dest": "iframe" }, signal: ac.signal }).catch(() => null);
      if (res?.body) {
        const reader = res.body.getReader();
        await Promise.race([reader.read().catch(() => {}), Bun.sleep(200)]);
      }
      ac.abort();
      for (let i = 0; i < 30; i++) {
        if (cancelUpstreamClosed > before) return true;
        await Bun.sleep(50);
      }
      return false;
    };
    const closedRs = await checkCancelClosesUpstream(rsEdge.originUrl);
    check("rust hop closes long-lived iframe upstream promptly after client cancellation", closedRs);

    // Raw loopback TCP client (Python socket, since Bun's node:net ignores allowHalfOpen on end())
    // that sends a valid GET, immediately half-closes its write side (shutdown(SHUT_WR)),
    // and reads until server EOF for both a delayed normal body and a delayed instrumented iframe HTML body.
    const rawHalfCloseGet = async (hopUrl, path, extraHeaders = "") => {
      const port = Number(new URL(hopUrl).port);
      const reqBytes = `GET ${path} HTTP/1.1\r\nHost: ${edgeHost}\r\nConnection: close\r\n${extraHeaders}\r\n`;
      const py = `
import socket, sys
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=4.0)
s.sendall(sys.argv[2].encode("latin1"))
s.shutdown(socket.SHUT_WR)
chunks = []
while True:
    d = s.recv(65536)
    if not d:
        break
    chunks.append(d)
sys.stdout.buffer.write(b"".join(chunks))
`;
      const proc = Bun.spawn(["python3", "-c", py, String(port), reqBytes], { stdout: "pipe", stderr: "pipe" });
      const [out, err, code] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      if (code !== 0) throw new Error(`rawHalfCloseGet exit ${code}: ${err}`);
      return out;
    };

    const [hcPlainTs, hcPlainRs] = await Promise.all([
      rawHalfCloseGet(tsEdge.originUrl, "/delayed-text"),
      rawHalfCloseGet(rsEdge.originUrl, "/delayed-text"),
    ]);
    check("half-closed GET receives full delayed normal body on Rust (pinned TS Bun.serve drops on client FIN)",
      hcPlainRs.includes("200 OK") && hcPlainRs.includes("delayed-plain-ok") && hcPlainTs.length === 0,
      { ts: hcPlainTs, rs: hcPlainRs });

    const [hcHtmlTs, hcHtmlRs] = await Promise.all([
      rawHalfCloseGet(tsEdge.originUrl, "/delayed-html", "Accept: text/html\r\nSec-Fetch-Dest: iframe\r\n"),
      rawHalfCloseGet(rsEdge.originUrl, "/delayed-html", "Accept: text/html\r\nSec-Fetch-Dest: iframe\r\n"),
    ]);
    check("half-closed GET receives full delayed instrumented iframe HTML on Rust (pinned TS Bun.serve drops on client FIN)",
      hcHtmlRs.includes("200 OK") && hcHtmlRs.includes("delay-ok")
      && hcHtmlRs.includes("/__ppm_preview_navigation__.js") && hcHtmlTs.length === 0,
      { ts: hcHtmlTs, rs: hcHtmlRs });

    await compare("stop stream-edge tunnel", `/api/preview/tunnel/${streamEdgePort}`, "DELETE", undefined, { expectStatus: 200 });
  }

  // 9. Ghost cleanup: probe failures (2 consecutive failed HEAD probes) -> auto-restart with new URL!
  setFailProbeHosts([pubHost]);
  let restarted = null;
  for (let i = 0; i < 40; i++) {
    await Bun.sleep(200);
    const [lt, lr] = [await call("ts", "/api/preview/tunnels"), await call("rs", "/api/preview/tunnels")];
    const tTs = lt.body.data.find((t) => t.port === devServer.port);
    const tRs = lr.body.data.find((t) => t.port === devServer.port);
    if (tTs && tRs && tTs.url !== `https://${pubHost}` && tRs.url !== `https://${pubHost}`) {
      restarted = { ts: tTs.url, rs: tRs.url };
      break;
    }
  }
  setFailProbeHosts([]);
  check("ghost cleanup replaces URL after repeated probe failures",
    restarted != null && restarted.ts === restarted.rs && restarted.ts === "https://preview-tunnel-4.trycloudflare.com",
    restarted);

  // 10. Ghost cleanup: target dev server vanishes -> stops and removes tunnel automatically!
  const epPort = ephemeralServer.port;
  await compare("start tunnel for ephemeral server", "/api/preview/tunnel", "POST", { port: epPort }, { expectStatus: 200 });
  ephemeralServer.stop(true);
  ephemeralServer = null;
  let epRemoved = false;
  for (let i = 0; i < 30; i++) {
    await Bun.sleep(200);
    const [lt, lr] = [await call("ts", "/api/preview/tunnels"), await call("rs", "/api/preview/tunnels")];
    const hasTs = lt.body.data.some((t) => t.port === epPort);
    const hasRs = lr.body.data.some((t) => t.port === epPort);
    if (!hasTs && !hasRs) { epRemoved = true; break; }
  }
  check("ghost cleanup stops tunnel when target port stops listening", epRemoved);

  // 11. cloudflared exits without URL
  setMode("fail-exit");
  await compare("cloudflared exit error", "/api/preview/tunnel", "POST", { port: 41002 }, { expectStatus: 500 });
  setMode(null);

  // 12. Unexpected child exit cleans up automatically
  const shortServer = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch() { return new Response("ok"); } });
  try {
    setMode("short-lived");
    await compare("start short-lived tunnel", "/api/preview/tunnel", "POST", { port: shortServer.port }, { expectStatus: 200 });
    setMode(null);
    let cleaned = false;
    for (let i = 0; i < 30; i++) {
      await Bun.sleep(100);
      const [lt, lr] = [await call("ts", "/api/preview/tunnels"), await call("rs", "/api/preview/tunnels")];
      if (!lt.body.data.some((t) => t.port === shortServer.port) && !lr.body.data.some((t) => t.port === shortServer.port)) {
        cleaned = true; break;
      }
    }
    check("short-lived tunnel removed on exit", cleaned);
  } finally {
    shortServer.stop(true);
  }

  // 13. Stop remaining tunnel -> empty
  await compare("stop devServer tunnel", `/api/preview/tunnel/${devServer.port}`, "DELETE", undefined, { expectStatus: 200 });
  await compare("stop again -> 404", `/api/preview/tunnel/${devServer.port}`, "DELETE", undefined, { expectStatus: 404 });
  await compare("final list empty", "/api/preview/tunnels", "GET", undefined, { expectStatus: 200 });
} finally {
  setFailProbeHosts([]);
  for (const release of sseRelease) release();
  devServer.stop(true);
  if (ephemeralServer) ephemeralServer.stop(true);
  largeHtmlServer.stop(true);
  streamEdgeServer.stop(true);
}

finish("p10-preview");
