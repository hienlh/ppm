// Paired contract fixture for /api/speech/* (all 11 routes).
// Uses fake whisper-cli, fake ffmpeg, and fake claude CLI inside isolated scratch homes.
import assert from "node:assert/strict";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, truncateSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { call, check, compare, finish, HOMES, PORTS, tokens } from "./basic-lib.mjs";

async function waitReady(label, url, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = "not ready";
  while (Date.now() < deadline) {
    try {
      const r = await fetch(url);
      if (r.ok) return;
      lastErr = `HTTP ${r.status}`;
    } catch (e) {
      lastErr = String(e?.message ?? e);
    }
    await Bun.sleep(50);
  }
  throw new Error(`${label} failed to become ready: ${lastErr}`);
}
await Promise.all([
  waitReady("ts server", `http://127.0.0.1:${PORTS.ts}/api/health`),
  waitReady("rs server", `http://127.0.0.1:${PORTS.rs}/api/health`),
]);

function makeWav(markerText = "", durationSec = 1) {
  const rate = 16_000;
  const tag = Buffer.from(markerText, "utf8");
  const dataLen = Math.max(rate * 2 * durationSec, tag.length + (tag.length % 2));
  const buf = Buffer.alloc(44 + dataLen);
  buf.write("RIFF", 0);
  buf.writeUInt32LE(36 + dataLen, 4);
  buf.write("WAVE", 8);
  buf.write("fmt ", 12);
  buf.writeUInt32LE(16, 16);
  buf.writeUInt16LE(1, 20);
  buf.writeUInt16LE(1, 22);
  buf.writeUInt32LE(rate, 24);
  buf.writeUInt32LE(rate * 2, 28);
  buf.writeUInt16LE(2, 32);
  buf.writeUInt16LE(16, 34);
  buf.write("data", 36);
  buf.writeUInt32LE(dataLen, 40);
  tag.copy(buf, 44);
  return buf;
}

// Over-long WAV header (reports 130s in data chunk size, actual bytes stay small — wait:
// wavDurationSec caps data size by buffer length, so pass real 126s buffer ~4MB!).
function makeOverlongWav() {
  const rate = 16_000;
  const dataLen = rate * 2 * 126; // 126s > 125s limit (~4.03 MB)
  const buf = Buffer.alloc(44 + dataLen);
  buf.write("RIFF", 0);
  buf.writeUInt32LE(36 + dataLen, 4);
  buf.write("WAVE", 8);
  buf.write("fmt ", 12);
  buf.writeUInt32LE(16, 16);
  buf.writeUInt16LE(1, 20);
  buf.writeUInt16LE(1, 22);
  buf.writeUInt32LE(rate, 24);
  buf.writeUInt32LE(rate * 2, 28);
  buf.writeUInt16LE(2, 32);
  buf.writeUInt16LE(16, 34);
  buf.write("data", 36);
  buf.writeUInt32LE(dataLen, 40);
  return buf;
}

async function rawCall(side, path, method, body, headers = {}) {
  const r = await fetch(`http://127.0.0.1:${PORTS[side]}${path}`, {
    method,
    headers: { Authorization: `Bearer ${tokens[side]}`, ...headers },
    body,
  });
  const text = await r.text();
  let parsed = text;
  try { parsed = JSON.parse(text); } catch {}
  return { status: r.status, body: parsed };
}

