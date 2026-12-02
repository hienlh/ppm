// Paired contract suite: catch-all & fallback routing across /api/*, /s/*, /assets/*,
// /monacoeditorwork/*, SPA routes (including .js paths), existing static assets, and
// HEAD/OPTIONS/non-GET methods against the pinned TypeScript reference.
import assert from "node:assert/strict";
import http from "node:http";
import { mkdirSync, readdirSync, existsSync, readFileSync } from "node:fs";
import { Database } from "bun:sqlite";

const TS_PORT = Number(process.env.PPM_TS_PORT);
const RS_PORT = Number(process.env.PPM_RS_PORT);
assert(TS_PORT > 0 && RS_PORT > 0, "PPM_TS_PORT and PPM_RS_PORT must be set");

function readToken(home, file, sql) {
  assert(home && home.startsWith("/scratch/"), `expected scratch home, got ${home}`);
  const db = new Database(`${home}/${file}`, { readonly: true });
  try {
    return db.query(sql).get().token;
  } finally {
    db.close();
  }
}

const TOKENS = {
  ts: readToken(process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"),
  rs: readToken(process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"),
};

/** Raw HTTP/1.1 request (no auto Accept-Encoding, no auto decompression, exact HEAD/304/OPTIONS). */
function rawReq(port, method, path, headers = {}, body = null) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      { host: "127.0.0.1", port, method, path, headers },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const buf = Buffer.concat(chunks);
          resolve({
            status: res.statusCode,
            headers: res.headers,
            buf,
            text: buf.toString("utf8"),
          });
        });
      },
    );
    req.on("error", reject);
    if (body !== null) req.write(body);
    req.end();
  });
}

// Register one real scratch project `demo` on both servers so project-scoped fallthrough
// can be tested both for an existing project (`demo`) and an unregistered project (`missing-proj`).
const demoDir = "/tmp/sweep-fallback-demo";
mkdirSync(demoDir, { recursive: true });
for (const [port, token] of [[TS_PORT, TOKENS.ts], [RS_PORT, TOKENS.rs]]) {
  const payload = JSON.stringify({ name: "demo", path: demoDir });
  const r = await rawReq(port, "POST", "/api/projects", {
    Authorization: `Bearer ${token}`,
    "Content-Type": "application/json",
    "Content-Length": String(Buffer.byteLength(payload)),
  }, payload);
  assert(r.status === 200 || r.status === 201, `register demo on port ${port} failed: ${r.status} ${r.text}`);
}

const COMPARE_HEADERS = [
  "content-type",
  "cache-control",
  "content-encoding",
  "vary",
  "access-control-allow-origin",
  "access-control-allow-methods",
  "access-control-allow-headers",
  "allow",
  "content-security-policy",
  "referrer-policy",
  "x-robots-tag",
  "x-content-type-options",
];

function snapshot(res, { compareBytes = true } = {}) {
  const hdrs = {};
  for (const name of COMPARE_HEADERS) {
    if (res.headers[name] !== undefined) hdrs[name] = res.headers[name];
  }
  const hasEtag = res.headers["etag"] !== undefined;
  const etagSuffix = hasEtag
    ? res.headers["etag"].endsWith('-br"')
      ? "-br"
      : res.headers["etag"].endsWith('-gzip"')
        ? "-gzip"
        : ""
    : null;
  return {
    status: res.status,
    headers: hdrs,
    hasEtag,
    etagSuffix,
    body: compareBytes ? res.text : `<${res.buf.length} bytes>`,
  };
}

let passed = 0;
const failures = [];

function recordFail(label, detail) {
  console.error(`FAIL ${label}: ${detail}`);
  failures.push(`${label}: ${detail}`);
}

