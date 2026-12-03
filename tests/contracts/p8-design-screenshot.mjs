// Paired contract for `design_screenshot` on `/api/sessions-mcp` against TS `b22b8718`:
//   - Settings -> Tools gating (off vs solo-enabled `any_enabled`, exact `tools/list` schema parity)
//   - Input validation (slug, variants array/length/item, project scoping for ordinary & Assistant)
//   - Real standalone preview token rendering via headless CDP fixture (pipe transport)
//   - Fetch SSRF guard (`ownPrefix` + https CDN allowed; http CDN + metadata SSRF blocked; download deny)
//   - Scroll-height measurement + clamping (4000 max), inline text + PNG image blocks, GET /api/design-shots/:id.png
//   - Manager chat `report_to_assistant` accepting `design_screenshot` shot id in `images`
//   - Redirect-away refusal (writes no file) and Page.navigate errorText refusal
import assert from "node:assert/strict";
import { mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);
const TS_PORT = Number(process.env.PPM_TS_PORT || process.env.PPM_REF_PORT || 8305);

const PNG_1X1_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/bCkAAAAASUVORK5CYII=";
const PNG_2X1_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAQAAABeK7cBAAAAC0lEQVR42mP8z8AAAgABAAH8f3sKAAAAAElFTkSuQmCC";
const SHOT_ID_RE = /^[0-9a-f]{32}$/;

const SERVERS = [
  ["ts", TS_PORT, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  ["rs", RS_PORT, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
];

function canon(v) {
  if (Array.isArray(v)) return v.map(canon);
  if (v && typeof v === "object") {
    return Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]));
  }
  return v;
}

function scrubShotResponse(resp) {
  if (!resp || !resp.attached) return resp;
  const clone = structuredClone(resp);
  const content = clone.body?.result?.content;
  if (Array.isArray(content) && content[0]?.type === "text") {
    try {
      const parsed = JSON.parse(content[0].text);
      if (Array.isArray(parsed.shots)) {
        for (const sh of parsed.shots) {
          assert.match(sh.id, SHOT_ID_RE, `shot id must be 32 lowercase hex: ${sh.id}`);
          sh.id = "<shot-id>";
        }
        content[0].text = JSON.stringify(parsed, null, 2);
      }
    } catch {
      // Plain error text — keep verbatim for exact TS==Rust comparison.
    }
  }
  return clone;
}

