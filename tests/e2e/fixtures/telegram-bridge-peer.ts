// A disposable Telegram Bot API for the Assistant bridge contract: records every call (ids in order), takes messages
// and button presses at POST /__push and /__push_callback, and answers the next calls of a method from a script
// (`POST /__script {method, answers:[{status,body}]}`), so a conflict or a rate limit can be replayed.
// Writes its port to /scratch/peers.json as {ts:{telegram},rust:{telegram}} like notification-peers.ts.
import { writeFileSync } from "node:fs";

export function peer() {
  const seen: any[] = [];
  const updates: any[] = [];
  const waiters: (() => void)[] = [];
  const scripted: Record<string, { status: number; body: unknown }[]> = {};
  const filesById: Record<string, { file_path: string; bytes: Uint8Array }> = {};
  const filesByPath: Record<string, Uint8Array> = {};
  let nextUpdate = 100;
  let nextMessage = 500;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 60,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/__requests") return Response.json(seen);
      if (url.pathname === "/__script" && req.method === "POST") {
        const { method, answers } = await req.json();
        scripted[method] = answers;
        return Response.json({ ok: true });
      }
      if (url.pathname === "/__file" && req.method === "POST") {
        const { file_id, file_path, bytes_b64 } = await req.json();
        const bytes = new Uint8Array(Buffer.from(bytes_b64, "base64"));
        filesById[file_id] = { file_path, bytes };
        filesByPath[file_path] = bytes;
        return Response.json({ ok: true });
      }
      if ((url.pathname === "/__push" || url.pathname === "/__push_callback") && req.method === "POST") {
        const body = await req.json();
        const update = url.pathname === "/__push"
          ? { update_id: nextUpdate++, message: { message_id: nextMessage++, date: Math.floor(Date.now() / 1000), ...body } }
          : { update_id: nextUpdate++, callback_query: { id: "cq" + nextUpdate, ...body } };
        updates.push(update);
        for (const wake of waiters.splice(0)) wake();
        return Response.json({
          ok: true,
          update_id: update.update_id,
          ...(update.message ? { message_id: update.message.message_id } : {}),
        });
      }
      const fileMatch = /^\/file\/bot([^/]+)\/(.+)$/.exec(url.pathname);
      if (fileMatch && req.method === "GET") {
        const bytes = filesByPath[fileMatch[2]!];
        if (!bytes) return new Response("not found", { status: 404 });
        return new Response(bytes, { status: 200, headers: { "content-type": "application/octet-stream" } });
      }
      const match = /^\/bot([^/]+)\/(\w+)$/.exec(url.pathname);
      if (!match || req.method !== "POST") return new Response("not found", { status: 404 });
      const [, , method] = match;
      const contentType = req.headers.get("content-type") ?? "";
      let body: any;
      if (contentType.includes("multipart/form-data")) {
        const form = await req.formData();
        body = {};
        for (const [key, val] of form.entries()) {
          if (typeof val === "string") {
            if (key === "disable_notification") body[key] = val === "true";
            else if (key === "reply_parameters") {
              try { body[key] = JSON.parse(val); } catch { body[key] = val; }
            } else body[key] = val;
          } else {
            const bytes = new Uint8Array(await val.arrayBuffer());
            body[key] = {
              filename: val.name,
              mime: val.type,
              size: bytes.byteLength,
              text: bytes.byteLength <= 4096 ? new TextDecoder().decode(bytes) : "<binary>",
            };
          }
        }
      } else {
        body = await req.json();
      }
      if (method === "getUpdates") {
        const next = scripted[method]?.shift();
        seen.push({ method, offset: body.offset, timeout: body.timeout });
        if (next) return Response.json(next.body, { status: next.status });
        const offset = Number(body.offset) || 0;
        while (updates.length && updates[0].update_id < offset) updates.shift();
        if (!updates.length && body.timeout > 0) {
          await new Promise<void>((resolve) => {
            waiters.push(resolve);
            setTimeout(resolve, Math.min(body.timeout, 2) * 1000);
          });
        }
        return Response.json({ ok: true, result: updates.filter((u) => u.update_id >= offset) });
      }
      const entry: any = { method, body };
      seen.push(entry);
      const next = scripted[method]?.shift();
      if (next) return Response.json(next.body, { status: next.status });
      if (method === "getMe") return Response.json({ ok: true, result: { id: 1, is_bot: true, first_name: "Fixture", username: "fixture_bot" } });
      if (method === "getFile") {
        const f = filesById[body.file_id];
        if (!f) return Response.json({ ok: false, error_code: 400, description: "Bad Request: invalid file_id" }, { status: 400 });
        return Response.json({ ok: true, result: { file_id: body.file_id, file_path: f.file_path, file_size: f.bytes.byteLength } });
      }
      if (["sendMessage", "sendDocument", "sendAudio", "sendVoice"].includes(method)) {
        const message_id = nextMessage++;
        entry.message_id = message_id;
        return Response.json({ ok: true, result: { message_id } });
      }
      if (["answerCallbackQuery", "editMessageReplyMarkup", "editMessageText", "setMyCommands", "pinChatMessage", "unpinChatMessage", "deleteMessage"].includes(method)) return Response.json({ ok: true, result: true });
      return Response.json({ ok: false, error_code: 404, description: "Not Found" }, { status: 404 });
    },
  });
  return { port: server.port };
}

// Run as a script (the contract runner): two peers, ports in /scratch/peers.json. Imported (an e2e), it starts nothing.
if (import.meta.main) {
  writeFileSync("/scratch/peers.json", JSON.stringify({ ts: { telegram: peer().port, fcm: 0 }, rust: { telegram: peer().port, fcm: 0 } }));
  await new Promise(() => {});
}
