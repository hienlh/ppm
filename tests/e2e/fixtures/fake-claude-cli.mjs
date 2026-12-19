#!/usr/bin/env node
// A stand-in for the Claude CLI (stream-json), in Node so it runs on Windows too (PPM starts a .mjs CLI with node there).
// The same contract as ai-messaging-fake-claude.py: it reads the MCP servers PPM gives it (`--mcp-config`), and for
// every line `CALL <server> <tool> <json args>` in a user message it calls that tool on PPM's real endpoint with PPM's own
// token, shows the call as a tool_use / tool_result pair (so PPM draws the tool card), and answers "noted". Every input is
// written to inputs.jsonl and every call to calls.jsonl beside this file, with the chat id, and the transcript the real
// CLI keeps is written too (PPM reads a finished turn's history from it).
import { appendFileSync, mkdirSync, readFileSync, realpathSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { homedir } from "node:os";
import { randomUUID } from "node:crypto";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

// Beside this script, or beside the executable when it is compiled into one (`bun build --compile`): PPM starts the CLI
// itself on Windows, so there it must be an .exe.
const here = /^(node|bun)(\.exe)?$/i.test(basename(process.execPath)) ? dirname(fileURLToPath(import.meta.url)) : dirname(process.execPath);
const servers = {};
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === "--mcp-config" && i + 1 < argv.length) {
    try {
      const raw = argv[i + 1];
      Object.assign(servers, (raw.trimStart().startsWith("{") ? JSON.parse(raw) : JSON.parse(readFileSync(raw, "utf8"))).mcpServers ?? {});
    } catch (e) {
      servers.unreadable = { error: String(e) };
    }
  }
}

const log = (name, o) => appendFileSync(join(here, name), JSON.stringify(o) + "\n");
const send = (o) => process.stdout.write(JSON.stringify(o) + "\n");
const textOf = (c) => (typeof c === "string" ? c : c.filter((b) => b.type === "text").map((b) => b.text ?? "").join("\n"));

async function call(server, tool, args) {
  const s = servers[server];
  if (!s?.url) return { isError: true, content: [{ type: "text", text: "no server " + server }] };
  try {
    const r = await fetch(s.url, {
      method: "POST",
      headers: { "Content-Type": "application/json", Accept: "application/json, text/event-stream", ...(s.headers ?? {}) },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: tool, arguments: args } }),
    });
    const out = await r.json();
    return out.result ?? { isError: true, content: [{ type: "text", text: JSON.stringify(out.error) }] };
  } catch (e) {
    return { isError: true, content: [{ type: "text", text: "call failed: " + e }] };
  }
}

const lastUuid = {};
function transcript(sid, role, content) {
  const base = process.env.CLAUDE_CONFIG_DIR || join(homedir(), ".claude");
  const folder = join(base, "projects", realpathSync(process.cwd()).replace(/[^A-Za-z0-9]/g, "-"));
  mkdirSync(folder, { recursive: true });
  const me = randomUUID();
  const line = { type: role, uuid: me, parentUuid: lastUuid[sid] ?? null, sessionId: sid, cwd: process.cwd(), timestamp: new Date().toISOString(), message: { role, content } };
  if (role === "assistant") Object.assign(line.message, { id: "msg_" + me.slice(0, 8), type: "message", model: "fake" });
  appendFileSync(join(folder, sid + ".jsonl"), JSON.stringify(line) + "\n");
  lastUuid[sid] = me;
}

let n = 0;
const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
for await (const line of rl) {
  const raw = line.replace(/^﻿/, "");
  if (!raw.trim()) continue;
  const m = JSON.parse(raw);
  if (m.type === "control_request") {
    send({ type: "control_response", response: { subtype: "success", request_id: m.request_id, response: {} } });
    continue;
  }
  if (m.type !== "user") continue;
  const sid = m.session_id;
  const text = textOf(m.message.content);
  log("inputs.jsonl", { sid, text, servers: Object.keys(servers).sort() });
  transcript(sid, "user", m.message.content);
  for (const line of text.split(/\r?\n/).map((l) => l.trim()).filter((l) => l.startsWith("CALL "))) {
    const [, server, tool, ...rest] = line.split(" ");
    const args = JSON.parse(rest.join(" "));
    n += 1;
    const use = { type: "tool_use", id: `toolu_${n}`, name: `mcp__${server}__${tool}`, input: args };
    send({ type: "assistant", session_id: sid, parent_tool_use_id: null, uuid: `t-${n}`, message: { id: `mt-${n}`, role: "assistant", content: [use] } });
    transcript(sid, "assistant", [use]);
    const result = await call(server, tool, args);
    log("calls.jsonl", { sid, tool, args, result });
    const back = { type: "tool_result", tool_use_id: `toolu_${n}`, content: result.content ?? [], is_error: !!result.isError };
    transcript(sid, "user", [back]);
    send({ type: "user", session_id: sid, parent_tool_use_id: null, uuid: `r-${n}`, message: { role: "user", content: [back] } });
  }
  n += 1;
  // The answer streams first, as the real CLI's does: PPM reads a turn's final text from these deltas.
  send({ type: "stream_event", session_id: sid, parent_tool_use_id: null, event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "noted" } } });
  send({ type: "assistant", session_id: sid, parent_tool_use_id: null, uuid: `a-${n}`, message: { id: `m-${n}`, role: "assistant", content: [{ type: "text", text: "noted" }] } });
  transcript(sid, "assistant", [{ type: "text", text: "noted" }]);
  send({ type: "result", subtype: "success", session_id: sid, is_error: false, result: "noted", num_turns: 1 });
}
