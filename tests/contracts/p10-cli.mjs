// Paired fixture: GET /api/cli/hello (public CLI identity proof, CORS null origin,
// browser/proxy header refusals, nonce validation, HMAC-SHA256 proof verification).
import { createHmac } from "node:crypto";
import { PORTS, call, check, finish, tokens } from "/contracts/basic-lib.mjs";

const validNonce = "aB3dE6gH9jK2mN5pQ8sT1vW4";

const compareHello = async (label, path, method = "GET", body = undefined, reqHeaders = {}) => {
  const [a, b] = [
    await call("ts", path, method, body, { login: false, headers: reqHeaders }),
    await call("rs", path, method, body, { login: false, headers: reqHeaders }),
  ];
  const view = (r) => ({
    status: r.status,
    acao: r.headers["access-control-allow-origin"] ?? null,
    body: r.body,
  });
  const [va, vb] = [view(a), view(b)];
  check(`${method} ${path} ${label} -> ${a.status}`, JSON.stringify(va) === JSON.stringify(vb), { ts: va, rs: vb });
  return [a, b];
};

// ---- nonce validation (no auth required)
for (const [label, qs] of [
  ["missing nonce", ""],
  ["empty nonce", "?nonce="],
  ["too short (15 chars)", "?nonce=" + "a".repeat(15)],
  ["too long (129 chars)", "?nonce=" + "a".repeat(129)],
  ["invalid chars (space)", "?nonce=aaaaaaaaaaaaaaaa%20b"],
  ["invalid chars (slash)", "?nonce=aaaaaaaaaaaaaaaa/b"],
  ["invalid chars (dot)", "?nonce=aaaaaaaaaaaaaaaa.b"],
]) {
  await compareHello(label, "/api/cli/hello" + qs);
}

// ---- browser header refusals
for (const [label, headers] of [
  ["Origin header", { Origin: "http://evil.example" }],
  ["Sec-Fetch-Mode header", { "Sec-Fetch-Mode": "cors" }],
  ["Sec-Fetch-Site header", { "Sec-Fetch-Site": "cross-site" }],
]) {
  await compareHello("refuses " + label, `/api/cli/hello?nonce=${validNonce}`, "GET", undefined, headers);
}

// ---- proxy / tunnel header refusals
for (const [label, headers] of [
  ["X-Forwarded-For", { "X-Forwarded-For": "1.2.3.4" }],
  ["X-Forwarded-Proto", { "X-Forwarded-Proto": "https" }],
  ["CF-Connecting-IP", { "CF-Connecting-IP": "1.2.3.4" }],
  ["CF-Ray", { "CF-Ray": "abc123" }],
  ["Tailscale-User-Login", { "Tailscale-User-Login": "alice@example.com" }],
  ["Forwarded", { Forwarded: "for=1.2.3.4" }],
  ["Via", { Via: "1.1 proxy" }],
  ["X-Real-IP", { "X-Real-IP": "1.2.3.4" }],
  ["True-Client-IP", { "True-Client-IP": "1.2.3.4" }],
  ["CDN-Loop", { "CDN-Loop": "cloudflare" }],
]) {
  await compareHello("refuses " + label, `/api/cli/hello?nonce=${validNonce}`, "GET", undefined, headers);
}

// ---- wrong methods (both unauthenticated and authenticated)
for (const method of ["POST", "PUT", "DELETE"]) {
  await compareHello(`wrong method ${method} (unauth)`, `/api/cli/hello?nonce=${validNonce}`, method, {});
  const [a, b] = [
    await call("ts", `/api/cli/hello?nonce=${validNonce}`, method, {}, { login: true }),
    await call("rs", `/api/cli/hello?nonce=${validNonce}`, method, {}, { login: true }),
  ];
  const view = (r) => ({ status: r.status, acao: r.headers["access-control-allow-origin"] ?? null, body: r.body });
  check(`${method} /api/cli/hello wrong method (authed) -> ${a.status}`, JSON.stringify(view(a)) === JSON.stringify(view(b)), { ts: view(a), rs: view(b) });
}

// ---- valid loopback request on both servers (16-char, 24-char, 128-char nonces)
for (const nonce of ["0123456789abcdef", validNonce, "A_z-09".repeat(21) + "ab"]) {
  for (const side of ["ts", "rs"]) {
    const health = await call(side, "/api/health", "GET", undefined, { login: false });
    const r = await call(side, `/api/cli/hello?nonce=${nonce}`, "GET", undefined, { login: false });
    const d = r.body?.data;
    const expectedProof = createHmac("sha256", tokens[side])
      .update(`${nonce}|${health.body.data.instanceId}|${PORTS[side]}`)
      .digest("hex");
    const expectedDb = side === "ts" ? "ppm.db" : "ppm-rs.db";
    check(
      `valid hello (${nonce.length} chars) on ${side}`,
      r.status === 200
        && r.headers["access-control-allow-origin"] === "null"
        && r.body.ok === true
        && d.instanceId === health.body.data.instanceId
        && d.dbFile === expectedDb
        && typeof d.version === "string" && d.version.length > 0
        && d.proof === expectedProof,
      { status: r.status, acao: r.headers["access-control-allow-origin"], data: d, expectedProof, expectedDb },
    );
  }
}

finish("p10-cli");