function normStatus(r) {
  const b = structuredClone(r.body);
  if (b?.data) {
    if (b.data.binary?.path) {
      b.data.binary.path = b.data.binary.path.replace(/^\/scratch\/(reference|rust)\//, "/scratch/SIDE/");
    }
    if (b.data.gpu) {
      if (b.data.gpu.checkedAt) b.data.gpu.checkedAt = "TS";
      if (b.data.gpu.lastFailure?.at) b.data.gpu.lastFailure.at = "TS";
    }
  }
  return { status: r.status, body: b };
}

function normMs(r) {
  const b = structuredClone(r.body);
  if (b?.data) {
    for (const k of ["ms", "convertMs", "transcribeMs", "cleanupMs", "receiveMs", "serverMs"]) {
      if (typeof b.data[k] === "number") b.data[k] = "MS";
    }
    if (Array.isArray(b.data.learned)) {
      b.data.learned = b.data.learned.map((l) => ({ ...l, at: l.at ? "TS" : l.at }));
    }
  }
  return { status: r.status, body: b };
}

async function compareRaw(label, path, method, makeBody, headers = {}, norm = (x) => x, expectStatus) {
  const [ts, rs] = await Promise.all([
    rawCall("ts", path, method, makeBody(), headers),
    rawCall("rs", path, method, makeBody(), headers),
  ]);
  const a = norm(ts);
  const b = norm(rs);
  const statusOk = expectStatus === undefined || (a.status === expectStatus && b.status === expectStatus);
  check(label, statusOk && JSON.stringify(a) === JSON.stringify(b), { ts: a, rs: b });
  return [ts, rs];
}

// Setup a project on both servers
for (const side of ["ts", "rs"]) {
  const dir = `/scratch/speech-proj-${side}`;
  mkdirSync(dir, { recursive: true });
  const r = await call(side, "/api/projects", "POST", { name: "voicedemo", path: dir });
  assert.equal(r.status, 201);
}

// 1. Uninstalled status & refusals across routes
await compare("GET /api/speech/status uninstalled", "/api/speech/status", "GET", undefined, {
  expectStatus: 200,
  normalize: normStatus,
});
await compare("POST /api/speech/install invalid build -> 400", "/api/speech/install", "POST", { build: "vulkan" }, { expectStatus: 400 });
await compare("POST /api/speech/install cuda unavailable on linux -> 409", "/api/speech/install", "POST", { build: "cuda" }, { expectStatus: 409 });
await compare("POST /api/speech/install unknown model -> 409", "/api/speech/install", "POST", { model: "nonexistent-model" }, { expectStatus: 409 });
await compare("POST /api/speech/gpu invalid useGpu -> 400", "/api/speech/gpu", "POST", { useGpu: "yes" }, { expectStatus: 400 });
await compare("POST /api/speech/gpu toggle false", "/api/speech/gpu", "POST", { useGpu: false }, { expectStatus: 200, normalize: normStatus });
await compare("POST /api/speech/gpu toggle true", "/api/speech/gpu", "POST", { useGpu: true }, { expectStatus: 200, normalize: normStatus });
await compare("POST /api/speech/gpu/check uninstalled -> 409", "/api/speech/gpu/check", "POST", {}, { expectStatus: 409 });
await compare("POST /api/speech/uninstall when clean", "/api/speech/uninstall", "POST", {}, { expectStatus: 200, normalize: normStatus });

// /test & /transcribe validation + uninstalled refusals
await compareRaw("POST /api/speech/test invalid lang -> 400", "/api/speech/test?lang=english", "POST", () => makeWav(), {}, (x) => x, 400);
await compareRaw("POST /api/speech/test invalid device -> 400", "/api/speech/test?lang=en&device=tpu", "POST", () => makeWav(), {}, (x) => x, 400);
await compareRaw("POST /api/speech/test empty audio -> 400", "/api/speech/test?lang=en", "POST", () => new Uint8Array(0), {}, (x) => x, 400);
await compareRaw("POST /api/speech/test oversize -> 413", "/api/speech/test?lang=en", "POST", () => new Uint8Array(1_100_001), {}, (x) => x, 413);
await compareRaw("POST /api/speech/test uninstalled -> 409", "/api/speech/test?lang=en", "POST", () => makeWav(), {}, (x) => x, 409);

await compareRaw("POST /api/speech/transcribe invalid lang -> 400", "/api/speech/transcribe?lang=123", "POST", () => makeWav(), {}, (x) => x, 400);
await compareRaw("POST /api/speech/transcribe empty audio -> 400", "/api/speech/transcribe?lang=vi", "POST", () => new Uint8Array(0), {}, (x) => x, 400);
await compareRaw("POST /api/speech/transcribe uninstalled -> 409", "/api/speech/transcribe?lang=vi", "POST", () => makeWav(), {}, (x) => x, 409);

// /voice-message & /voice-learn refused when voice messages are turned off
await compare("POST /api/speech/voice-message when off -> 409", "/api/speech/voice-message", "POST", {}, { expectStatus: 409 });
await compare("POST /api/speech/voice-learn when off -> 409", "/api/speech/voice-learn", "POST", { project: "voicedemo", before: "a", after: "b" }, { expectStatus: 409 });

// Enable voice messages & verify voice-settings reports whisperReady: false
await compare(
  "PUT /api/speech/voice-settings enable + project words",
  "/api/speech/voice-settings",
  "PUT",
  {
    enabled: true,
    project: "voicedemo",
    projectWords: ["AlphaTerm", "BetaTerm", "GammaTerm", "DeltaTerm", "EpsilonTerm"],
    transcriptFix: { composer: "hints", telegram: "hints" },
  },
  { expectStatus: 200 },
);

// Voice-message validation errors while enabled & whisper not installed
await compare("POST /api/speech/voice-message non-multipart -> 400", "/api/speech/voice-message", "POST", { bad: true }, { expectStatus: 400 });
await compareRaw(
  "POST /api/speech/voice-message missing audio -> 400",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("project", "voicedemo"); return fd; },
  {},
  (x) => x,
  400,
);
await compareRaw(
  "POST /api/speech/voice-message string audio (not file) -> 400",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", "not-a-file"); fd.append("project", "voicedemo"); return fd; },
  {},
  (x) => x,
  400,
);
await compareRaw(
  "POST /api/speech/voice-message missing project -> 400",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav()], { type: "audio/wav" }), "a.wav"); return fd; },
  {},
  (x) => x,
  400,
);
await compareRaw(
  "POST /api/speech/voice-message uninstalled -> 409 whisper_missing",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav()], { type: "audio/wav" }), "a.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  (x) => x,
  409,
);

