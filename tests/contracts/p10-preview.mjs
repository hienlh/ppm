import { compare, call, check, finish, HOMES } from "./basic-lib.mjs";
import { writeFileSync, readFileSync, existsSync, unlinkSync, mkdirSync, chmodSync, copyFileSync } from "node:fs";
import { join } from "node:path";

// Install fake cloudflared into both scratch homes so neither server downloads or runs a real binary.
for (const side of ["ts", "rs"]) {
  const binDir = join(HOMES[side], "bin");
  mkdirSync(binDir, { recursive: true });
  const dst = join(binDir, "cloudflared");
  copyFileSync("/contracts/fake-cloudflared.sh", dst);
  chmodSync(dst, 0o755);
}

const setMode = (mode) => {
  for (const side of ["ts", "rs"]) {
    const p = join(HOMES[side], "fake-cf-mode");
    if (mode == null) { try { unlinkSync(p); } catch {} }
    else writeFileSync(p, mode);
  }
};

const readLaunches = (side) => {
  const p = join(HOMES[side], "fake-cf-launches.log");
  if (!existsSync(p)) return [];
  return readFileSync(p, "utf8").trim().split("\n").filter(Boolean).map((line) => {
    const [url, originUrl, pid] = line.split("\t");
    return { url, originUrl, pid: Number(pid) };
  });
};

// Local loopback dev server for verifying the forward hop.
const devServer = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(req) {
    const u = new URL(req.url);
    if (u.pathname === "/redirect") {
      return new Response(null, {
        status: 302,
        headers: { location: `http://localhost:${devServer.port}/dest?ok=1` },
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
});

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

  // 5. cloudflared exits without URL
  setMode("fail-exit");
  await compare("cloudflared exit error", "/api/preview/tunnel", "POST", { port: devServer.port }, { expectStatus: 500 });
  await compare("still empty after failed start", "/api/preview/tunnels", "GET", undefined, { expectStatus: 200 });
  setMode(null);

  // 6. Start preview tunnel
  await compare("start tunnel", "/api/preview/tunnel", "POST", { port: devServer.port }, { expectStatus: 200 });

  // 7. Reuse running tunnel (must not spawn a second cloudflared)
  await compare("reuse tunnel", "/api/preview/tunnel", "POST", { port: devServer.port }, { expectStatus: 200 });
  check("single launch on ts", readLaunches("ts").length === 1, readLaunches("ts"));
  check("single launch on rs", readLaunches("rs").length === 1, readLaunches("rs"));

  // Check cloudflared-quick.yml created on both sides
  check("quick config exists on ts", existsSync(join(HOMES.ts, "cloudflared-quick.yml")));
  check("quick config exists on rs", existsSync(join(HOMES.rs, "cloudflared-quick.yml")));

  // 8. List shows the running tunnel
  const normList = (r) => {
    if (Array.isArray(r.body?.data)) {
      for (const item of r.body.data) {
        if (typeof item.startedAt === "number" && item.startedAt > 1_700_000_000_000) item.startedAt = "TS";
      }
    }
    return r;
  };
  await compare("list 1 tunnel", "/api/preview/tunnels", "GET", undefined, { normalize: normList, expectStatus: 200 });

  // 9. Verify the forward hop proxies requests identically on both sides
  const tsHop = readLaunches("ts")[0].originUrl;
  const rsHop = readLaunches("rs")[0].originUrl;
  const pubHost = "preview-tunnel-1.trycloudflare.com";
  {
    const [a421, b421] = await Promise.all([
      fetch(`${tsHop}/echo`, { headers: { host: "evil.example" } }),
      fetch(`${rsHop}/echo`, { headers: { host: "evil.example" } }),
    ]);
    check("hop 421 on wrong host", a421.status === 421 && b421.status === 421, { ts: a421.status, rs: b421.status });

    const [aOk, bOk] = await Promise.all([
      fetch(`${tsHop}/echo?a=1`, {
        headers: {
          host: pubHost,
          origin: `https://${pubHost}`,
          referer: `https://${pubHost}/page`,
        },
      }),
      fetch(`${rsHop}/echo?a=1`, {
        headers: {
          host: pubHost,
          origin: `https://${pubHost}`,
          referer: `https://${pubHost}/page`,
        },
      }),
    ]);
    const [ja, jb] = [await aOk.json(), await bOk.json()];
    check("hop proxies and rewrites Host/Origin/Referer", aOk.status === 200 && bOk.status === 200 && JSON.stringify(ja) === JSON.stringify(jb) && ja.host === `localhost:${devServer.port}` && ja.origin === `http://localhost:${devServer.port}` && ja.referer === `http://localhost:${devServer.port}/page`, { ts: ja, rs: jb });

    const [aRedir, bRedir] = await Promise.all([
      fetch(`${tsHop}/redirect`, { headers: { host: pubHost }, redirect: "manual" }),
      fetch(`${rsHop}/redirect`, { headers: { host: pubHost }, redirect: "manual" }),
    ]);
    check("hop rewrites localhost Location", aRedir.status === 302 && bRedir.status === 302 && aRedir.headers.get("location") === "/dest?ok=1" && bRedir.headers.get("location") === "/dest?ok=1", { ts: aRedir.headers.get("location"), rs: bRedir.headers.get("location") });
  }

  // 10. Start a second tunnel and verify order
  await compare("start second tunnel", "/api/preview/tunnel", "POST", { port: 41002 }, { expectStatus: 200 });
  await compare("list 2 tunnels", "/api/preview/tunnels", "GET", undefined, { normalize: normList, expectStatus: 200 });

  // 11. Stop first tunnel
  await compare("stop first tunnel", `/api/preview/tunnel/${devServer.port}`, "DELETE", undefined, { expectStatus: 200 });
  await compare("stop first again -> 404", `/api/preview/tunnel/${devServer.port}`, "DELETE", undefined, { expectStatus: 404 });
  await compare("list after stop first", "/api/preview/tunnels", "GET", undefined, { normalize: normList, expectStatus: 200 });

  // 12. Unexpected child exit cleans up automatically
  setMode("short-lived");
  await compare("start short-lived tunnel", "/api/preview/tunnel", "POST", { port: 41003 }, { expectStatus: 200 });
  setMode(null);
  let cleaned = false;
  for (let i = 0; i < 30; i++) {
    await Bun.sleep(100);
    const [lt, lr] = [await call("ts", "/api/preview/tunnels"), await call("rs", "/api/preview/tunnels")];
    const hasTs = lt.body.data.some((t) => t.port === 41003);
    const hasRs = lr.body.data.some((t) => t.port === 41003);
    if (!hasTs && !hasRs) { cleaned = true; break; }
  }
  check("short-lived tunnel removed on exit", cleaned);

  // 13. Stop second tunnel -> empty again
  await compare("stop second tunnel", "/api/preview/tunnel/41002", "DELETE", undefined, { expectStatus: 200 });
  await compare("final list empty", "/api/preview/tunnels", "GET", undefined, { expectStatus: 200 });
} finally {
  devServer.stop(true);
}

finish("p10-preview");