async function runSide(label, port, home, dbFile, tokenSql) {
  assert.ok(home && home.startsWith("/scratch/"), `scratch home required (${label})`);
  const db = new Database(`${home}/${dbFile}`, { readonly: true });
  const { token } = db.query(tokenSql).get();
  db.close();

  const fetchLog = `/scratch/shot-fetch-${port}.log`;
  rmSync(fetchLog, { force: true });

  const base = `http://127.0.0.1:${port}`;
  const authHeaders = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
  const log = [];
  const rec = (step, value) => log.push([step, canon(value)]);

  async function api(method, path, body) {
    const res = await fetch(`${base}/api/${path}`, {
      method,
      headers: authHeaders,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return [res.status, await res.json()];
  }

  // Create two projects (`alpha`, `beta`) and designs inside `alpha`.
  const alphaPath = `/scratch/shot-alpha-${label}`;
  const betaPath = `/scratch/shot-beta-${label}`;
  mkdirSync(`${alphaPath}/designs/landing`, { recursive: true });
  mkdirSync(`${alphaPath}/designs/redir`, { recursive: true });
  mkdirSync(`${alphaPath}/designs/naverr`, { recursive: true });
  mkdirSync(betaPath, { recursive: true });

  writeFileSync(
    `${alphaPath}/designs/landing/design.json`,
    JSON.stringify({
      title: "Landing Page",
      entry: "index.html",
      variants: [
        { file: "index.html", label: "Minimal" },
        { file: "variant-2.html", label: "Bold" },
      ],
    }),
  );
  writeFileSync(`${alphaPath}/designs/landing/index.html`, "<!doctype html><html><body><!--HEIGHT:1650--><h1>Minimal</h1></body></html>");
  writeFileSync(`${alphaPath}/designs/landing/variant-2.html`, "<!doctype html><html><body><!--HEIGHT:5500--><!--PNG2--><h1>Bold</h1></body></html>");

  writeFileSync(`${alphaPath}/designs/redir/design.json`, JSON.stringify({ title: "Redirect Test", entry: "index.html" }));
  writeFileSync(`${alphaPath}/designs/redir/index.html`, "<!doctype html><html><body><!--REDIRECT_AWAY--><h1>Escaped</h1></body></html>");

  writeFileSync(`${alphaPath}/designs/naverr/design.json`, JSON.stringify({ title: "Nav Error Test", entry: "index.html" }));
  writeFileSync(`${alphaPath}/designs/naverr/index.html`, "<!doctype html><html><body><!--NAV_ERR--><h1>Blocked</h1></body></html>");

  assert.equal((await api("POST", "projects", { name: "alpha", path: alphaPath }))[0], 201);
  assert.equal((await api("POST", "projects", { name: "beta", path: betaPath }))[0], 201);

  const liveIds = new Map();
  async function rpcTurn(project, sessionId, rpc) {
    const curId = liveIds.get(sessionId) ?? sessionId;
    const ws = new WebSocket(
      `ws://127.0.0.1:${port}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(curId)}?providerId=codex&token=${encodeURIComponent(token)}`,
    );
    let text = "";
    try {
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`${label} turn timeout for ${JSON.stringify(rpc)}`)), 25000);
        let sent = false;
        ws.onerror = (e) => { clearTimeout(timer); reject(e); };
        ws.onmessage = (e) => {
          const f = JSON.parse(e.data);
          if (f.type === "session_migrated" && f.newSessionId) {
            liveIds.set(sessionId, f.newSessionId);
          }
          if (f.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({
              type: "message",
              content: `SESSIONS_RPC: ${JSON.stringify(rpc)}`,
              permissionMode: "bypassPermissions",
              clientMessageId: crypto.randomUUID(),
            }));
          }
          if (f.type === "text") text += f.content;
          if (f.type === "done") { clearTimeout(timer); resolve(); }
        };
      });
    } finally {
      ws.close();
    }
    return JSON.parse(text);
  }

  const listTools = (project, sid) => rpcTurn(project, sid, { jsonrpc: "2.0", id: 1, method: "tools/list" });
  const callShot = (project, sid, args) =>
    rpcTurn(project, sid, { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "design_screenshot", arguments: args } });

  // 1. Off in Settings -> Tools: hidden from tools/list and refused on tools/call.
  assert.equal(
    (await api("PUT", "settings/ai", {
      ppm_tools: {
        session_status: true,
        create_session: false,
        send_to_session: false,
        design_screenshot: false,
      },
    }))[0],
    200,
  );
  const offChat = (await api("POST", "project/alpha/chat/sessions", { providerId: "codex", title: "Off Chat" }))[1].data.id;
  const offList = await listTools("alpha", offChat);
  assert.equal(offList.attached, true, `${label}: ppm_sessions must attach when session_status=true`);
  rec("off: tools/list has design_screenshot", offList.body.result.tools.some((t) => t.name === "design_screenshot"));
  rec("off: tools/call refused", await callShot("alpha", offChat, { design: "landing" }));

  // 2. Solo enabled (`design_screenshot: true` only): attaches ppm_sessions and exposes exact definition.
  assert.equal(
    (await api("PUT", "settings/ai", {
      ppm_tools: {
        session_status: false,
        create_session: false,
        send_to_session: false,
        design_screenshot: true,
      },
    }))[0],
    200,
  );
  const soloChat = (await api("POST", "project/alpha/chat/sessions", { providerId: "codex", title: "Solo Shot" }))[1].data.id;
  const soloList = await listTools("alpha", soloChat);
  assert.equal(soloList.attached, true, `${label}: ppm_sessions must attach when only design_screenshot=true`);
  const shotDef = soloList.body.result.tools.find((t) => t.name === "design_screenshot");
  assert.ok(shotDef, `${label}: design_screenshot missing from tools/list`);
  rec("solo: design_screenshot definition", shotDef);

  // 3. Input validation & project confinement for ordinary project chat.
  for (const [caseName, args] of [
    ["missing design", {}],
    ["traversal slug", { design: "../secret" }],
    ["reserved slug systems", { design: "systems" }],
    ["uppercase slug", { design: "Landing" }],
    ["variants non-array", { design: "landing", variants: "index.html" }],
    ["variants empty string", { design: "landing", variants: [""] }],
    ["variants >6", { design: "landing", variants: ["1", "2", "3", "4", "5", "6", "7"] }],
    ["other project refused", { design: "landing", project: "beta" }],
    ["missing design folder", { design: "no-such-design" }],
    ["missing variant name", { design: "landing", variants: ["nope.html"] }],
  ]) {
    rec(`validate: ${caseName}`, await callShot("alpha", soloChat, args));
  }

  // 4. Full capture of all 2 variants of `landing`.
  const allRaw = await callShot("alpha", soloChat, { design: "landing" });
  rec("capture: all variants", scrubShotResponse(allRaw));
  assert.equal(allRaw.body.result.isError, undefined, `${label}: unexpected error: ${JSON.stringify(allRaw)}`);
  const allMeta = JSON.parse(allRaw.body.result.content[0].text);
  assert.equal(allMeta.shots.length, 2);
  assert.equal(allMeta.shots[0].height, 1650);
  assert.equal(allMeta.shots[1].height, 4000, `${label}: scrollHeight 5500 must clamp to 4000`);
  assert.equal(allRaw.body.result.content[2].data, PNG_1X1_B64);
  assert.equal(allRaw.body.result.content[4].data, PNG_2X1_B64);

  // Verify GET /api/design-shots/:id.png serves each captured shot with exact PNG bytes.
  for (const [idx, expectedB64] of [[0, PNG_1X1_B64], [1, PNG_2X1_B64]]) {
    const id = allMeta.shots[idx].id;
    const pngRes = await fetch(`${base}/api/design-shots/${id}.png`, { headers: { Authorization: `Bearer ${token}` } });
    assert.equal(pngRes.status, 200, `${label}: GET design-shots/${id}.png status`);
    assert.equal(pngRes.headers.get("content-type"), "image/png");
    const gotB64 = Buffer.from(await pngRes.arrayBuffer()).toString("base64");
    assert.equal(gotB64, expectedB64, `${label}: PNG bytes mismatch for shot ${idx}`);
  }

  // 5. Subset capture (`variants: ["variant-2.html"]`) + explicit own project name.
  const subRaw = await callShot("alpha", soloChat, { design: "landing", project: "alpha", variants: ["variant-2.html"] });
  rec("capture: single variant", scrubShotResponse(subRaw));
  const subMeta = JSON.parse(subRaw.body.result.content[0].text);
  assert.equal(subMeta.shots.length, 1);
  assert.equal(subMeta.shots[0].file, "variant-2.html");

  // 6. Verify stored `<home>/design-shots/<id>.json` metadata matches TS==Rust (exact schema `report_to_assistant` reads).
  const storedMeta = allMeta.shots.map((sh) => {
    const raw = JSON.parse(readFileSync(`${home}/design-shots/${sh.id}.json`, "utf8"));
    assert.equal(raw.id, sh.id, `${label}: metadata id mismatch`);
    assert.equal(raw.projectPath, alphaPath, `${label}: metadata projectPath mismatch`);
    assert.ok(Number.isFinite(Date.parse(raw.createdAt)), `${label}: metadata createdAt must be valid ISO: ${raw.createdAt}`);
    return {
      ...raw,
      id: "<shot-id>",
      projectPath: "<alpha>",
      createdAt: "<iso>",
    };
  });
  rec("storage: design-shots/<id>.json metadata", storedMeta);

  // 7. Assistant chat: project validation + valid cross-project capture.
  const asstChat = (await api("POST", "project/__assistant__/chat/sessions", { providerId: "codex", title: "Assistant Shot", assistant: true }))[1].data.id;
  for (const [caseName, args] of [
    ["assistant missing project", { design: "landing" }],
    ["assistant virtual project", { design: "landing", project: "__assistant__" }],
    ["assistant unknown project", { design: "landing", project: "ghost" }],
  ]) {
    rec(`validate: ${caseName}`, await callShot("__assistant__", asstChat, args));
  }
  const asstOk = await callShot("__assistant__", asstChat, { design: "landing", project: "alpha", variants: ["index.html"] });
  rec("capture: assistant project=alpha", scrubShotResponse(asstOk));
  assert.notEqual(asstOk.body.result.isError, true);

  // 8. Redirect-away refusal (must NOT write any new shot files) & Page.navigate errorText refusal.
  const shotsDir = `${home}/design-shots`;
  const filesBeforeRedir = readdirSync(shotsDir).length;
  const redirRes = await callShot("alpha", soloChat, { design: "redir" });
  rec("security: redirect away refused", redirRes);
  assert.equal(readdirSync(shotsDir).length, filesBeforeRedir, `${label}: redirect-away must write no shot`);

  const navErrRes = await callShot("alpha", soloChat, { design: "naverr" });
  rec("error: Page.navigate errorText", navErrRes);

  // 9. Verify the headless browser's Fetch SSRF guard decisions match TS==Rust!
  const fetchLines = readFileSync(fetchLog, "utf8").trim().split("\n");
  assert.ok(fetchLines.length >= 4, `${label}: expected >=4 guarded navigations, got ${fetchLines.length}`);
  const expectedGuard = "own=continue;cdn_https=continue;cdn_http=fail:BlockedByClient;ssrf_meta=fail:BlockedByClient;dl_deny=True";
  for (const ln of fetchLines) {
    assert.equal(ln, expectedGuard, `${label}: unexpected Fetch guard line: ${ln}`);
  }
  rec("security: fetch SSRF guard & download deny", { count: fetchLines.length, line: expectedGuard });

  return log;
}

const tsLog = await runSide(...SERVERS[0]);
const rsLog = await runSide(...SERVERS[1]);
assert.equal(rsLog.length, tsLog.length, `step count mismatch: rs=${rsLog.length} ts=${tsLog.length}`);
for (let i = 0; i < tsLog.length; i++) {
  const [stepTs, valTs] = tsLog[i];
  const [stepRs, valRs] = rsLog[i];
  assert.equal(stepRs, stepTs, `step ${i} name mismatch`);
  assert.deepEqual(valRs, valTs, `step ${i} (${stepTs}) mismatch`);
}
console.log(`PASS p8-design-screenshot matched TS reference across ${tsLog.length} steps`);
