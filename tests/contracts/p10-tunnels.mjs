import { compare, call, check, finish, HOMES } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, existsSync, unlinkSync, mkdirSync, chmodSync, copyFileSync } from "node:fs";
import { join } from "node:path";
import net from "node:net";
import { brotliCompressSync } from "node:zlib";

const TS_STATES = { ts: "/scratch/fake-ts-ts", rs: "/scratch/fake-ts-rs" };

// Install fake cloudflared in both homes so POST /api/tunnels doesn't need network.
for (const side of ["ts", "rs"]) {
  const binDir = join(HOMES[side], "bin");
  mkdirSync(binDir, { recursive: true });
  const dst = join(binDir, "cloudflared");
  copyFileSync("/contracts/fake-cloudflared.sh", dst);
  chmodSync(dst, 0o755);
  mkdirSync(TS_STATES[side], { recursive: true });
}

const writeTsState = (file, content) => {
  for (const side of ["ts", "rs"]) {
    const p = join(TS_STATES[side], file);
    if (content == null) { try { unlinkSync(p); } catch {} }
    else writeFileSync(p, typeof content === "string" ? content : JSON.stringify(content));
  }
};

const readCfLaunches = (side) => {
  const p = join(HOMES[side], "fake-cf-launches.log");
  if (!existsSync(p)) return [];
  return readFileSync(p, "utf8").trim().split("\n").filter(Boolean).map((line) => {
    const [url, originUrl, pid] = line.split("\t");
    return { url, originUrl, pid: Number(pid) };
  });
};

// Local loopback dev server (tests X-Frame-Options -> CSP frame-ancestors, Brotli HTML, and HTML nav script injection).
const brotliHtml = brotliCompressSync(Buffer.from("<html><head><title>Brotli</title></head><body><!--BROTLI-MARKER-OK--></body></html>"));
const devServer = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(req) {
    const u = new URL(req.url);
    if (u.pathname === "/br") {
      return new Response(brotliHtml, {
        headers: {
          "content-type": "text/html; charset=utf-8",
          "content-encoding": "br",
        },
      });
    }
    return new Response("<html><head><title>App</title></head><body>hi</body></html>", {
      headers: {
        "content-type": "text/html; charset=utf-8",
        "x-frame-options": "SAMEORIGIN",
      },
    });
  },
});

// Close-delimited (no Content-Length) >50 MiB HTML server ending in a unique marker.
const largePad = Buffer.alloc(256 * 1024, 0x61); // 256 KiB of 'a'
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
      const tail = Buffer.from("<!--END-MARKER-52MIB--></body></html>");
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

// Fake external cloudflared metrics server returning /quicktunnel JSON.
const extMetrics = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(req) {
    if (new URL(req.url).pathname === "/quicktunnel") {
      return Response.json({ hostname: "ext-recovered.trycloudflare.com" });
    }
    return new Response("not found", { status: 404 });
  },
});

// Spawn two standalone fake external cloudflared processes visible in /proc to both servers:
// 1. An external quick tunnel with --metrics
// 2. A protected app tunnel referenced in status.json
const extDir = "/scratch/ext-cf";
mkdirSync(join(extDir, "bin"), { recursive: true });
const extBin = join(extDir, "bin", "cloudflared");
copyFileSync("/contracts/fake-cloudflared.sh", extBin);
chmodSync(extBin, 0o755);

const extProc = Bun.spawn([extBin, "tunnel", "--url", "http://127.0.0.1:42010", "--metrics", `127.0.0.1:${extMetrics.port}`], {
  stdout: "ignore", stderr: "ignore", stdin: "ignore",
});
const appProc = Bun.spawn([extBin, "tunnel", "--url", "http://127.0.0.1:42099"], {
  stdout: "ignore", stderr: "ignore", stdin: "ignore",
});
await Bun.sleep(200);

// Mark appProc as protected app tunnel in both homes' status.json
for (const side of ["ts", "rs"]) {
  writeFileSync(join(HOMES[side], "status.json"), JSON.stringify({
    tunnelPid: appProc.pid,
    shareUrl: "https://app-protected.trycloudflare.com",
  }));
}