// 2. Stage bundled CPU Whisper binary + base model + VAD in both scratch homes
function stageWhisper(cuda = false) {
  for (const side of ["ts", "rs"]) {
    const binDir = join(HOMES[side], "whisper", "bin", "whisper-bin-ubuntu-x64");
    const modelDir = join(HOMES[side], "whisper", "models");
    mkdirSync(binDir, { recursive: true });
    mkdirSync(modelDir, { recursive: true });
    const binPath = join(binDir, "whisper-cli");
    copyFileSync("/contracts/speech-fixture-whisper.py", binPath);
    chmodSync(binPath, 0o755);
    const cudaLib = join(binDir, "libggml-cuda.so");
    if (cuda) writeFileSync(cudaLib, "fake-cuda");
    else if (existsSync(cudaLib)) rmSync(cudaLib, { force: true });
    writeFileSync(join(modelDir, "ggml-base-q5_1.bin"), "fake-base-model");
    writeFileSync(join(modelDir, "ggml-silero-v5.1.2.bin"), "fake-vad-model");
  }
}
stageWhisper(false);

await compare("GET /api/speech/status ready (bundled CPU)", "/api/speech/status", "GET", undefined, {
  expectStatus: 200,
  normalize: normStatus,
});
await compare("GET /api/speech/voice-settings shows whisperReady: true", "/api/speech/voice-settings?project=voicedemo", "GET", undefined, {
  expectStatus: 200,
});

// /test and /transcribe on bundled CPU build
await compareRaw("POST /api/speech/test default on CPU", "/api/speech/test?lang=en&device=default", "POST", () => makeWav("NORMAL"), {}, normMs, 200);
await compareRaw("POST /api/speech/test device=cpu", "/api/speech/test?lang=en&device=cpu", "POST", () => makeWav("NORMAL"), {}, normMs, 200);
await compareRaw("POST /api/speech/transcribe filters hallucinations", "/api/speech/transcribe?lang=vi", "POST", () => makeWav("HALLUCINATE"), {}, normMs, 200);
await compareRaw("POST /api/speech/transcribe hard fail -> 500", "/api/speech/transcribe?lang=vi", "POST", () => makeWav("HARD_FAIL"), {}, (x) => x, 500);

// 3. Stage CUDA lib beside binary -> probe detects CUDA0 + GPU run + GPU fallback to CPU recording lastFailure!
stageWhisper(true);
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/speech/gpu/check", "POST", {});
  assert.equal(r.status, 200);
}
async function waitProbeDone(side) {
  for (let i = 0; i < 60; i++) {
    const r = await call(side, "/api/speech/status", "GET");
    if (r.body?.data?.gpu?.probing === false && r.body?.data?.gpu?.backend === "cuda") return r;
    await Bun.sleep(50);
  }
  throw new Error(`${side}: gpu probe did not complete`);
}
const [cudaStTs, cudaStRs] = await Promise.all([waitProbeDone("ts"), waitProbeDone("rs")]);
check(
  "POST /api/speech/gpu/check probes CUDA0 backend + Fake RTX 4090 TS==Rust",
  JSON.stringify(normStatus(cudaStTs)) === JSON.stringify(normStatus(cudaStRs))
    && cudaStRs.body.data.gpu.backend === "cuda"
    && cudaStRs.body.data.gpu.device === "Fake RTX 4090",
  { ts: normStatus(cudaStTs), rs: normStatus(cudaStRs) },
);

