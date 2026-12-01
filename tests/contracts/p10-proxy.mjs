// Paired contract fixture for /proxy (10 routes) + /api/settings/proxy requestCount.
// Uses synthetic loopback upstreams and synthetic keys only.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { call, check, compare, finish, PORTS } from "./basic-lib.mjs";

const PROXY_KEY = "ppm-proxy-synthetic-fixture-key-0001";
const KEY_VALID = "sk-ant-api03-synthetic-valid";
const KEY_RATELIMIT = "sk-ant-api03-synthetic-rate-limit";
const KEY_BADAUTH = "sk-ant-api03-synthetic-bad-auth";

async function proxyCall(side, path, method = "GET", body, headers = {}) {
  const init = { method, headers: { ...headers } };
  if (body !== undefined) {
    if (typeof body === "string") {
      init.body = body;
      if (!init.headers["Content-Type"] && !init.headers["content-type"]) {
        init.headers["Content-Type"] = "application/json";
      }
    } else {
      init.body = JSON.stringify(body);
      init.headers["Content-Type"] = "application/json";
    }
  }
  const r = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, init);
  const text = await r.text();
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = text;
  }
  return {
    status: r.status,
    contentType: (r.headers.get("content-type") ?? "").split(";")[0].trim(),
    retryAfter: r.headers.get("retry-after"),
    acao: r.headers.get("access-control-allow-origin"),
    acam: r.headers.get("access-control-allow-methods"),
    body: parsed,
  };
}

async function compareProxy(label, path, method = "GET", body, headers = {}, opts = {}) {
  const [ts, rs] = [
    await proxyCall("ts", path, method, body, headers),
    await proxyCall("rs", path, method, body, headers),
  ];
  const norm = opts.normalize ?? ((x) => x);
  const a = norm(ts);
  const b = norm(rs);
  if (opts.expectStatus !== undefined) {
    assert.equal(ts.status, opts.expectStatus, `${label}: ts expected ${opts.expectStatus}, got ${ts.status} (${JSON.stringify(ts.body)})`);
  }
  const ok = JSON.stringify(a) === JSON.stringify(b);
  check(`${method} ${path} ${label} -> ${ts.status}`, ok, ok ? undefined : { ts: a, rs: b });
  return [ts, rs];
}

function normAnthropicMsg(r) {
  if (typeof r.body !== "object" || !r.body || r.body.type !== "message") return r;
  return {
    ...r,
    body: {
      ...r.body,
      id: typeof r.body.id === "string" && r.body.id.startsWith("msg_") ? "msg_NORM" : r.body.id,
      usage: r.body.usage ? { input_tokens: typeof r.body.usage.input_tokens, output_tokens: typeof r.body.usage.output_tokens } : null,
    },
  };
}

function normOpenAiCompletion(r) {
  if (typeof r.body !== "object" || !r.body || r.body.object !== "chat.completion") return r;
  return {
    ...r,
    body: {
      ...r.body,
      id: typeof r.body.id === "string" && r.body.id.startsWith("chatcmpl-") ? "chatcmpl-NORM" : r.body.id,
      created: typeof r.body.created === "number" ? "TS" : r.body.created,
      usage: r.body.usage
        ? {
            prompt_tokens: typeof r.body.usage.prompt_tokens,
            completion_tokens: typeof r.body.usage.completion_tokens,
            total_tokens: typeof r.body.usage.total_tokens,
          }
        : null,
    },
  };
}

function normAnthropicSse(text) {
  return text
    .replace(/msg_[a-zA-Z0-9_-]+/g, "msg_NORM")
    .replace(/"input_tokens":\d+/g, '"input_tokens":N')
    .replace(/"output_tokens":\d+/g, '"output_tokens":N');
}

function normOpenAiSse(text) {
  return text
    .replace(/chatcmpl-[a-zA-Z0-9_-]+/g, "chatcmpl-NORM")
    .replace(/"created":\d+/g, '"created":N');
}

async function readStreamWithTimings(side, path, body, headers, marker1, marker2) {
  const r = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
  const reader = r.body.getReader();
  const dec = new TextDecoder();
  let full = "";
  let t1 = null;
  let t2 = null;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    full += dec.decode(value, { stream: true });
    const now = performance.now();
    if (t1 === null && full.includes(marker1)) t1 = now;
    if (t2 === null && full.includes(marker2)) t2 = now;
  }
  full += dec.decode();
  return {
    status: r.status,
    contentType: (r.headers.get("content-type") ?? "").split(";")[0].trim(),
    text: full,
    gapMs: t1 !== null && t2 !== null ? t2 - t1 : -1,
  };
}

