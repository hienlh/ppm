// A scratch ppm-rs server + the real codex CLI + a local fake Responses API, made-up values only.
// Usage: env -i PATH=/usr/bin:/bin HOME=<scratch> bun live.ts <new scratch dir> <ppm-server> <codex> <port> <default|managed> <vault|fork>
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, writeFileSync, readFileSync, readdirSync } from "node:fs";

const [out, binary, codex, port, where, what] = process.argv.slice(2) as string[];
if (existsSync(out!)) throw new Error("needs a new folder");
const home = `${out}/home`, rsHome = `${out}/rust`, app = `${out}/app`, web = `${out}/web`;
for (const d of [`${home}/.codex`, rsHome, app, web]) mkdirSync(d, { recursive: true });
writeFileSync(`${web}/index.html`, "<!doctype html>");
const SECRET = "made-up-horse-battery-91", PW = "Scratch-Pass!2026";

let requests = 0, itemId = "";
const bodies: string[] = [];
const texts = (b: any): string[] => (b.input ?? []).filter((i: any) => i.type === "message" && i.role === "user").flatMap((i: any) => i.content.map((c: any) => c.text ?? ""));
const api = Bun.serve({
  hostname: "127.0.0.1", port: 0, idleTimeout: 60, maxRequestBodySize: 1 << 30,
  async fetch(req) {
    if (req.method !== "POST") return new Response("{}", { status: 404 });
    const raw = await req.text(), body = JSON.parse(raw), n = ++requests;
    bodies.push(raw);
    const last = texts(body).at(-1) ?? "", items = body.input ?? [];
    const answered = items.at(-1)?.type === "function_call_output";
    let item: any;
    if (last.includes("READ-VAULT") && !answered) {
      const ns = (body.tools ?? []).find((t: any) => JSON.stringify(t).includes("vault_read"));
      if (n === 1) writeFileSync(`${out}/tool.json`, JSON.stringify(ns ?? body.tools, null, 1).slice(0, 4000));
      const nested = ns?.type === "namespace";
      item = { type: "function_call", id: `fc_${n}`, call_id: `call_${n}`, name: nested ? ns.tools.find((t: any) => t.name.includes("vault_read")).name : (ns?.name ?? "mcp__ppm_sessions__vault_read"), ...(nested ? { namespace: ns.name } : {}), arguments: JSON.stringify({ items: [itemId], purpose: "sign in to the test site" }) };
    } else {
      if (last.includes("SLOW")) await Bun.sleep(7000);
      const q = /[A-Z]+-?\d+/.exec(last)?.[0] ?? "X";
      item = { type: "message", role: "assistant", id: `msg_${n}`, content: [{ type: "output_text", text: `ANSWER to ${q}` + (last.includes("READ-VAULT") ? ` signed in with ${SECRET}` : "") }] };
    }
    const events = [
      { type: "response.created", response: { id: `r${n}` } },
      { type: "response.output_item.done", item },
      { type: "response.completed", response: { id: `r${n}`, usage: { input_tokens: 1, input_tokens_details: null, output_tokens: 1, output_tokens_details: null, total_tokens: 2 } } },
    ];
    return new Response(events.map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`).join(""), { headers: { "content-type": "text/event-stream" } });
  },
});
const config = `model = "gpt-5"
model_provider = "fake"

[model_providers.fake]
name = "fake"
base_url = "http://127.0.0.1:${api.port}/v1"
wire_api = "responses"
requires_openai_auth = false
`;
writeFileSync(`${home}/.codex/config.toml`, config);

const server = Bun.spawn([binary!, "__serve__", port!], {
  cwd: out, stdout: Bun.file(`${out}/server.log`), stderr: Bun.file(`${out}/server.err`),
  env: { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: port!, PPM_RS_WEB: web, PPM_WEB_DIST: web, PPM_RS_CODEX_CLI: codex!, SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" },
});
const base = `http://127.0.0.1:${port}`;
const rollouts = (dir: string) => (existsSync(dir) ? (readdirSync(dir, { recursive: true }) as string[]) : []).filter((f) => f.includes("rollout-") && f.endsWith(".jsonl")).map((f) => `${dir}/${f}`);
const count = (text: string, w: string) => text.split(w).length - 1;
try {
  for (let i = 0; !(await fetch(`${base}/api/health`).then((r) => r.ok, () => false)); i++) {
    if (i > 300 || server.exitCode !== null) throw new Error("server did not start: " + readFileSync(`${out}/server.err`, "utf8").slice(-2000));
    await Bun.sleep(100);
  }
  const token = (new Database(`${rsHome}/ppm-rs.db`, { readonly: true }).query("SELECT token FROM auth").get() as { token: string }).token;
  const call = async (method: string, path: string, body?: unknown) => {
    const r = await fetch(base + path, { method, headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return { status: r.status, body: (await r.json().catch(() => null)) as any };
  };
  const must = async (method: string, path: string, body?: unknown) => {
    const r = await call(method, path, body);
    if (r.status >= 300) throw new Error(`${method} ${path}: ${r.status} ${JSON.stringify(r.body).slice(0, 400)}`);
    return r.body?.data;
  };
  let root = `${home}/.codex`;
  if (where === "managed") {
    const account = await must("POST", "/api/codex-accounts/api-key", { apiKey: "sk-scratch-not-a-key", label: "scratch" });
    root = `${rsHome}/codex-accounts/${account.id}`;
    writeFileSync(`${root}/config.toml`, config);
  }
  await must("POST", "/api/projects", { path: app, name: "app" });
  const sessions = "/api/project/app/chat/sessions";
  if (what === "vault") {
    await must("POST", "/api/vault/tiers/secure/enable", { password: PW });
    itemId = (await must("POST", "/api/vault/items", { tier: "secure", name: "Mail", kind: "other", value: SECRET, password: PW })).id;
    await must("PUT", "/api/settings/ai", { ppm_tools: { vault_list: true, vault_read: true, send_to_session: true, create_session: true } });
  }
  const chat = (sid: string) => ({
    sid,
    turn(text: string) {
      return new Promise<string>((done, fail) => {
        const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/app/chat/${this.sid}?token=${token}&providerId=codex`);
        const timer = setTimeout(() => (ws.close(), fail(new Error(`${text} timed out`))), 60_000);
        let sent = false, error = "";
        ws.onmessage = async (m) => {
          const ev = JSON.parse(String(m.data));
          if (ev.type === "session_state" && !sent) {
            sent = true;
            ws.send(JSON.stringify({ type: "message", content: text, permissionMode: "bypassPermissions", clientMessageId: crypto.randomUUID() }));
          }
          if (ev.type === "approval_request" && ev.tool === "ppm:vault") await must("POST", `/api/vault/cards/${ev.requestId}`, { approved: true, itemIds: [itemId], mode: "once", password: PW });
          if (ev.type === "session_migrated") this.sid = ev.newSessionId;
          if (ev.type === "error" && sent) error = ev.message;
          if (ev.type === "done" && sent) (clearTimeout(timer), ws.close(), done(error || "ok"));
        };
      });
    },
  });
  const c = chat((await must("POST", sessions, { providerId: "codex" })).id);
  const history = async (sid: string) => (await must("GET", `${sessions}/${sid}/messages?providerId=codex`)) as any[];
  const said = (h: any) => (h.messages ?? h).filter((m: any) => m.content).map((m: any) => `${m.role}:${/[A-Z]+-?[A-Z]*\d+/.exec(m.content)?.[0] ?? m.content.slice(0, 30)}`).join(" ");

  if (what === "vault") {
    console.log("turn 1 (reads the vault):", await c.turn("READ-VAULT Q1"));
    // Straight on, inside the 3 s PPM waits before it cleans; silent for 7 s.
    console.log("turn 2 (at once, slow):  ", await c.turn("SLOW Q2"));
    await Bun.sleep(12_000);
    console.log("turn 3:                  ", await c.turn("Q3"));
    await Bun.sleep(8_000);
    const files = rollouts(`${root}/sessions`), text = files.map((f) => readFileSync(f, "utf8")).join("");
    const got = bodies.some((b) => b.includes(SECRET));
    console.log(`the AI got the value: ${got}; rollouts in the ${where} home: ${files.length}`);
    console.log(`the value in the rollout: ${count(text, SECRET)}; [vault:Mail]: ${count(text, "[vault:Mail]")}`);
    console.log("answers in the rollout:", ["Q1", "Q2", "Q3"].map((q) => `${q}=${text.includes("ANSWER to " + q)}`).join(" "));
    console.log("model saw in turn 3:", ["Q1", "Q2"].map((q) => `${q}=${bodies.at(-1)!.includes("ANSWER to " + q)}`).join(" "));
    console.log("history:", said(await history(c.sid)));
    const others = (readdirSync(root, { recursive: true }) as string[]).filter((f) => !f.includes("rollout-")).filter((f) => { try { return readFileSync(`${root}/${f}`).includes(SECRET); } catch { return false; } });
    console.log("other files of codex still holding the value:", others.join(", ") || "none");
  } else {
    for (const q of ["Q1", "Q2", "Q3"]) console.log(q, await c.turn(q));
    const h: any = await history(c.sid), list = h.messages ?? h;
    console.log("source:", said(h));
    const pick = (role: string, q: string) => list.find((m: any) => m.role === role && m.content.includes(q)).id;
    for (const [label, query, message] of [["fork at the answer to Q2", "", pick("assistant", "Q2")], ["edit Q3", "&mode=edit", pick("user", "Q3")], ["edit Q2", "&mode=edit", pick("user", "Q2")]] as const) {
      const r = await call("POST", `${sessions}/${c.sid}/fork?providerId=codex${query}`, { messageId: message });
      if (r.status >= 300) { console.log(`${label}: REFUSED ${r.status} ${JSON.stringify(r.body).slice(0, 300)}`); continue; }
      const f = chat(r.body.data.id);
      console.log(`${label}: ${r.status}; shows ${said(await history(f.sid))}`);
      console.log("   its next turn:", await f.turn("N1"), "| model sees", ["Q1", "Q2", "Q3", "N1"].filter((q) => bodies.at(-1)!.includes(`"${q}"`) || bodies.at(-1)!.includes(`\\n${q}"`)).join(" "), "| history", said(await history(f.sid)));
    }
    console.log("Q4", await c.turn("Q4"), "| source after:", said(await history(c.sid)));
  }
  const log = readFileSync(`${out}/server.log`, "utf8") + readFileSync(`${out}/server.err`, "utf8");
  console.log("the value in PPM's log:", count(log, SECRET), "| vault warnings:", log.split("\n").filter((l) => /vault/i.test(l) && /WARN/.test(l)).map((l) => l.slice(0, 200)).join(" // ") || "none");
} finally {
  server.kill("SIGTERM");
  await server.exited;
  api.stop(true);
}
process.exit(0);
