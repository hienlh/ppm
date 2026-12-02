// Disposable multi-bot Telegram Bot API peer that enforces Telegram's single-reader rule per botId:
// two concurrent long-poll `getUpdates` requests on the same botId immediately return HTTP 409 Conflict
// and record the conflict in `/__stats`. Used by `p8-telegram-connect.mjs`.
import { writeFileSync } from "node:fs";

function peer() {
  const seen: any[] = [];
  const updatesByBot = new Map<string, any[]>();
  const waitersByBot = new Map<string, (() => void)[]>();
  const activePollsByBot = new Map<string, number>();
  const maxConcurrentByBot: Record<string, number> = {};
  const conflictsByBot: Record<string, number> = {};
  let nextUpdate = 100;
  let nextMessage = 500;

  const updatesOf = (botId: string) => {
    let list = updatesByBot.get(botId);
    if (!list) {
      list = [];
      updatesByBot.set(botId, list);
    }
    return list;
  };
  const waitersOf = (botId: string) => {
    let list = waitersByBot.get(botId);
    if (!list) {
      list = [];
      waitersByBot.set(botId, list);
    }
    return list;
  };

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 60,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/__requests") return Response.json(seen);
      if (url.pathname === "/__stats") {
        return Response.json({ maxConcurrentByBot, conflictsByBot });
      }
      if (url.pathname === "/__push" && req.method === "POST") {
        const body = await req.json();
        const botId = String(body.botId ?? "123456789");
        delete body.botId;
        const update = {
          update_id: nextUpdate++,
          message: { message_id: nextMessage++, date: Math.floor(Date.now() / 1000), ...body },
        };
        updatesOf(botId).push(update);
        for (const wake of waitersOf(botId).splice(0)) wake();
        return Response.json({ ok: true, update_id: update.update_id });
      }

      const match = /^\/bot([^/]+)\/(\w+)$/.exec(url.pathname);
      if (!match || req.method !== "POST") return new Response("not found", { status: 404 });
      const [, token, method] = match;
      const botId = token!.split(":")[0]!;
      const body = await req.json();

      if (method === "getUpdates") {
        const offset = Number(body.offset) || 0;
        const timeout = Number(body.timeout) || 0;
        seen.push({ botId, method, offset, timeout });
        const updates = updatesOf(botId);
        while (updates.length && updates[0].update_id < offset) updates.shift();
        if (timeout > 0) {
          const cur = (activePollsByBot.get(botId) ?? 0) + 1;
          activePollsByBot.set(botId, cur);
          maxConcurrentByBot[botId] = Math.max(maxConcurrentByBot[botId] ?? 0, cur);
          if (cur > 1) {
            conflictsByBot[botId] = (conflictsByBot[botId] ?? 0) + 1;
            activePollsByBot.set(botId, cur - 1);
            return Response.json(
              { ok: false, error_code: 409, description: "Conflict: terminated by other getUpdates request" },
              { status: 409 },
            );
          }
          try {
            if (!updates.length) {
              await new Promise<void>((resolve) => {
                let done = false;
                const finish = () => {
                  if (done) return;
                  done = true;
                  resolve();
                };
                waitersOf(botId).push(finish);
                const timer = setTimeout(finish, Math.min(timeout, 2) * 1000);
                req.signal.addEventListener("abort", () => {
                  clearTimeout(timer);
                  finish();
                });
              });
            }
          } finally {
            activePollsByBot.set(botId, Math.max(0, (activePollsByBot.get(botId) ?? 1) - 1));
          }
        }
        return Response.json({ ok: true, result: updates.filter((u) => u.update_id >= offset) });
      }

      seen.push({ botId, method, body });
      if (method === "getMe") {
        const username = botId === "987654321" ? "notify_only_bot" : "shared_fixture_bot";
        return Response.json({ ok: true, result: { id: Number(botId) || 1, is_bot: true, first_name: "Fixture", username } });
      }
      if (method === "sendMessage") return Response.json({ ok: true, result: { message_id: nextMessage++ } });
      if (["setMyCommands", "answerCallbackQuery", "editMessageText", "editMessageReplyMarkup"].includes(method)) {
        return Response.json({ ok: true, result: true });
      }
      return Response.json({ ok: false, error_code: 404, description: "Not Found" }, { status: 404 });
    },
  });
  return { port: server.port };
}

writeFileSync(
  "/scratch/peers.json",
  JSON.stringify({ ts: { telegram: peer().port, fcm: 0 }, rust: { telegram: peer().port, fcm: 0 } }),
);
await new Promise(() => {});