// 1. Route 1: OPTIONS preflight on /proxy/*
await compareProxy("CORS preflight on /proxy/v1/messages", "/proxy/v1/messages", "OPTIONS", undefined, {
  Origin: "http://example.invalid",
  "Access-Control-Request-Method": "POST",
  "Access-Control-Request-Headers": "x-api-key, content-type",
}, { expectStatus: 204 });

// 2. Disabled proxy returns 503 on all forwarding routes, while /proxy/stats still checks auth only
const authHdr = { Authorization: `Bearer ${PROXY_KEY}` };
const xKeyHdr = { "x-api-key": PROXY_KEY };
await compareProxy("messages disabled", "/proxy/v1/messages", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 503 });
await compareProxy("count_tokens disabled", "/proxy/v1/messages/count_tokens", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 503 });
await compareProxy("openai chat disabled", "/proxy/v1/chat/completions", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 503 });
await compareProxy("provider messages disabled", "/proxy/claude/v1/messages", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 503 });
await compareProxy("provider chat disabled", "/proxy/claude/v1/chat/completions", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 503 });
await compareProxy("provider models disabled", "/proxy/claude/v1/models", "GET", undefined, authHdr, { expectStatus: 503 });
await compareProxy("provider images gen disabled", "/proxy/claude/v1/images/generations", "POST", { prompt: "cat" }, authHdr, { expectStatus: 503 });
await compareProxy("provider images edit disabled", "/proxy/claude/v1/images/edits", "POST", { prompt: "cat" }, authHdr, { expectStatus: 503 });

// Set proxy auth key while still disabled -> /proxy/stats works with valid key, fails 401 with bad key
await compare("set proxy auth key while disabled", "/api/settings/proxy", "PUT", { enabled: false, authKey: PROXY_KEY }, { expectStatus: 200 });
await compareProxy("stats bad auth while disabled", "/proxy/stats", "GET", undefined, { Authorization: "Bearer wrong-key" }, { expectStatus: 401 });
await compareProxy("stats valid auth while disabled", "/proxy/stats", "GET", undefined, authHdr, { expectStatus: 200 });

// 3. Enable proxy -> verify auth enforcement (missing/wrong -> 401) and both auth header forms
await compare("enable proxy", "/api/settings/proxy", "PUT", { enabled: true }, { expectStatus: 200 });
await compareProxy("messages missing auth", "/proxy/v1/messages", "POST", { messages: [] }, {}, { expectStatus: 401 });
await compareProxy("messages wrong auth", "/proxy/v1/messages", "POST", { messages: [] }, { "x-api-key": "wrong" }, { expectStatus: 401 });
await compareProxy("openai chat missing auth", "/proxy/v1/chat/completions", "POST", { messages: [] }, {}, { expectStatus: 401 });
await compareProxy("provider models missing auth", "/proxy/claude/v1/models", "GET", undefined, {}, { expectStatus: 401 });

// 4. No active Claude account -> 401 on account-backed routes
await compareProxy("messages no active account", "/proxy/v1/messages", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 401 });
await compareProxy("count_tokens no active account", "/proxy/v1/messages/count_tokens", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, xKeyHdr, { expectStatus: 401 });
await compareProxy("openai chat no active account", "/proxy/v1/chat/completions", "POST", { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 401 });

// 5. Add synthetic Claude API-key account and test direct HTTP forwarding (non-streaming + incremental streaming + count_tokens)
async function addAccount(side, label, apiKey) {
  const r = await call(side, "/api/accounts", "POST", {
    email: `${label}@example.invalid`,
    label,
    apiKey,
  });
  assert.equal(r.status, 200, `${side} addAccount ${label}: ${JSON.stringify(r.body)}`);
  return r.body.data.id;
}
const validIds = { ts: await addAccount("ts", "valid-api", KEY_VALID), rs: await addAccount("rs", "valid-api", KEY_VALID) };

await compareProxy(
  "direct forward non-streaming JSON + auth stripping + anthropic-version",
  "/proxy/v1/messages",
  "POST",
  { model: "claude-sonnet-4-6", max_tokens: 32, messages: [{ role: "user", content: "hello" }] },
  { ...authHdr, "anthropic-version": "2023-06-01" },
  { expectStatus: 200 },
);