await compareRaw("POST /api/speech/test runs on GPU (ranOn=gpu, device=Fake RTX 4090)", "/api/speech/test?lang=en&device=default", "POST", () => makeWav("NORMAL"), {}, normMs, 200);
await compareRaw("POST /api/speech/test GPU fails -> CPU fallback (fellBack=true)", "/api/speech/test?lang=en&device=default", "POST", () => makeWav("GPU_FAIL_ONCE"), {}, normMs, 200);
await compare("GET /api/speech/status records GPU lastFailure TS==Rust", "/api/speech/status", "GET", undefined, {
  expectStatus: 200,
  normalize: normStatus,
});
// Turn useGpu off -> /test uses -ng directly without GPU error
await compare("POST /api/speech/gpu disable GPU", "/api/speech/gpu", "POST", { useGpu: false }, { expectStatus: 200, normalize: normStatus });
await compareRaw("POST /api/speech/test with useGpu=false passes -ng directly", "/api/speech/test?lang=en&device=default", "POST", () => makeWav("GPU_FAIL_ONCE"), {}, normMs, 200);
await compare("POST /api/speech/gpu re-enable GPU", "/api/speech/gpu", "POST", { useGpu: true }, { expectStatus: 200, normalize: normStatus });

// 4. POST /api/speech/voice-message (hints mode, prompt echo, ffmpeg convert, bad audio, haiku cleanup, rewrite guard)
await compareRaw(
  "POST /api/speech/voice-message unknown project -> 400",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav()], { type: "audio/wav" }), "a.wav"); fd.append("project", "no-such-proj"); return fd; },
  {},
  (x) => x,
  400,
);
await compareRaw(
  "POST /api/speech/voice-message empty wav file -> 400 empty_audio",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([], { type: "audio/wav" }), "empty.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  (x) => x,
  400,
);
const overlong = makeOverlongWav();
await compareRaw(
  "POST /api/speech/voice-message >125s wav -> 400 too_long",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([overlong], { type: "audio/wav" }), "long.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  (x) => x,
  400,
);
await compareRaw(
  "POST /api/speech/voice-message hints mode with vocabulary + carry prompt",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HINTS_CHECK")], { type: "audio/wav" }), "h.wav"); fd.append("project", "voicedemo"); fd.append("lang", "en"); return fd; },
  {},
  normMs,
  200,
);
await compareRaw(
  "POST /api/speech/voice-message filters prompt echo to empty",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("PROMPT_ECHO")], { type: "audio/wav" }), "e.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);
await compareRaw(
  "POST /api/speech/voice-message converts non-WAV via ffmpeg",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([Buffer.from("OGG_FAKE_HINTS_CHECK")], { type: "audio/ogg" }), "note.ogg"); fd.append("project", "voicedemo"); fd.append("lang", "vi"); return fd; },
  {},
  normMs,
  200,
);
await compareRaw(
  "POST /api/speech/voice-message unreadable non-WAV -> 422",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([Buffer.from("BAD_AUDIO_BYTES")], { type: "audio/ogg" }), "bad.ogg"); fd.append("project", "voicedemo"); return fd; },
  {},
  (x) => x,
  422,
);

// Enroll a synthetic managed Claude account for Haiku cleanup + learn!
const speechAccts = {};
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/accounts", "POST", {
    apiKey: "fixture-speech-claude",
    label: "SpeechClaude",
  });
  assert.equal(r.status, 200, `${side} add managed account failed: ${JSON.stringify(r)}`);
  speechAccts[side] = r.body.data.id;
}

// Switch composer to Haiku cleanup mode
await compare(
  "PUT /api/speech/voice-settings switch composer to haiku",
  "/api/speech/voice-settings",
  "PUT",
  { transcriptFix: { composer: "haiku" } },
  { expectStatus: 200 },
);
await compareRaw(
  "POST /api/speech/voice-message haiku cleanup via managed account fixes + cleaned=true",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_TIDY")], { type: "audio/wav" }), "t.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);