try {
  // 1. Auth check
  await compare("unauthenticated list", "/api/tunnels", "GET", undefined, { login: false, expectStatus: 401 });

  // 2. POST /api/tunnels/frame-ancestors validation + acceptance
  for (const [label, origin] of [
    ["missing", undefined],
    ["empty", ""],
    ["ftp", "ftp://ppm.example.test"],
    ["ipv6", "http://[::1]:3210"],
    ["trailing slash", "https://ppm.example.test/"],
    ["with path", "https://ppm.example.test/app"],
    ["garbage", "not a url"],
  ]) {
    await compare(`frame-ancestors reject ${label}`, "/api/tunnels/frame-ancestors", "POST", origin === undefined ? {} : { origin }, { expectStatus: 400 });
  }
  await compare("frame-ancestors accept host", "/api/tunnels/frame-ancestors", "POST", { origin: "https://ppm.example.test" }, { expectStatus: 200 });
  await compare("frame-ancestors accept ipv4", "/api/tunnels/frame-ancestors", "POST", { origin: "http://127.0.0.1:3210" }, { expectStatus: 200 });

  // 3. GET /api/tunnels/transports across Tailscale states
  writeTsState("status-fail", "1");
  await compare("transports daemon down", "/api/tunnels/transports", "GET", undefined, { expectStatus: 200 });
  writeTsState("status-fail", null);

  writeTsState("status.json", { BackendState: "NeedsLogin" });
  await compare("transports NeedsLogin", "/api/tunnels/transports", "GET", undefined, { expectStatus: 200 });

  writeTsState("status.json", { BackendState: "Stopped" });
  await compare("transports Stopped", "/api/tunnels/transports", "GET", undefined, { expectStatus: 200 });

  writeTsState("status.json", { BackendState: "Running", Self: { DNSName: "" }, CertDomains: [] });
  await compare("transports no MagicDNS", "/api/tunnels/transports", "GET", undefined, { expectStatus: 200 });

  writeTsState("status.json", { BackendState: "Running", Self: { DNSName: "box.tail-fixture.ts.net." }, CertDomains: [] });
  await compare("transports no HTTPS certs", "/api/tunnels/transports", "GET", undefined, { expectStatus: 200 });

  writeTsState("status.json", {
    BackendState: "Running",
    Self: { DNSName: "box.tail-fixture.ts.net." },
    CertDomains: ["box.tail-fixture.ts.net"],
  });
  await compare("transports ready", "/api/tunnels/transports", "GET", undefined, { expectStatus: 200 });

  // 4. GET /api/tunnels + ?detail=1 sees external recovered tunnel + protected app tunnel identically!
  const normRegistry = (r) => {
    const arr = Array.isArray(r.body?.data) ? r.body.data : r.body?.data?.tunnels;
    if (Array.isArray(arr)) {
      arr.sort((a, b) => a.pid - b.pid);
      for (const e of arr) {
        if (typeof e.identity === "string" && /^\d{4}-\d{2}-\d{2}T/.test(e.identity)) e.identity = "ISO";
        if (typeof e.startedAt === "number" && e.startedAt > 1_700_000_000_000) e.startedAt = "TS";
      }
    }
    return r;
  };
  await compare("list external + app tunnels", "/api/tunnels?force=1", "GET", undefined, { normalize: normRegistry, expectStatus: 200 });
  await compare("list detail=1", "/api/tunnels?detail=1&force=1", "GET", undefined, { normalize: normRegistry, expectStatus: 200 });

  // 5. Protected app tunnel cannot be stopped (409); invalid/unknown PIDs rejected
  await compare("delete non-numeric pid", "/api/tunnels/notapid", "DELETE", undefined, { expectStatus: 404 });
  await compare("delete pid 0", "/api/tunnels/0", "DELETE", undefined, { expectStatus: 400 });
  await compare("delete unknown pid", "/api/tunnels/999999", "DELETE", undefined, { expectStatus: 404 });
  await compare("delete protected app tunnel", `/api/tunnels/${appProc.pid}`, "DELETE", undefined, { expectStatus: 409 });

  // 6. POST /api/tunnels validation
  await compare("post invalid port 0", "/api/tunnels", "POST", { port: 0 }, { expectStatus: 400 });
  await compare("post float port", "/api/tunnels", "POST", { port: 3000.5 }, { expectStatus: 400 });
  await compare("post bad via", "/api/tunnels", "POST", { port: devServer.port, via: "ssh" }, { expectStatus: 400 });

  // 7. POST /api/tunnels via cloudflare + shared state with /api/preview/tunnels + frame-ancestors rewrite on hop
  await compare("start cloudflare tunnel", "/api/tunnels", "POST", { port: devServer.port }, { expectStatus: 200 });
  await compare("reuse cloudflare tunnel", "/api/tunnels", "POST", { port: devServer.port, via: "cloudflare" }, { expectStatus: 200 });
  await compare("preview list shares state with tunnels", "/api/preview/tunnels", "GET", undefined, {
    normalize: (r) => {
      for (const item of r.body?.data ?? []) if (typeof item.startedAt === "number") item.startedAt = "TS";
      return r;
    },
    expectStatus: 200,
  });

  // Verify frame-ancestors + navigation script through BOTH hops!
  const tsHop = readCfLaunches("ts")[0].originUrl;
  const rsHop = readCfLaunches("rs")[0].originUrl;
  const pubHost = "preview-tunnel-1.trycloudflare.com";
  {
    const [aHtml, bHtml] = await Promise.all([
      fetch(`${tsHop}/`, { headers: { host: pubHost, accept: "text/html", "sec-fetch-dest": "iframe" } }),
      fetch(`${rsHop}/`, { headers: { host: pubHost, accept: "text/html", "sec-fetch-dest": "iframe" } }),
    ]);
    const [ta, tb] = [await aHtml.text(), await bHtml.text()];
    const expectedCsp = "frame-ancestors 'self' https://ppm.example.test http://127.0.0.1:3210";
    check("hop rewrites X-Frame-Options to CSP frame-ancestors + injects nav script",
      aHtml.headers.get("x-frame-options") === null && bHtml.headers.get("x-frame-options") === null
      && aHtml.headers.get("content-security-policy") === expectedCsp
      && bHtml.headers.get("content-security-policy") === expectedCsp
      && ta.includes(`<script src="https://${pubHost}/__ppm_preview_navigation__.js"></script>`)
      && tb.includes(`<script src="https://${pubHost}/__ppm_preview_navigation__.js"></script>`),
      { tsCsp: aHtml.headers.get("content-security-policy"), rsCsp: bHtml.headers.get("content-security-policy") });

    const [aJs, bJs] = await Promise.all([
      fetch(`${tsHop}/__ppm_preview_navigation__.js`, { headers: { host: pubHost } }).then((r) => r.text()),
      fetch(`${rsHop}/__ppm_preview_navigation__.js`, { headers: { host: pubHost } }).then((r) => r.text()),
    ]);
    check("hop serves __ppm_preview_navigation__.js identically",
      aJs === bJs && aJs.includes("https://ppm.example.test") && aJs.includes("http://127.0.0.1:3210"),
      { tsLen: aJs.length, rsLen: bJs.length });

    // Brotli-encoded iframe HTML: readable, complete marker, nav script injected, no corrupted compressed bytes.
    const [aBr, bBr] = await Promise.all([
      fetch(`${tsHop}/br`, { headers: { host: pubHost, accept: "text/html", "sec-fetch-dest": "iframe" } }),
      fetch(`${rsHop}/br`, { headers: { host: pubHost, accept: "text/html", "sec-fetch-dest": "iframe" } }),
    ]);
    const [tBrA, tBrB] = [await aBr.text(), await bBr.text()];
    check("hop preserves readable Brotli HTML with marker and nav script",
      aBr.status === 200 && bBr.status === 200
      && tBrA.includes("<!--BROTLI-MARKER-OK-->") && tBrB.includes("<!--BROTLI-MARKER-OK-->")
      && tBrA.includes(`/__ppm_preview_navigation__.js`) && tBrB.includes(`/__ppm_preview_navigation__.js`),
      { ts: tBrA.slice(0, 200), rs: tBrB.slice(0, 200) });
  }

  // Close-delimited >50 MiB iframe HTML document: streams completely without losing trailing marker!
  await compare("start tunnel for 52 MiB close-delimited HTML", "/api/tunnels", "POST", { port: largeHtmlPort }, { expectStatus: 200 });
  {
    const tsBig = readCfLaunches("ts")[1];
    const rsBig = readCfLaunches("rs")[1];
    const bigHost = new URL(tsBig.url).host;
    const readTail = async (hopUrl, timeoutMs) => {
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
    const bigTs = await readTail(tsBig.originUrl, 1500);
    const bigRs = await readTail(rsBig.originUrl, 10000);
    check("ts reference stalls on streamed 52 MiB close-delimited iframe HTML (documented Bun HTMLRewriter bug)",
      !bigTs.ok && bigTs.error === "TimeoutError",
      bigTs);
    check("rust streams close-delimited >50 MiB HTML with nav script and trailing marker intact",
      bigRs.ok && bigRs.status === 200 && bigRs.total > 52 * 1024 * 1024
      && bigRs.head.includes("/__ppm_preview_navigation__.js")
      && bigRs.tail.includes("<!--END-MARKER-52MIB-->"),
      { ok: bigRs.ok, status: bigRs.status, total: bigRs.total, tail: bigRs.tail?.slice(-60) });

    await Promise.all([
      call("ts", `/api/tunnels/${tsBig.pid}`, "DELETE"),
      call("rs", `/api/tunnels/${rsBig.pid}`, "DELETE"),
    ]);
  }

  // Stop each side's own PPM cloudflare tunnel by PID
  const tsPpmPid = readCfLaunches("ts")[0].pid;
  const rsPpmPid = readCfLaunches("rs")[0].pid;
  const [delTs, delRs] = [
    await call("ts", `/api/tunnels/${tsPpmPid}`, "DELETE"),
    await call("rs", `/api/tunnels/${rsPpmPid}`, "DELETE"),
  ];
  check("delete own ppm cloudflare tunnel by pid",
    delTs.status === 200 && delRs.status === 200 && delTs.body.data.pid === tsPpmPid && delRs.body.data.pid === rsPpmPid,
    { ts: delTs.body, rs: delRs.body });
  await compare("preview list empty after DELETE /api/tunnels/:pid", "/api/preview/tunnels", "GET", undefined, { expectStatus: 200 });

  // 8. POST /api/tunnels via tailscale — refusal modes + port conflict avoidance + listing + stop by PID
  writeTsState("serve-mode", "access-denied");
  await compare("tailscale serve access denied", "/api/tunnels", "POST", { port: devServer.port, via: "tailscale" }, { expectStatus: 500 });

  writeTsState("serve-mode", "not-enabled");
  await compare("tailscale serve not enabled", "/api/tunnels", "POST", { port: devServer.port, via: "tailscale" }, { expectStatus: 500 });

  writeTsState("serve-mode", null);
  writeTsState("static-serve-ports", `${devServer.port}\n`);
  await compare("tailscale serve picks next free port", "/api/tunnels", "POST", { port: devServer.port, via: "tailscale" }, { expectStatus: 200 });
  await compare("tailscale serve reuses existing forward", "/api/tunnels", "POST", { port: devServer.port, via: "tailscale" }, { expectStatus: 200 });

  // Check both sides list the tailscale forward in GET /api/tunnels
  const [listTs, listRs] = [
    await call("ts", "/api/tunnels?force=1"),
    await call("rs", "/api/tunnels?force=1"),
  ];
  const tsFwd = listTs.body.data.find((e) => e.via === "tailscale");
  const rsFwd = listRs.body.data.find((e) => e.via === "tailscale");
  check("tailscale forward appears in GET /api/tunnels on both sides",
    tsFwd != null && rsFwd != null
    && tsFwd.port === devServer.port && rsFwd.port === devServer.port
    && tsFwd.url === `https://box.tail-fixture.ts.net:${devServer.port + 1}/`
    && rsFwd.url === tsFwd.url
    && tsFwd.source === "ppm" && rsFwd.source === "ppm"
    && tsFwd.protected === false && rsFwd.protected === false,
    { ts: tsFwd, rs: rsFwd });

  // Stop tailscale forward by PID on both sides
  const [stopTs, stopRs] = [
    await call("ts", `/api/tunnels/${tsFwd.pid}`, "DELETE"),
    await call("rs", `/api/tunnels/${rsFwd.pid}`, "DELETE"),
  ];
  check("delete tailscale forward by pid",
    stopTs.status === 200 && stopRs.status === 200 && stopTs.body.data.pid === tsFwd.pid && stopRs.body.data.pid === rsFwd.pid,
    { ts: stopTs.body, rs: stopRs.body });

  const [afterTs, afterRs] = [
    await call("ts", "/api/tunnels?force=1"),
    await call("rs", "/api/tunnels?force=1"),
  ];
  check("tailscale forward gone after stop",
    !afterTs.body.data.some((e) => e.via === "tailscale") && !afterRs.body.data.some((e) => e.via === "tailscale"));
} finally {
  try { extProc.kill(); } catch {}
  try { appProc.kill(); } catch {}
  extMetrics.stop(true);
  devServer.stop(true);
  largeHtmlServer.stop(true);
}

finish("p10-tunnels");