// Incremental streaming check on direct forward POST /proxy/v1/messages
const [directStreamTs, directStreamRs] = [
  await readStreamWithTimings(
    "ts",
    "/proxy/v1/messages",
    { model: "claude-sonnet-4-6", max_tokens: 32, stream: true, messages: [{ role: "user", content: "stream me" }] },
    xKeyHdr,
    "chunk-one-",
    "chunk-two",
  ),
  await readStreamWithTimings(
    "rs",
    "/proxy/v1/messages",
    { model: "claude-sonnet-4-6", max_tokens: 32, stream: true, messages: [{ role: "user", content: "stream me" }] },
    xKeyHdr,
    "chunk-one-",
    "chunk-two",
  ),
];
check(
  "POST /proxy/v1/messages direct SSE matches TS==Rust",
  directStreamTs.status === 200 && directStreamRs.status === 200
    && directStreamTs.contentType === "text/event-stream" && directStreamRs.contentType === "text/event-stream"
    && directStreamTs.text === directStreamRs.text,
  { tsStatus: directStreamTs.status, rsStatus: directStreamRs.status },
);
check(
  "POST /proxy/v1/messages streams incrementally (not buffered to EOF)",
  directStreamTs.gapMs >= 150 && directStreamRs.gapMs >= 150,
  { tsGapMs: Math.round(directStreamTs.gapMs), rsGapMs: Math.round(directStreamRs.gapMs) },
);

// Route 3: POST /proxy/v1/messages/count_tokens
await compareProxy(
  "count_tokens direct forward",
  "/proxy/v1/messages/count_tokens",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "count me" }] },
  authHdr,
  { expectStatus: 200 },
);

// Route 4: POST /proxy/v1/chat/completions (non-streaming + streaming via Claude CLI bridge)
await compareProxy(
  "openai chat completions invalid json",
  "/proxy/v1/chat/completions",
  "POST",
  "{not-json",
  authHdr,
  {
    expectStatus: 502,
    normalize: (r) => ({
      ...r,
      body: r.body?.error ? { error: { type: r.body.error.type, hasMessage: typeof r.body.error.message === "string" && r.body.error.message.length > 0 } } : r.body,
    }),
  },
);
await compareProxy(
  "openai chat completions non-streaming",
  "/proxy/v1/chat/completions",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "say ok" }] },
  authHdr,
  { expectStatus: 200, normalize: normOpenAiCompletion },
);
const [oaiStreamTs, oaiStreamRs] = [
  await readStreamWithTimings(
    "ts",
    "/proxy/v1/chat/completions",
    { model: "claude-sonnet-4-6", stream: true, messages: [{ role: "user", content: "stream-slow please" }] },
    authHdr,
    "agent-part1-",
    "agent-part2",
  ),
  await readStreamWithTimings(
    "rs",
    "/proxy/v1/chat/completions",
    { model: "claude-sonnet-4-6", stream: true, messages: [{ role: "user", content: "stream-slow please" }] },
    authHdr,
    "agent-part1-",
    "agent-part2",
  ),
];
check(
  "POST /proxy/v1/chat/completions SSE matches TS==Rust and streams incrementally",
  oaiStreamTs.status === 200 && oaiStreamRs.status === 200
    && normOpenAiSse(oaiStreamTs.text) === normOpenAiSse(oaiStreamRs.text)
    && oaiStreamTs.gapMs >= 120 && oaiStreamRs.gapMs >= 120,
  { tsGap: Math.round(oaiStreamTs.gapMs), rsGap: Math.round(oaiStreamRs.gapMs), ts: normOpenAiSse(oaiStreamTs.text), rs: normOpenAiSse(oaiStreamRs.text) },
);

// 6. Upstream 429 rate-limit cooldown + 401 auth disable side effects
await compare("enable account cooldown", "/api/accounts/settings", "PUT", { cooldownEnabled: true }, { expectStatus: 200 });
// Temporarily disable valid account so the 429 account is picked
for (const side of ["ts", "rs"]) {
  assert.equal((await call(side, `/api/accounts/${validIds[side]}`, "PATCH", { status: "disabled" })).status, 200);
}
const rlIds = { ts: await addAccount("ts", "rl-api", KEY_RATELIMIT), rs: await addAccount("rs", "rl-api", KEY_RATELIMIT) };
await compareProxy(
  "direct forward 429 rate limit",
  "/proxy/v1/messages",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "rl" }] },
  authHdr,
  { expectStatus: 429 },
);
for (const side of ["ts", "rs"]) {
  const list = (await call(side, "/api/accounts", "GET")).body.data;
  const acct = list.find((a) => a.id === rlIds[side]);
  check(`${side} 429 puts account in cooldown`, acct?.status === "cooldown" && acct?.cooldownUntil > 0, acct);
  assert.equal((await call(side, `/api/accounts/${rlIds[side]}`, "DELETE")).status, 200);
}