// Passing sessionId + providerId feeds the session's recent messages (and CLAUDE.md digest) into Haiku cleanup context.
const ctxSid = "11111111-1111-4111-8111-111111111111";
for (const side of ["ts", "rs"]) {
  const projDir = `/scratch/speech-proj-${side}`;
  writeFileSync(join(projDir, "CLAUDE.md"), "# Architecture\nUses `NimbusQueue` for jobs.\n");
  const slug = projDir.replace(/[^A-Za-z0-9]/g, "-");
  const claudeDir = join("/scratch/home/.claude/projects", slug);
  mkdirSync(claudeDir, { recursive: true });
  writeFileSync(
    join(claudeDir, `${ctxSid}.jsonl`),
    [
      JSON.stringify({
        type: "user",
        uuid: "u11111111",
        promptId: "p11111111",
        timestamp: "2026-12-01T10:00:00.000Z",
        message: { role: "user", content: "Check the ZephyrGateway handler." },
      }),
      JSON.stringify({
        type: "assistant",
        uuid: "a11111111",
        timestamp: "2026-12-01T10:00:01.000Z",
        message: { role: "assistant", content: [{ type: "text", text: "Looking at ZephyrGateway now." }] },
      }),
    ].join("\n") + "\n",
  );
}
const [ctxTs, ctxRs] = await compareRaw(
  "POST /api/speech/voice-message forwards sessionId/providerId recent messages + CLAUDE.md into Haiku context TS==Rust",
  "/api/speech/voice-message",
  "POST",
  () => {
    const fd = new FormData();
    fd.append("audio", new Blob([makeWav("HAIKU_TIDY")], { type: "audio/wav" }), "ctx.wav");
    fd.append("project", "voicedemo");
    fd.append("sessionId", ctxSid);
    fd.append("providerId", "claude");
    return fd;
  },
  {},
  normMs,
  200,
);
check(
  "Haiku cleanup received both session recent messages (ZephyrGateway) and CLAUDE.md digest (NimbusQueue) on both sides",
  ctxTs.body?.data?.text === "Fix Hono router [managed] [ctx:ZephyrGateway] [doc:NimbusQueue]."
    && ctxRs.body?.data?.text === "Fix Hono router [managed] [ctx:ZephyrGateway] [doc:NimbusQueue].",
  { ts: ctxTs.body?.data?.text, rs: ctxRs.body?.data?.text },
);
for (const side of ["ts", "rs"]) {
  rmSync(join(`/scratch/speech-proj-${side}`, "CLAUDE.md"), { force: true });
}
await compareRaw(
  "POST /api/speech/voice-message haiku rewrite guard refuses rewrite",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_REWRITE")], { type: "audio/wav" }), "r.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);