async function pair(label, method, path, { auth = false, headers = {}, expectStatus = null, compareBytes = true, extraCheck = null } = {}) {
  const tsHeaders = { ...headers };
  const rsHeaders = { ...headers };
  if (auth) {
    tsHeaders["Authorization"] = `Bearer ${TOKENS.ts}`;
    rsHeaders["Authorization"] = `Bearer ${TOKENS.rs}`;
  }
  const [tsRes, rsRes] = await Promise.all([
    rawReq(TS_PORT, method, path, tsHeaders),
    rawReq(RS_PORT, method, path, rsHeaders),
  ]);
  const tsSnap = snapshot(tsRes, { compareBytes });
  const rsSnap = snapshot(rsRes, { compareBytes });
  try {
    if (expectStatus !== null) {
      assert.equal(tsSnap.status, expectStatus, `TS expected ${expectStatus}, got ${tsSnap.status} (body=${tsRes.text.slice(0, 120)})`);
    }
    assert.deepEqual(rsSnap, tsSnap, `Rust diverged from TS:\n  TS=${JSON.stringify(tsSnap)}\n  RS=${JSON.stringify(rsSnap)}`);
    if (method === "HEAD") {
      assert.equal(rsRes.buf.length, 0, "HEAD must have empty body");
    }
    if (extraCheck) extraCheck(tsRes, rsRes);
    passed++;
  } catch (e) {
    recordFail(label, e.message);
  }
  return { tsRes, rsRes };
}

async function checkEtag304(label, path, { auth = false, headers = {} } = {}) {
  const { tsRes, rsRes } = await pair(`${label} (initial)`, "GET", path, { auth, headers, expectStatus: 200 });
  if (!tsRes.headers["etag"] || !rsRes.headers["etag"]) {
    recordFail(`${label} (ETag present)`, `ts=${tsRes.headers["etag"]} rs=${rsRes.headers["etag"]}`);
    return;
  }
  const ts304 = await rawReq(TS_PORT, "GET", path, {
    ...headers,
    ...(auth ? { Authorization: `Bearer ${TOKENS.ts}` } : {}),
    "If-None-Match": tsRes.headers["etag"],
  });
  const rs304 = await rawReq(RS_PORT, "GET", path, {
    ...headers,
    ...(auth ? { Authorization: `Bearer ${TOKENS.rs}` } : {}),
    "If-None-Match": rsRes.headers["etag"],
  });
  try {
    assert.equal(ts304.status, 304, `TS 304 got ${ts304.status}`);
    assert.equal(rs304.status, 304, `RS 304 got ${rs304.status}`);
    assert.equal(rs304.buf.length, 0, "RS 304 empty body");
    assert.deepEqual(snapshot(rs304), snapshot(ts304), "304 header parity");
    passed++;
  } catch (e) {
    recordFail(`${label} (304)`, e.message);
  }
}

// ---------------------------------------------------------------------------
// 1. Unknown /api/... (bare /api, /api/, unknown path, registered & unregistered project)
// ---------------------------------------------------------------------------
const ALL_METHODS = ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"];
const SUBRESOURCE_DESTS = ["script", "style", "worker", "font", "image", "serviceworker"];

for (const path of ["/api", "/api/", "/api/no-such-route", "/api/project/demo/no-such-route"]) {
  // Unauthenticated
  for (const method of ALL_METHODS) {
    const expected = method === "OPTIONS" ? 204 : 401;
    await pair(`unauth ${method} ${path}`, method, path, {
      expectStatus: expected,
      headers: method === "OPTIONS" ? { "Access-Control-Request-Headers": "Authorization, Content-Type" } : {},
    });
  }
  // Authenticated across all methods
  for (const method of ALL_METHODS) {
    const expected = method === "OPTIONS" ? 204 : method === "GET" || method === "HEAD" ? 200 : 404;
    await pair(`auth ${method} ${path}`, method, path, {
      auth: true,
      expectStatus: expected,
      headers: method === "OPTIONS" ? { "Access-Control-Request-Headers": "X-Custom" } : {},
    });
  }
  // Authenticated navigation vs subresource Sec-Fetch-Dest
  for (const dest of ["document", "empty"]) {
    await pair(`auth GET ${path} dest=${dest}`, "GET", path, {
      auth: true,
      headers: { "Sec-Fetch-Dest": dest },
      expectStatus: 200,
    });
  }
  for (const dest of SUBRESOURCE_DESTS) {
    await pair(`auth GET ${path} dest=${dest}`, "GET", path, {
      auth: true,
      headers: { "Sec-Fetch-Dest": dest },
      expectStatus: 404,
    });
  }
  await pair(`auth HEAD ${path} dest=script`, "HEAD", path, {
    auth: true,
    headers: { "Sec-Fetch-Dest": "script" },
    expectStatus: 404,
  });
}