const badIds = { ts: await addAccount("ts", "badauth-api", KEY_BADAUTH), rs: await addAccount("rs", "badauth-api", KEY_BADAUTH) };
await compareProxy(
  "direct forward 401 auth error",
  "/proxy/v1/messages",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "autherr" }] },
  authHdr,
  { expectStatus: 401 },
);
for (const side of ["ts", "rs"]) {
  const list = (await call(side, "/api/accounts", "GET")).body.data;
  const acct = list.find((a) => a.id === badIds[side]);
  check(`${side} 401 puts account in cooldown`, acct?.status === "cooldown" && acct?.cooldownUntil > 0, acct);
  assert.equal((await call(side, `/api/accounts/${badIds[side]}`, "DELETE")).status, 200);
  assert.equal((await call(side, `/api/accounts/${validIds[side]}`, "PATCH", { status: "active" })).status, 200);
}

// 7. Provider-scoped routes (/proxy/:provider/v1/*)
// Route 9: GET /proxy/:provider/v1/models
await compareProxy("unknown provider models", "/proxy/unknown/v1/models", "GET", undefined, authHdr, { expectStatus: 404 });
await compareProxy("mock provider models", "/proxy/mock/v1/models", "GET", undefined, authHdr, { expectStatus: 404 });
await compareProxy("claude provider models", "/proxy/claude/v1/models", "GET", undefined, authHdr, { expectStatus: 200 });

// Route 5: POST /proxy/:provider/v1/messages
await compareProxy("unknown provider messages", "/proxy/unknown/v1/messages", "POST", { messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 404 });
await compareProxy("mock provider messages", "/proxy/mock/v1/messages", "POST", { messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 404 });
await compareProxy("claude provider messages invalid json", "/proxy/claude/v1/messages", "POST", "{bad", authHdr, { expectStatus: 400 });
await compareProxy(
  "claude provider messages unsupported image block",
  "/proxy/claude/v1/messages",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: [{ type: "image", source: {} }] }] },
  authHdr,
  { expectStatus: 400 },
);
await compareProxy(
  "claude provider messages non-streaming",
  "/proxy/claude/v1/messages",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hello agent" }] },
  authHdr,
  { expectStatus: 200, normalize: normAnthropicMsg },
);
const [agMsgStreamTs, agMsgStreamRs] = [
  await readStreamWithTimings(
    "ts",
    "/proxy/claude/v1/messages",
    { model: "claude-sonnet-4-6", stream: true, messages: [{ role: "user", content: "stream-slow msg" }] },
    authHdr,
    "agent-part1-",
    "agent-part2",
  ),
  await readStreamWithTimings(
    "rs",
    "/proxy/claude/v1/messages",
    { model: "claude-sonnet-4-6", stream: true, messages: [{ role: "user", content: "stream-slow msg" }] },
    authHdr,
    "agent-part1-",
    "agent-part2",
  ),
];
check(
  "POST /proxy/claude/v1/messages SSE matches TS==Rust and streams incrementally",
  agMsgStreamTs.status === 200 && agMsgStreamRs.status === 200
    && normAnthropicSse(agMsgStreamTs.text) === normAnthropicSse(agMsgStreamRs.text)
    && agMsgStreamTs.gapMs >= 120 && agMsgStreamRs.gapMs >= 120,
  { tsGap: Math.round(agMsgStreamTs.gapMs), rsGap: Math.round(agMsgStreamRs.gapMs), ts: normAnthropicSse(agMsgStreamTs.text), rs: normAnthropicSse(agMsgStreamRs.text) },
);