// Disable all managed Claude accounts -> Haiku cleanup refuses without spawning ambient Claude!
for (const side of ["ts", "rs"]) {
  const r = await call(side, `/api/accounts/${speechAccts[side]}`, "PATCH", { status: "disabled" });
  assert.equal(r.status, 200);
}
const [unavailTs, unavailRs] = await Promise.all([
  rawCall("ts", "/api/speech/voice-message", "POST", (() => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_TIDY")], { type: "audio/wav" }), "u.wav"); fd.append("project", "voicedemo"); return fd; })()),
  rawCall("rs", "/api/speech/voice-message", "POST", (() => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_TIDY")], { type: "audio/wav" }), "u.wav"); fd.append("project", "voicedemo"); return fd; })()),
]);
check(
  "POST /api/speech/voice-message haiku with all managed accounts disabled fails closed (cleaned=false, raw kept)",
  unavailTs.status === 200
    && unavailRs.status === 200
    && unavailTs.body.data.cleaned === false
    && unavailRs.body.data.cleaned === false
    && unavailTs.body.data.text === "fix hồ nô router"
    && unavailRs.body.data.text === "fix hồ nô router"
    && typeof unavailTs.body.data.cleanupError === "string" && unavailTs.body.data.cleanupError.length > 0
    && typeof unavailRs.body.data.cleanupError === "string" && unavailRs.body.data.cleanupError.length > 0,
  { ts: normMs(unavailTs), rs: normMs(unavailRs) },
);
// Re-enable managed Claude account for self-learning cleanup + voice-learn
for (const side of ["ts", "rs"]) {
  const r = await call(side, `/api/accounts/${speechAccts[side]}`, "PATCH", { status: "active" });
  assert.equal(r.status, 200);
}

// Self-learning from Haiku cleanup: 3 hits promotes term to learned; secret transcript teaches nothing!
await compare(
  "PUT /api/speech/voice-settings enable selfLearning + learnFromCleanup",
  "/api/speech/voice-settings",
  "PUT",
  { selfLearning: true, learnFromCleanup: true },
  { expectStatus: 200 },
);
const normVoiceView = (r) => {
  const b = structuredClone(r.body);
  if (Array.isArray(b?.data?.projectLearned)) {
    b.data.projectLearned = b.data.projectLearned.map((l) => ({
      ...l,
      at: "TS",
      ...(l.lastUsedAt ? { lastUsedAt: "TS" } : {}),
    }));
  }
  if (Array.isArray(b?.data?.projectLearning)) {
    b.data.projectLearning = b.data.projectLearning.map((c) => ({ ...c, at: "TS" }));
  }
  return { status: r.status, body: b };
};
await compareRaw(
  "POST /api/speech/voice-message self-learning hit 1 records candidate",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_LEARN_TERM")], { type: "audio/wav" }), "l1.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);
await compareRaw(
  "POST /api/speech/voice-message self-learning hit 2 increments candidate",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_LEARN_TERM")], { type: "audio/wav" }), "l2.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);
await compare(
  "GET /api/speech/voice-settings shows projectLearning candidate hits=2 TS==Rust",
  "/api/speech/voice-settings?project=voicedemo",
  "GET",
  undefined,
  { expectStatus: 200, normalize: normVoiceView },
);
await compareRaw(
  "POST /api/speech/voice-message self-learning hit 3 promotes BPMX->PPMX to learned",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_LEARN_TERM")], { type: "audio/wav" }), "l3.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);
await compareRaw(
  "POST /api/speech/voice-message secret transcript does not learn BPMY->PPMY",
  "/api/speech/voice-message",
  "POST",
  () => { const fd = new FormData(); fd.append("audio", new Blob([makeWav("HAIKU_SECRET")], { type: "audio/wav" }), "sec.wav"); fd.append("project", "voicedemo"); return fd; },
  {},
  normMs,
  200,
);
await compare(
  "GET /api/speech/voice-settings reflects promoted PPMX and no secret PPMY TS==Rust",
  "/api/speech/voice-settings?project=voicedemo",
  "GET",
  undefined,
  { expectStatus: 200, normalize: normVoiceView },
);

// 5. POST /api/speech/voice-learn
await compare("POST /api/speech/voice-learn unknown project -> 400", "/api/speech/voice-learn", "POST", { project: "missing", before: "a", after: "b" }, { expectStatus: 400 });
await compare("POST /api/speech/voice-learn non-string before -> 400", "/api/speech/voice-learn", "POST", { project: "voicedemo", before: 123, after: "b" }, { expectStatus: 400 });
await compare("POST /api/speech/voice-learn too long -> 400", "/api/speech/voice-learn", "POST", { project: "voicedemo", before: "x".repeat(10_001), after: "b" }, { expectStatus: 400 });
await compare("POST /api/speech/voice-learn identical edit -> empty", "/api/speech/voice-learn", "POST", { project: "voicedemo", before: "same text", after: "same text" }, { expectStatus: 200 });
await compare(
  "POST /api/speech/voice-learn learns correction via Haiku",
  "/api/speech/voice-learn",
  "POST",
  {
    project: "voicedemo",
    before: "please check the routing logic in hồ nô server handler right now",
    after: "please check the routing logic in Hono server handler right now",
  },
  { expectStatus: 200, normalize: normMs },
);
await compare(
  "GET /api/speech/voice-settings reflects newly learned word TS==Rust",
  "/api/speech/voice-settings?project=voicedemo",
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize: normVoiceView,
  },
);

// 6. Real POST /api/speech/install lifecycle + concurrent 409s + stale-model pruning (sparse exact-size files, zero network!)
stageWhisper(false);
for (const side of ["ts", "rs"]) {
  const modelDir = join(HOMES[side], "whisper", "models");
  // Exact pinned catalog sizes (sparse files, 0 disk blocks) + one stale model to verify pruning.
  truncateSync(join(modelDir, "ggml-base-q5_1.bin"), 59_707_625);
  truncateSync(join(modelDir, "ggml-silero-v5.1.2.bin"), 885_098);
  writeFileSync(join(modelDir, "ggml-small-q5_1.bin"), "stale-model-to-prune");
}
writeFileSync("/scratch/whisper-slow-help", "1");
try {
  await compare(
    "POST /api/speech/install starts background job",
    "/api/speech/install",
    "POST",
    { model: "base-q5_1", build: "cpu" },
    { expectStatus: 200 },
  );
  for (let i = 0; i < 80; i++) {
    if (existsSync("/scratch/whisper-help-entered")) {
      const lines = readFileSync("/scratch/whisper-help-entered", "utf8").trim().split("\n").filter(Boolean);
      if (lines.length >= 2) break;
    }
    await Bun.sleep(25);
  }
  await compare("POST /api/speech/install while running -> 409", "/api/speech/install", "POST", { model: "base-q5_1" }, { expectStatus: 409 });
  await compare("POST /api/speech/uninstall while installing -> 409", "/api/speech/uninstall", "POST", {}, { expectStatus: 409 });
  await compare("POST /api/speech/gpu/check while installing -> 409", "/api/speech/gpu/check", "POST", {}, { expectStatus: 409 });
} finally {
  if (existsSync("/scratch/whisper-slow-help")) rmSync("/scratch/whisper-slow-help", { force: true });
  if (existsSync("/scratch/whisper-help-entered")) rmSync("/scratch/whisper-help-entered", { force: true });
}
for (const side of ["ts", "rs"]) {
  for (let i = 0; i < 80; i++) {
    const r = await call(side, "/api/speech/status", "GET");
    if (r.body?.data?.install?.done === true) break;
    await Bun.sleep(50);
  }
}
await compare("GET /api/speech/status after install finishes done=true error=null", "/api/speech/status", "GET", undefined, {
  expectStatus: 200,
  normalize: normStatus,
});
check(
  "install pruned stale ggml-small-q5_1.bin on both servers",
  !existsSync(join(HOMES.ts, "whisper", "models", "ggml-small-q5_1.bin"))
    && !existsSync(join(HOMES.rs, "whisper", "models", "ggml-small-q5_1.bin")),
  { tsExists: existsSync(join(HOMES.ts, "whisper", "models", "ggml-small-q5_1.bin")), rsExists: existsSync(join(HOMES.rs, "whisper", "models", "ggml-small-q5_1.bin")) },
);

// 7. POST /api/speech/uninstall removes staged whisper directory and resets ready to false
await compare("POST /api/speech/uninstall cleans whisper dir", "/api/speech/uninstall", "POST", {}, {
  expectStatus: 200,
  normalize: normStatus,
});
await compare("GET /api/speech/status after uninstall is not ready", "/api/speech/status", "GET", undefined, {
  expectStatus: 200,
  normalize: normStatus,
});

// 8. Simultaneous POST /api/speech/install race + throttled synthetic download streaming progress & checksum failure
const PEER_CONTROL = "http://127.0.0.1:18465/state";
async function peerSet(patch) {
  const r = await fetch(PEER_CONTROL, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  return r.json();
}
async function peerGet() {
  const r = await fetch(PEER_CONTROL);
  return r.json();
}

stageWhisper(false);
for (const side of ["ts", "rs"]) {
  const modelDir = join(HOMES[side], "whisper", "models");
  truncateSync(join(modelDir, "ggml-base-q5_1.bin"), 59_707_625);
  rmSync(join(modelDir, "ggml-silero-v5.1.2.bin"), { force: true });
  rmSync(join(modelDir, "ggml-silero-v5.1.2.bin.part"), { force: true });
}

async function runGatedDownloadRace(side) {
  await peerSet({ reset: true, totalBytes: 65536 });
  const [r1, r2] = await Promise.all([
    call(side, "/api/speech/install", "POST", { model: "base-q5_1", build: "cpu" }),
    call(side, "/api/speech/install", "POST", { model: "base-q5_1", build: "cpu" }),
  ]);
  const statuses = [r1.status, r2.status].sort((a, b) => a - b);

  let snap1 = null;
  for (let i = 0; i < 120; i++) {
    const st = await call(side, "/api/speech/status", "GET");
    const job = st.body?.data?.install;
    if (job && job.phase === "vad" && job.done === false && job.receivedBytes >= 16384 && job.totalBytes === 65536) {
      snap1 = job;
      break;
    }
    await Bun.sleep(25);
  }
  const peerStage1 = await peerGet();
  const uninstMid = await call(side, "/api/speech/uninstall", "POST", {});
  const stAfterUninst = await call(side, "/api/speech/status", "GET");

  await peerSet({ stage: 2 });
  let snap2 = null;
  for (let i = 0; i < 120; i++) {
    const st = await call(side, "/api/speech/status", "GET");
    const job = st.body?.data?.install;
    if (job && job.done === false && snap1 && job.receivedBytes > snap1.receivedBytes && job.totalBytes === 65536) {
      snap2 = job;
      break;
    }
    await Bun.sleep(25);
  }

  await peerSet({ stage: 3 });
  let snapDone = null;
  for (let i = 0; i < 120; i++) {
    const st = await call(side, "/api/speech/status", "GET");
    const job = st.body?.data?.install;
    if (job && job.done === true) {
      snapDone = job;
      break;
    }
    await Bun.sleep(25);
  }
  const peerEnd = await peerGet();
  const modelDir = join(HOMES[side], "whisper", "models");
  return {
    statuses,
    snap1,
    hitsAtStage1: peerStage1.hits,
    uninstStatus: uninstMid.status,
    statusPreserved: stAfterUninst.body?.data?.install?.done === false && (stAfterUninst.body?.data?.install?.receivedBytes ?? 0) >= 16384,
    snap2,
    snapDone,
    finalHits: peerEnd.hits,
    vadExists: existsSync(join(modelDir, "ggml-silero-v5.1.2.bin")),
    partExists: existsSync(join(modelDir, "ggml-silero-v5.1.2.bin.part")),
  };
}

const dlTs = await runGatedDownloadRace("ts");
const dlRs = await runGatedDownloadRace("rs");

check(
  "simultaneous POST /api/speech/install yields exactly one 200 and one 409 on both TS and Rust",
  JSON.stringify(dlTs.statuses) === "[200,409]" && JSON.stringify(dlRs.statuses) === "[200,409]",
  { ts: dlTs.statuses, rs: dlRs.statuses },
);
check(
  "simultaneous POST /api/speech/install starts exactly one downloader per server",
  dlTs.hitsAtStage1 === 1 && dlTs.finalHits === 1 && dlRs.hitsAtStage1 === 1 && dlRs.finalHits === 1,
  { ts: { s1: dlTs.hitsAtStage1, end: dlTs.finalHits }, rs: { s1: dlRs.hitsAtStage1, end: dlRs.finalHits } },
);
check(
  "mid-download stage 1 reports nonzero receivedBytes and totalBytes TS==Rust",
  dlTs.snap1 !== null && dlRs.snap1 !== null && JSON.stringify(dlTs.snap1) === JSON.stringify(dlRs.snap1),
  { ts: dlTs.snap1, rs: dlRs.snap1 },
);
check(
  "mid-download uninstall returns 409 and preserves running install status on both servers",
  dlTs.uninstStatus === 409 && dlRs.uninstStatus === 409 && dlTs.statusPreserved && dlRs.statusPreserved,
  { ts: { status: dlTs.uninstStatus, preserved: dlTs.statusPreserved }, rs: { status: dlRs.uninstStatus, preserved: dlRs.statusPreserved } },
);
check(
  "mid-download stage 2 reports strictly increasing receivedBytes and exact totalBytes TS==Rust",
  dlTs.snap2 !== null && dlRs.snap2 !== null
    && dlTs.snap2.receivedBytes > dlTs.snap1.receivedBytes
    && dlRs.snap2.receivedBytes > dlRs.snap1.receivedBytes
    && JSON.stringify(dlTs.snap2) === JSON.stringify(dlRs.snap2),
  { ts: dlTs.snap2, rs: dlRs.snap2 },
);
check(
  "throttled download checksum failure settles done=true with identical error and removes .part TS==Rust",
  dlTs.snapDone !== null && dlRs.snapDone !== null
    && dlTs.snapDone.done === true && dlRs.snapDone.done === true
    && typeof dlTs.snapDone.error === "string" && dlTs.snapDone.error.includes("checksum mismatch")
    && JSON.stringify(dlTs.snapDone) === JSON.stringify(dlRs.snapDone)
    && !dlTs.vadExists && !dlRs.vadExists
    && !dlTs.partExists && !dlRs.partExists,
  { ts: dlTs, rs: dlRs },
);

// 9. Uninstall filesystem failure propagates 409, retains prior install status, releases busy flag, and retry succeeds
const whisperRoots = ["ts", "rs"].map((side) => join(HOMES[side], "whisper"));
try {
  for (const root of whisperRoots) {
    for (const sub of [join(root, "bin"), join(root, "models"), root]) {
      if (existsSync(sub)) chmodSync(sub, 0o555);
    }
  }
  const [failTs, failRs] = await Promise.all([
    call("ts", "/api/speech/uninstall", "POST", {}),
    call("rs", "/api/speech/uninstall", "POST", {}),
  ]);
  check(
    "POST /api/speech/uninstall propagates removal failure as 409 on both TS and Rust",
    failTs.status === 409 && failRs.status === 409
      && failTs.body?.ok === false && failRs.body?.ok === false
      && typeof failTs.body?.error === "string" && failTs.body.error.length > 0
      && typeof failRs.body?.error === "string" && failRs.body.error.length > 0,
    { ts: failTs, rs: failRs },
  );
  await compare(
    "GET /api/speech/status retains prior install status after failed uninstall TS==Rust",
    "/api/speech/status",
    "GET",
    undefined,
    { expectStatus: 200, normalize: normStatus },
  );
  check(
    "whisper files remain intact on both servers after failed uninstall",
    whisperRoots.every((root) => existsSync(join(root, "models", "ggml-base-q5_1.bin"))),
    { ts: existsSync(join(whisperRoots[0], "models", "ggml-base-q5_1.bin")), rs: existsSync(join(whisperRoots[1], "models", "ggml-base-q5_1.bin")) },
  );
} finally {
  for (const root of whisperRoots) {
    for (const sub of [root, join(root, "bin"), join(root, "models")]) {
      if (existsSync(sub)) chmodSync(sub, 0o755);
    }
  }
}
await compare(
  "POST /api/speech/uninstall succeeds on retry after permissions restored TS==Rust",
  "/api/speech/uninstall",
  "POST",
  {},
  { expectStatus: 200, normalize: normStatus },
);
check(
  "whisper directory removed on both servers after retry uninstall",
  !existsSync(join(HOMES.ts, "whisper")) && !existsSync(join(HOMES.rs, "whisper")),
  { ts: existsSync(join(HOMES.ts, "whisper")), rs: existsSync(join(HOMES.rs, "whisper")) },
);

finish("p10-speech");