// Unregistered project & __assistant__ outside /chat return JSON 404 from project-scoped middleware
for (const path of ["/api/project/missing-proj/no-such-route", "/api/project/__assistant__/no-such-route"]) {
  for (const method of ["GET", "HEAD", "POST"]) {
    await pair(`unregistered-proj ${method} ${path}`, method, path, { auth: true, expectStatus: 404 });
  }
}
await pair("assistant chat unknown GET", "GET", "/api/project/__assistant__/chat/no-such-route", { auth: true, expectStatus: 200 });
await pair("assistant chat unknown POST", "POST", "/api/project/__assistant__/chat/no-such-route", { auth: true, expectStatus: 404 });

await checkEtag304("auth unknown /api/no-such-route ETag", "/api/no-such-route", { auth: true });
console.log("DONE 1. unknown /api/*");

// ---------------------------------------------------------------------------
// 2. Method mismatches on mounted routes + intentional 405 preservation
// ---------------------------------------------------------------------------
for (const [method, path, authedStatus] of [
  ["DELETE", "/api/projects", 404],
  ["GET", "/api/chat/sessions/read", 200],
  ["HEAD", "/api/chat/sessions/read", 200],
  ["POST", "/api/loopback/callback", 400],
  ["GET", "/api/loopback/callback", 200],
  ["HEAD", "/api/loopback/callback", 200],
  ["DELETE", "/api/schedules", 404],
  ["GET", "/api/speech/test", 200],
  ["HEAD", "/api/speech/test", 200],
  ["POST", "/api/speech/voice-settings", 404],
  ["GET", "/api/settings/device-name", 200],
  ["GET", "/api/project/demo/designs/systems/default/showcase", 200],
  ["GET", "/api/project/missing-proj/designs/systems/default/showcase", 404],
  ["HEAD", "/api/logs/unknown", 200],
  ["HEAD", "/api/upgrade/unknown", 200],
  ["HEAD", "/api/debug/crash", 200],
  ["HEAD", "/api/accounts/unknown", 200],
  ["HEAD", "/api/web-browser/unknown", 200],
  ["HEAD", "/api/tunnels/unknown", 200],
]) {
  await pair(`unauth wrong-method ${method} ${path}`, method, path, { expectStatus: 401 });
  await pair(`auth wrong-method ${method} ${path}`, method, path, { auth: true, expectStatus: authedStatus });
  await pair(`OPTIONS ${path}`, "OPTIONS", path, { expectStatus: 204 });
}

// Public /api/* routes: /api/health skips auth; /api/info & callbacks fall through to authMiddleware.
await pair("unauth POST /api/health", "POST", "/api/health", { expectStatus: 404 });
await pair("unauth HEAD /api/health", "HEAD", "/api/health", { expectStatus: 200 });
await pair("unauth OPTIONS /api/health", "OPTIONS", "/api/health", { expectStatus: 204 });

for (const path of [
  "/api/info",
  "/api/mcp-auth/callback",
  "/api/design-preview/content/tok/index.html",
  "/api/html-preview/content/tok/index.html",
]) {
  await pair(`unauth POST ${path}`, "POST", path, { expectStatus: 401 });
  await pair(`auth POST ${path}`, "POST", path, { auth: true, expectStatus: 404 });
  await pair(`OPTIONS ${path}`, "OPTIONS", path, { expectStatus: 204 });
}