// Route 6: POST /proxy/:provider/v1/chat/completions
await compareProxy("unknown provider chat", "/proxy/unknown/v1/chat/completions", "POST", { messages: [{ role: "user", content: "hi" }] }, authHdr, { expectStatus: 404 });
await compareProxy("claude provider chat invalid json", "/proxy/claude/v1/chat/completions", "POST", "{bad", authHdr, { expectStatus: 400 });
await compareProxy(
  "claude provider chat unsupported audio block",
  "/proxy/claude/v1/chat/completions",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: [{ type: "input_audio" }] }] },
  authHdr,
  { expectStatus: 400 },
);
await compareProxy(
  "claude provider chat remote image_url refused",
  "/proxy/claude/v1/chat/completions",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: [{ type: "image_url", image_url: { url: "https://example.invalid/a.png" } }] }] },
  authHdr,
  { expectStatus: 400 },
);
await compareProxy(
  "claude provider chat non-streaming",
  "/proxy/claude/v1/chat/completions",
  "POST",
  { model: "claude-sonnet-4-6", messages: [{ role: "user", content: "hello chat" }] },
  authHdr,
  { expectStatus: 200, normalize: normOpenAiCompletion },
);
const [agChatStreamTs, agChatStreamRs] = [
  await readStreamWithTimings(
    "ts",
    "/proxy/claude/v1/chat/completions",
    { model: "claude-sonnet-4-6", stream: true, messages: [{ role: "user", content: "stream-slow chat" }] },
    authHdr,
    "agent-part1-",
    "agent-part2",
  ),
  await readStreamWithTimings(
    "rs",
    "/proxy/claude/v1/chat/completions",
    { model: "claude-sonnet-4-6", stream: true, messages: [{ role: "user", content: "stream-slow chat" }] },
    authHdr,
    "agent-part1-",
    "agent-part2",
  ),
];
check(
  "POST /proxy/claude/v1/chat/completions SSE matches TS==Rust and streams incrementally",
  agChatStreamTs.status === 200 && agChatStreamRs.status === 200
    && normOpenAiSse(agChatStreamTs.text) === normOpenAiSse(agChatStreamRs.text)
    && agChatStreamTs.gapMs >= 120 && agChatStreamRs.gapMs >= 120,
  { tsGap: Math.round(agChatStreamTs.gapMs), rsGap: Math.round(agChatStreamRs.gapMs) },
);

// Routes 7 & 8: POST /proxy/:provider/v1/images/generations & edits
await compareProxy("unknown provider images gen", "/proxy/unknown/v1/images/generations", "POST", { prompt: "cat" }, authHdr, { expectStatus: 404 });
await compareProxy("claude images gen unsupported", "/proxy/claude/v1/images/generations", "POST", { prompt: "cat" }, authHdr, { expectStatus: 400 });
await compareProxy("claude images gen invalid json", "/proxy/claude/v1/images/generations", "POST", "{bad", authHdr, { expectStatus: 400 });
await compareProxy("unknown provider images edit", "/proxy/unknown/v1/images/edits", "POST", { prompt: "cat" }, authHdr, { expectStatus: 404 });
await compareProxy("claude images edit unsupported", "/proxy/claude/v1/images/edits", "POST", { prompt: "cat" }, authHdr, { expectStatus: 400 });
await compareProxy("claude images edit invalid json", "/proxy/claude/v1/images/edits", "POST", "{bad", authHdr, { expectStatus: 400 });

// Route 10: GET /proxy/stats + /api/settings/proxy requestCount parity
const [statsTs, statsRs] = await compareProxy("stats after traffic", "/proxy/stats", "GET", undefined, authHdr, { expectStatus: 200 });
check("stats recorded requests > 0", statsRs.body.total > 0 && statsRs.body.requestCount > 0, statsRs.body);
const [cfgTs, cfgRs] = await compare("settings/proxy reflects live requestCount", "/api/settings/proxy", "GET", undefined, { expectStatus: 200 });
check(
  "settings/proxy requestCount equals /proxy/stats requestCount on both",
  cfgTs.body.data.requestCount === statsTs.body.requestCount && cfgRs.body.data.requestCount === statsRs.body.requestCount,
  { ts: [cfgTs.body.data.requestCount, statsTs.body.requestCount], rs: [cfgRs.body.data.requestCount, statsRs.body.requestCount] },
);

// Log redaction check: neither server log contains proxy auth key or synthetic upstream API keys
const secrets = [PROXY_KEY, KEY_VALID, KEY_RATELIMIT, KEY_BADAUTH];
for (const [label, file] of [["ts log", "/scratch/reference.log"], ["rs log", "/scratch/rust.log"]]) {
  const txt = readFileSync(file, "utf8");
  check(`no secret key leaked in ${label}`, secrets.every((s) => !txt.includes(s)), label);
}

finish("p10-proxy");