// /api/cli/* keeps Access-Control-Allow-Origin: null on auth failures and fallthroughs (OPTIONS is 204 *).
await pair("unauth POST /api/cli/hello", "POST", "/api/cli/hello", { expectStatus: 401 });
await pair("auth POST /api/cli/hello", "POST", "/api/cli/hello", { auth: true, expectStatus: 404 });
await pair("auth HEAD /api/cli/unknown", "HEAD", "/api/cli/unknown", { auth: true, expectStatus: 200 });
await pair("OPTIONS /api/cli/hello", "OPTIONS", "/api/cli/hello", { expectStatus: 204 });

// Proxy wrong methods fall through to static/404 without auth.
for (const [method, path, expected] of [
  ["GET", "/proxy/v1/messages", 200],
  ["HEAD", "/proxy/v1/messages", 200],
  ["POST", "/proxy/stats", 404],
  ["OPTIONS", "/proxy/v1/messages", 204],
]) {
  await pair(`proxy ${method} ${path}`, method, path, { expectStatus: expected });
}

// Intentional 405 on HEAD grid-export stays 405 + Allow: GET; POST falls through to 404 (and MCP keeps its auth/method handler).
await pair("unauth HEAD /api/db/grid-export/nope", "HEAD", "/api/db/grid-export/nope", { expectStatus: 401 });
await pair("intentional 405 HEAD /api/db/grid-export/nope", "HEAD", "/api/db/grid-export/nope", { auth: true, expectStatus: 405 });
await pair("unauth POST /api/db/grid-export/nope", "POST", "/api/db/grid-export/nope", { expectStatus: 401 });
await pair("auth POST /api/db/grid-export/nope -> 404", "POST", "/api/db/grid-export/nope", { auth: true, expectStatus: 404 });
await pair("unauth PUT /api/tab-tools-mcp", "PUT", "/api/tab-tools-mcp", { expectStatus: 401 });
console.log("DONE 2. mounted route method mismatches, public /api/* fallthrough, and intentional 405");

// ---------------------------------------------------------------------------
// 3. Unknown /s/... and wrong methods under /s (no CORS, always invalid page or invalid JSON)
// ---------------------------------------------------------------------------
const SHARE_CASES = [
  ["/s", ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]],
  ["/s/", ["GET", "HEAD", "POST", "OPTIONS"]],
  ["/s/unknown", ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]],
  ["/s/unknown/extra", ["GET", "HEAD", "POST", "OPTIONS"]],
  ["/s/unknown/info", ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"]],
  ["/s/unknown/f/missing.js", ["GET", "HEAD", "POST", "OPTIONS"]],
  ["/s/unknown/f/missing.html", ["GET", "HEAD", "POST", "OPTIONS"]],
  ["/s/unknown/comments", ["GET", "HEAD", "DELETE", "OPTIONS"]],
  ["/s/unknown/comments/123", ["GET", "HEAD", "POST", "OPTIONS"]],
];
for (const [path, methods] of SHARE_CASES) {
  for (const method of methods) {
    await pair(`/s ${method} ${path}`, method, path, {
      expectStatus: 404,
      headers: method === "OPTIONS" ? { "Access-Control-Request-Headers": "Content-Type" } : {},
      extraCheck: (_ts, rs) => {
        assert.equal(rs.headers["access-control-allow-origin"], undefined, `no ACAO on ${method} ${path}`);
        assert.equal(rs.headers["access-control-allow-methods"], undefined, `no ACAM on ${method} ${path}`);
        assert.equal(rs.headers["cache-control"], "no-store");
        assert.equal(rs.headers["referrer-policy"], "no-referrer");
        assert.equal(rs.headers["x-robots-tag"], "noindex, nofollow");
        assert.equal(rs.headers["x-content-type-options"], "nosniff");
      },
    });
  }
}
console.log("DONE 3. /s/* unknown paths and wrong methods");

// ---------------------------------------------------------------------------
// 4. Missing /assets/ chunks and /monacoeditorwork/ (NEVER HTML shell)
// ---------------------------------------------------------------------------
for (const path of ["/assets/missing-chunk-00000000.js", "/assets/", "/monacoeditorwork/editor.worker.js"]) {
  for (const dest of [null, "document", "empty", "script", "worker"]) {
    const hdrs = dest ? { "Sec-Fetch-Dest": dest } : {};
    await pair(`missing asset GET ${path} dest=${dest}`, "GET", path, {
      headers: hdrs,
      expectStatus: 404,
      extraCheck: (_ts, rs) => {
        assert(!rs.text.includes("<html") && !rs.text.includes("<!doctype"), `HTML leaked for ${path}`);
        assert.equal(rs.text, "Not found");
      },
    });
  }
  await pair(`missing asset HEAD ${path}`, "HEAD", path, { expectStatus: 404 });
  await pair(`missing asset HEAD ${path} dest=document`, "HEAD", path, {
    headers: { "Sec-Fetch-Dest": "document" },
    expectStatus: 404,
  });
  await pair(`missing asset OPTIONS ${path}`, "OPTIONS", path, { expectStatus: 204 });
  for (const method of ["POST", "PUT", "DELETE", "PATCH"]) {
    await pair(`missing asset ${method} ${path}`, method, path, {
      expectStatus: 404,
      extraCheck: (_ts, rs) => assert.equal(rs.text, "404 Not Found"),
    });
  }
}
console.log("DONE 4. missing /assets/ and /monacoeditorwork/");

// ---------------------------------------------------------------------------
// 5. Existing static assets (/assets/<chunk>, /, /index.html, /sw.js if present)
// ---------------------------------------------------------------------------
const distWeb = "/oracle/dist/web";
const assetFiles = readdirSync(`${distWeb}/assets`).filter((f) => f.endsWith(".js"));
assert(assetFiles.length > 0, "expected at least one .js asset in dist/web/assets");
const sampleJs = assetFiles.find((f) => existsSync(`${distWeb}/assets/${f}.br`) && existsSync(`${distWeb}/assets/${f}.gz`)) ?? assetFiles[0];
const samplePath = `/assets/${sampleJs}`;

await pair(`existing asset plain GET ${samplePath}`, "GET", samplePath, { expectStatus: 200 });
await pair(`existing asset HEAD ${samplePath}`, "HEAD", samplePath, { expectStatus: 200 });
await pair(`existing asset OPTIONS ${samplePath}`, "OPTIONS", samplePath, { expectStatus: 204 });
for (const method of ["POST", "PUT", "DELETE", "PATCH"]) {
  await pair(`existing asset ${method} ${samplePath}`, method, samplePath, { expectStatus: 404 });
}
for (const ae of ["br", "gzip", "gzip, deflate, br", "br;q=0, gzip", "br;q=0, gzip;q=0"]) {
  await pair(`existing asset GET ${samplePath} AE=${ae}`, "GET", samplePath, {
    headers: { "Accept-Encoding": ae },
    expectStatus: 200,
    compareBytes: false,
    extraCheck: (ts, rs) => {
      assert.equal(rs.buf.equals(ts.buf), true, `encoded bytes must match for ${samplePath} AE=${ae}`);
      assert.equal(rs.headers["cache-control"], "public, max-age=31536000, immutable");
      assert.equal(rs.headers["etag"], undefined, "hashed /assets/ must not set ETag");
    },
  });
  await pair(`existing asset HEAD ${samplePath} AE=${ae}`, "HEAD", samplePath, {
    headers: { "Accept-Encoding": ae },
    expectStatus: 200,
  });
}

// Root `/` (SPA fallback: uncompressed index.html, obeys Sec-Fetch-Dest) and `/index.html` (static file)
await checkEtag304("root /", "/");
await pair("root HEAD /", "HEAD", "/", { expectStatus: 200 });
await pair("root OPTIONS /", "OPTIONS", "/", { expectStatus: 204 });
await pair("root POST /", "POST", "/", { expectStatus: 404 });
await pair("root GET / dest=script", "GET", "/", { headers: { "Sec-Fetch-Dest": "script" }, expectStatus: 404 });
await pair("root GET / AE=br (SPA fallback stays uncompressed)", "GET", "/", {
  headers: { "Accept-Encoding": "br" },
  expectStatus: 200,
  extraCheck: (_ts, rs) => assert.equal(rs.headers["content-encoding"], undefined),
});

await checkEtag304("/index.html", "/index.html");
await pair("HEAD /index.html", "HEAD", "/index.html", { expectStatus: 200 });
await pair("POST /index.html", "POST", "/index.html", { expectStatus: 404 });
await pair("OPTIONS /index.html", "OPTIONS", "/index.html", { expectStatus: 204 });
if (existsSync(`${distWeb}/index.html.br`)) {
  await checkEtag304("/index.html AE=br", "/index.html", { headers: { "Accept-Encoding": "br" } });
}
if (existsSync(`${distWeb}/sw.js`)) {
  await checkEtag304("/sw.js", "/sw.js");
  await pair("HEAD /sw.js", "HEAD", "/sw.js", { expectStatus: 200 });
  await pair("POST /sw.js", "POST", "/sw.js", { expectStatus: 404 });
}
console.log("DONE 5. existing static assets, precompressed variants, ETag 304, and non-GET 404");

// ---------------------------------------------------------------------------
// 6. Project routes ending in .js / .css: navigation vs subresource + HEAD/OPTIONS/POST
// ---------------------------------------------------------------------------
for (const spaPath of ["/project/demo/editor/src/main.js", "/project/demo/editor/src/styles.css", "/settings/general"]) {
  for (const dest of [null, "document", "empty"]) {
    await pair(`SPA GET ${spaPath} dest=${dest}`, "GET", spaPath, {
      headers: dest ? { "Sec-Fetch-Dest": dest } : {},
      expectStatus: 200,
    });
    await pair(`SPA HEAD ${spaPath} dest=${dest}`, "HEAD", spaPath, {
      headers: dest ? { "Sec-Fetch-Dest": dest } : {},
      expectStatus: 200,
    });
  }
  for (const dest of SUBRESOURCE_DESTS) {
    await pair(`SPA subresource GET ${spaPath} dest=${dest}`, "GET", spaPath, {
      headers: { "Sec-Fetch-Dest": dest },
      expectStatus: 404,
    });
    await pair(`SPA subresource HEAD ${spaPath} dest=${dest}`, "HEAD", spaPath, {
      headers: { "Sec-Fetch-Dest": dest },
      expectStatus: 404,
    });
  }
  await pair(`SPA OPTIONS ${spaPath}`, "OPTIONS", spaPath, { expectStatus: 204 });
  for (const method of ["POST", "PUT", "DELETE", "PATCH"]) {
    await pair(`SPA ${method} ${spaPath}`, method, spaPath, { expectStatus: 404 });
  }
}
await checkEtag304("SPA .js route ETag", "/project/demo/editor/src/main.js", { headers: { "Sec-Fetch-Dest": "document" } });
console.log("DONE 6. project routes ending in .js/.css");

// ---------------------------------------------------------------------------
// 7. Direct access to dist/web/design-share-page blocked
// ---------------------------------------------------------------------------
for (const path of [
  "/design-share-page/index.html",
  "/DESIGN-SHARE-PAGE/index.html",
  "//design-share-page/index.html",
]) {
  await pair(`guest-page block GET ${path}`, "GET", path, { expectStatus: 404 });
  await pair(`guest-page block HEAD ${path}`, "HEAD", path, { expectStatus: 404 });
  await pair(`guest-page block OPTIONS ${path}`, "OPTIONS", path, { expectStatus: 204 });
  await pair(`guest-page block POST ${path}`, "POST", path, { expectStatus: 404 });
}
const appShellHtml = readFileSync(`${distWeb}/index.html`, "utf8");
await pair("percent-encoded design-share-page never leaks guest HTML", "GET", "/%64esign-share-page/index.html", {
  expectStatus: 200,
  extraCheck: (_ts, rs) => assert.equal(rs.text, appShellHtml, "must serve app shell, not guest shell"),
});
console.log("DONE 7. design-share-page static isolation");

assert.equal(failures.length, 0, `${failures.length} paired checks failed:\n${failures.join("\n")}`);
console.log(`PASS sweep-fallback (${passed} paired checks, 0 failures)`);
