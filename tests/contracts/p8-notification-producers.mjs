// Paired contract fixture for real notification producers across chat, approvals, vault cards,
// specs, headless turns, stillUnseen delay suppression, and read-clears-feed sync.
// Compares both HTTP/WS/feed state AND exact ntfy payloads delivered by TS vs Rust.
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { call, check, compare, finish, globalEvents, PORTS, tokens } from "./basic-lib.mjs";

// One disposable loopback ntfy peer per side (each server validates /v1/health then POSTs JSON to /).
function startNtfyPeer() {
  const received = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/v1/health") {
        return Response.json({ healthy: true });
      }
      if (req.method === "POST") {
        const body = await req.json().catch(() => null);
        received.push(body);
        return Response.json({ id: "ntfy-" + received.length });
      }
      return new Response("not found", { status: 404 });
    },
  });
  return { url: `http://127.0.0.1:${server.port}`, received, stop: () => server.stop(true) };
}

const peers = { ts: startNtfyPeer(), rs: startNtfyPeer() };

async function waitFor(fn, label, timeoutMs = 15_000) {
  const end = Date.now() + timeoutMs;
  let last;
  while (Date.now() < end) {
    last = await fn();
    if (last) return last;
    await Bun.sleep(50);
  }
  throw new Error(`timed out waiting for ${label} (last=${JSON.stringify(last)})`);
}

function normNtfy(msg, sessionId) {
  let raw = JSON.stringify(msg)
    .replace(/localhost:\d+/g, "localhost:PORT");
  if (sessionId) raw = raw.split(sessionId).join("SID");
  const parsed = JSON.parse(raw);
  if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
    return Object.fromEntries(Object.keys(parsed).sort().map((k) => [k, parsed[k]]));
  }
  return parsed;
}

async function waitNtfy(side, startIdx, pred, label) {
  return waitFor(() => peers[side].received.slice(startIdx).find(pred), `${side} ${label}`);
}

function normFeedRow(row, sessionId) {
  if (!row) return null;
  let out = {
    kind: row.kind,
    project: row.project,
    sessionId: row.sessionId ? (sessionId && row.sessionId === sessionId ? "SID" : "OTHER_SID") : null,
    scheduleId: row.scheduleId,
    title: row.title,
    body: row.body,
    read: row.read,
  };
  if (sessionId && typeof out.body === "string") {
    out.body = out.body.split(sessionId).join("SID");
  }
  return out;
}

async function openChat(side, project, sessionId) {
  const url = `ws://127.0.0.1:${PORTS[side]}/ws/project/${encodeURIComponent(project)}/chat/${encodeURIComponent(sessionId)}?providerId=claude&token=${encodeURIComponent(tokens[side])}`;
  const ws = new WebSocket(url);
  const frames = [];
  ws.onmessage = (e) => {
    try { frames.push(JSON.parse(String(e.data))); } catch {}
  };
  await new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(`${side}: chat ws open timeout`)), 10_000);
    ws.onopen = () => { clearTimeout(t); resolve(); };
    ws.onerror = () => { clearTimeout(t); reject(new Error(`${side}: chat ws error`)); };
  });
  await waitFor(() => frames.some((f) => f.type === "session_state"), `${side} session_state`);
  return { ws, frames };
}

const globalWs = await globalEvents();

try {
  // 0. Setup project + notifications settings (delay_seconds=0, ntfy enabled, telegram off).
  for (const side of ["ts", "rs"]) {
    const dir = `/scratch/notif-prod-${side}`;
    mkdirSync(dir, { recursive: true });
    assert.equal((await call(side, "/api/projects", "POST", { name: "notifproj", path: dir })).status, 201);
    assert.equal((await call(side, "/api/notifications/settings", "PUT", {
      delay_seconds: 0,
      ntfy: true,
      telegram: false,
    })).status, 200);
    assert.equal((await call(side, "/api/notifications/ntfy", "PUT", {
      server: peers[side].url,
      topic: "producers",
    })).status, 200);
    assert.equal((await call(side, "/api/settings/ai", "PUT", {
      providers: { claude: { permission_mode: "default" } },
      ppm_tools: { vault_list: true, vault_read: true, vault_propose: true },
    })).status, 200);
  }

  const createChat = async (title) => {
    const ids = {};
    for (const side of ["ts", "rs"]) {
      const r = await call(side, "/api/project/notifproj/chat/sessions", "POST", { providerId: "claude", title });
      assert.equal(r.status, 201);
      ids[side] = r.body.data.id;
    }
    return ids;
  };

  // 1. Chat `done` producer + unread mark + global WS + POST .../read clears feed row.
  const doneIds = await createChat("Done Chat");
  globalWs.clear();
  const ntfyStart1 = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  for (const side of ["ts", "rs"]) {
    const { ws, frames } = await openChat(side, "notifproj", doneIds[side]);
    try {
      ws.send(JSON.stringify({
        type: "message",
        content: "hello notification world",
        permissionMode: "bypassPermissions",
        clientMessageId: crypto.randomUUID(),
      }));
      await waitFor(() => frames.some((f) => f.type === "done"), `${side} done turn`);
    } finally {
      ws.close();
    }
  }
  const doneNtfy = {};
  for (const side of ["ts", "rs"]) {
    const m = await waitNtfy(side, ntfyStart1[side], (r) => r?.click?.includes(doneIds[side]), "done ntfy");
    doneNtfy[side] = normNtfy(m, doneIds[side]);
  }
  check("chat done ntfy payload matches TS==Rust", JSON.stringify(doneNtfy.rs) === JSON.stringify(doneNtfy.ts), doneNtfy);
  check("chat done emits session:unread_changed on /ws/global", await globalWs.seen("session:unread_changed"), globalWs.out);
  check("chat done emits notifications:feed_changed on /ws/global", await globalWs.seen("notifications:feed_changed"), globalWs.out);

  const unread1 = {};
  const feed1 = {};
  for (const side of ["ts", "rs"]) {
    const u = await call(side, "/api/project/notifproj/chat/sessions/unread", "GET");
    assert.equal(u.status, 200);
    const entry = u.body.data.find((e) => e.sessionId === doneIds[side]);
    unread1[side] = entry ? { unreadCount: entry.unreadCount, unreadType: entry.unreadType, projectName: entry.projectName, sessionTitle: entry.sessionTitle } : null;
    const f = await call(side, "/api/notifications/feed?limit=5", "GET");
    assert.equal(f.status, 200);
    feed1[side] = normFeedRow(f.body.data.rows.find((r) => r.sessionId === doneIds[side] && r.kind === "done"), doneIds[side]);
  }
  check("chat done marks session_unread TS==Rust", JSON.stringify(unread1.rs) === JSON.stringify(unread1.ts) && unread1.rs?.unreadType === "done", unread1);
  check("chat done records feed row TS==Rust", JSON.stringify(feed1.rs) === JSON.stringify(feed1.ts) && feed1.rs?.title === "Chat completed" && feed1.rs?.read === false, feed1);

  // POST .../read must clear BOTH session_unread and notification_feed row + emit feed_changed.
  globalWs.clear();
  const afterRead = {};
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, `/api/project/notifproj/chat/sessions/${doneIds[side]}/read`, "POST", {})).status, 200);
    const u = await call(side, "/api/project/notifproj/chat/sessions/unread", "GET");
    const f = await call(side, "/api/notifications/feed?limit=5", "GET");
    afterRead[side] = {
      stillUnread: u.body.data.some((e) => e.sessionId === doneIds[side]),
      feedRow: normFeedRow(f.body.data.rows.find((r) => r.sessionId === doneIds[side] && r.kind === "done"), doneIds[side]),
    };
  }
  check("POST /read clears unread and marks feed row read TS==Rust",
    JSON.stringify(afterRead.rs) === JSON.stringify(afterRead.ts)
      && afterRead.rs.stillUnread === false
      && afterRead.rs.feedRow?.read === true,
    afterRead,
  );
  check("POST /read broadcasts notifications:feed_changed on both", await globalWs.seen("notifications:feed_changed"), globalWs.out);

  // 2. Headless REST turn: default notifyOnDone=false suppresses `done` notification (still marks unread);
  // notifyOnDone=true sends `Chat completed`.
  const headlessIds = await createChat("Headless Chat");
  const ntfyStartSilent = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  for (const side of ["ts", "rs"]) {
    const r = await call(side, `/api/project/notifproj/chat/sessions/${headlessIds[side]}/messages`, "POST", {
      content: "headless silent run",
      permissionMode: "bypassPermissions",
    });
    assert.equal(r.status, 202, `${side}: ${JSON.stringify(r)}`);
  }
  for (const side of ["ts", "rs"]) {
    await waitFor(async () => {
      const u = await call(side, "/api/project/notifproj/chat/sessions/unread", "GET");
      return u.body?.data?.some((e) => e.sessionId === headlessIds[side] && e.unreadType === "done");
    }, `${side} headless silent unread`);
  }
  await Bun.sleep(400);
  check("headless turn without notifyOnDone sends no done ntfy TS==Rust",
    peers.ts.received.length === ntfyStartSilent.ts && peers.rs.received.length === ntfyStartSilent.rs,
    { tsDelta: peers.ts.received.length - ntfyStartSilent.ts, rsDelta: peers.rs.received.length - ntfyStartSilent.rs },
  );
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, `/api/project/notifproj/chat/sessions/${headlessIds[side]}/read`, "POST", {})).status, 200);
  }
  const ntfyStartLoud = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  for (const side of ["ts", "rs"]) {
    const r = await call(side, `/api/project/notifproj/chat/sessions/${headlessIds[side]}/messages`, "POST", {
      content: "headless loud run",
      permissionMode: "bypassPermissions",
      notifyOnDone: true,
    });
    assert.equal(r.status, 202);
  }
  const loudNtfy = {};
  for (const side of ["ts", "rs"]) {
    const m = await waitNtfy(side, ntfyStartLoud[side], (r) => r?.click?.includes(headlessIds[side]), "headless notifyOnDone ntfy");
    loudNtfy[side] = normNtfy(m, headlessIds[side]);
  }
  check("headless turn with notifyOnDone=true sends done ntfy TS==Rust", JSON.stringify(loudNtfy.rs) === JSON.stringify(loudNtfy.ts), loudNtfy);

  // 3. Chat `approval_request` (Bash) -> high priority ntfy + command detail + unreadType="approval_request".
  const bashIds = await createChat("Bash Approval Chat");
  const ntfyStartBash = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  const bashUnread = {};
  const bashFeed = {};
  const bashNtfy = {};
  for (const side of ["ts", "rs"]) {
    const { ws, frames } = await openChat(side, "notifproj", bashIds[side]);
    try {
      ws.send(JSON.stringify({
        type: "message",
        content: "RUN: printf x >> notify-bash-check",
        permissionMode: "default",
        clientMessageId: crypto.randomUUID(),
      }));
      const card = await waitFor(() => frames.find((f) => f.type === "approval_request"), `${side} bash approval card`);
      const m = await waitNtfy(side, ntfyStartBash[side], (r) => r?.click?.includes(bashIds[side]) && r?.priority === 4, "bash approval ntfy");
      bashNtfy[side] = normNtfy(m, bashIds[side]);
      const u = await call(side, "/api/project/notifproj/chat/sessions/unread", "GET");
      const entry = u.body.data.find((e) => e.sessionId === bashIds[side]);
      bashUnread[side] = entry ? { unreadType: entry.unreadType, projectName: entry.projectName } : null;
      const f = await call(side, "/api/notifications/feed?limit=5", "GET");
      bashFeed[side] = normFeedRow(f.body.data.rows.find((r) => r.sessionId === bashIds[side] && r.kind === "approval"), bashIds[side]);
      ws.send(JSON.stringify({ type: "approval_response", requestId: card.requestId, approved: false }));
      await waitFor(() => frames.some((f) => f.type === "done"), `${side} bash turn end`);
    } finally {
      ws.close();
    }
  }
  check("Bash approval ntfy (priority=4 + command) matches TS==Rust",
    JSON.stringify(bashNtfy.rs) === JSON.stringify(bashNtfy.ts) && bashNtfy.rs.priority === 4 && bashNtfy.rs.message.includes("printf x >> notify-bash-check"),
    bashNtfy,
  );
  check("Bash approval unreadType matches TS==Rust", JSON.stringify(bashUnread.rs) === JSON.stringify(bashUnread.ts) && bashUnread.rs?.unreadType === "approval_request", bashUnread);
  check("Bash approval feed row matches TS==Rust", JSON.stringify(bashFeed.rs) === JSON.stringify(bashFeed.ts) && bashFeed.rs?.title === "Waiting for approval", bashFeed);

  // 4. Chat `question` (AskUserQuestion) -> high priority ntfy + first question (+1 more) + unreadType="question".
  const qIds = await createChat("Question Chat");
  const ntfyStartQ = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  const qUnread = {};
  const qFeed = {};
  const qNtfy = {};
  const askPrompt = "TOOL: " + JSON.stringify({
    name: "AskUserQuestion",
    input: {
      questions: [
        {
          question: "Which port should we bind?",
          header: "Port",
          options: [{ label: "8080", description: "Default" }, { label: "9090", description: "Alt" }],
          multiSelect: false,
        },
        {
          question: "Enable TLS?",
          header: "TLS",
          options: [{ label: "Yes", description: "HTTPS" }, { label: "No", description: "HTTP" }],
          multiSelect: false,
        },
      ],
    },
  });
  for (const side of ["ts", "rs"]) {
    const { ws, frames } = await openChat(side, "notifproj", qIds[side]);
    try {
      ws.send(JSON.stringify({
        type: "message",
        content: askPrompt,
        permissionMode: "default",
        clientMessageId: crypto.randomUUID(),
      }));
      const card = await waitFor(() => frames.find((f) => f.type === "approval_request"), `${side} AskUserQuestion card`);
      const m = await waitNtfy(side, ntfyStartQ[side], (r) => r?.click?.includes(qIds[side]) && r?.priority === 4, "question ntfy");
      qNtfy[side] = normNtfy(m, qIds[side]);
      const u = await call(side, "/api/project/notifproj/chat/sessions/unread", "GET");
      const entry = u.body.data.find((e) => e.sessionId === qIds[side]);
      qUnread[side] = entry ? { unreadType: entry.unreadType, projectName: entry.projectName } : null;
      const f = await call(side, "/api/notifications/feed?limit=5", "GET");
      qFeed[side] = normFeedRow(f.body.data.rows.find((r) => r.sessionId === qIds[side] && r.kind === "question"), qIds[side]);
      ws.send(JSON.stringify({ type: "approval_response", requestId: card.requestId, approved: false }));
      await waitFor(() => frames.some((f) => f.type === "done"), `${side} question turn end`);
    } finally {
      ws.close();
    }
  }
  check("AskUserQuestion ntfy (priority=4 + '(+1 more)') matches TS==Rust",
    JSON.stringify(qNtfy.rs) === JSON.stringify(qNtfy.ts) && qNtfy.rs.priority === 4 && qNtfy.rs.message.includes("Which port should we bind? (+1 more)"),
    qNtfy,
  );
  check("AskUserQuestion unreadType matches TS==Rust", JSON.stringify(qUnread.rs) === JSON.stringify(qUnread.ts) && qUnread.rs?.unreadType === "question", qUnread);
  check("AskUserQuestion feed row matches TS==Rust", JSON.stringify(qFeed.rs) === JSON.stringify(qFeed.ts) && qFeed.rs?.title === "AI has a question", qFeed);

  // 5. Vault card (`ppm:vault`) notification redaction: never leaks item name, tier, purpose, or secret value.
  const VAULT_PW = "synthetic-notif-vault-pw-01";
  const VAULT_ITEM_NAME = "Sensitive Passport Entry";
  const VAULT_PURPOSE = "TOP-SECRET-UNLOCK-PURPOSE-42";
  const VAULT_VALUE = "CANARY-VAULT-SECRET-998877";
  const vaultItemIds = {};
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/vault/tiers/secure/enable", "POST", { password: VAULT_PW })).status, 200);
    const created = await call(side, "/api/vault/items", "POST", {
      tier: "secure",
      name: VAULT_ITEM_NAME,
      kind: "passport",
      value: VAULT_VALUE,
      password: VAULT_PW,
    });
    assert.equal(created.status, 200);
    vaultItemIds[side] = created.body.data.id;
    assert.equal((await call(side, "/api/vault/lock", "POST", {})).status, 200);
  }
  const vaultIds = await createChat("Vault Chat");
  const ntfyStartVault = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  const vaultNtfy = {};
  const vaultFeed = {};
  for (const side of ["ts", "rs"]) {
    const { ws, frames } = await openChat(side, "notifproj", vaultIds[side]);
    try {
      ws.send(JSON.stringify({
        type: "message",
        content: `VAULTTOOL: ${JSON.stringify({ name: "vault_read", input: { items: [vaultItemIds[side]], purpose: VAULT_PURPOSE } })}`,
        permissionMode: "bypassPermissions",
        clientMessageId: crypto.randomUUID(),
      }));
      const card = await waitFor(() => frames.find((f) => f.type === "approval_request" && f.tool === "ppm:vault"), `${side} ppm:vault card`);
      const m = await waitNtfy(side, ntfyStartVault[side], (r) => r?.click?.includes(vaultIds[side]) && r?.priority === 4, "vault ntfy");
      vaultNtfy[side] = normNtfy(m, vaultIds[side]);
      const f = await call(side, "/api/notifications/feed?limit=5", "GET");
      vaultFeed[side] = normFeedRow(f.body.data.rows.find((r) => r.sessionId === vaultIds[side] && r.title === "PPM vault"), vaultIds[side]);
      assert.equal((await call(side, `/api/vault/cards/${card.requestId}`, "POST", { approved: false })).status, 200);
      await waitFor(() => frames.some((f) => f.type === "done"), `${side} vault turn end`);
    } finally {
      ws.close();
    }
  }
  const vaultSerialized = JSON.stringify(vaultNtfy.rs) + JSON.stringify(vaultFeed.rs);
  check("ppm:vault notification matches TS==Rust and leaks no item/purpose/secret",
    JSON.stringify(vaultNtfy.rs) === JSON.stringify(vaultNtfy.ts)
      && JSON.stringify(vaultFeed.rs) === JSON.stringify(vaultFeed.ts)
      && vaultFeed.rs?.title === "PPM vault"
      && vaultFeed.rs?.body === "Unlock needed in the PPM vault"
      && !vaultSerialized.includes(VAULT_ITEM_NAME)
      && !vaultSerialized.includes(VAULT_PURPOSE)
      && !vaultSerialized.includes(VAULT_VALUE),
    { vaultNtfy, vaultFeed },
  );

  // 6. Spec `spec_review` producer on submit/requirements -> priority=4 + feed row kind="approval".
  const ntfyStartSpec = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  await compare("create spec for review notify", "/api/project/notifproj/specs", "POST", { title: "Notify Spec" }, {
    expectStatus: 201,
    normalize: (r) => ({ ...r, body: r.body?.ok ? { ...r.body, data: { slug: r.body.data.slug, title: r.body.data.title } } : r.body }),
  });
  await compare("submit spec requirements", "/api/project/notifproj/specs/notify-spec/submit/requirements", "POST", {}, {
    expectStatus: 200,
    normalize: (r) => ({ ...r, body: r.body?.ok ? { ...r.body, data: { message: r.body.data.message, submitted: r.body.data.spec?.phases?.requirements?.submitted } } : r.body }),
  });
  const specNtfy = {};
  const specFeed = {};
  for (const side of ["ts", "rs"]) {
    const m = await waitNtfy(side, ntfyStartSpec[side], (r) => r?.title?.includes("Spec waiting for your approval"), "spec_review ntfy");
    specNtfy[side] = normNtfy(m, null);
    const f = await call(side, "/api/notifications/feed?limit=5", "GET");
    specFeed[side] = normFeedRow(f.body.data.rows.find((r) => r.title === "Spec waiting for your approval"), null);
  }
  check("spec_review ntfy (priority=4) matches TS==Rust",
    JSON.stringify(specNtfy.rs) === JSON.stringify(specNtfy.ts) && specNtfy.rs.priority === 4 && specNtfy.rs.message.includes("Notify Spec — requirements.md"),
    specNtfy,
  );
  check("spec_review feed row matches TS==Rust",
    JSON.stringify(specFeed.rs) === JSON.stringify(specFeed.ts) && specFeed.rs?.kind === "approval",
    specFeed,
  );

  // 7. Delay + stillUnseen suppression: marking session read before delay expires drops the `done` alert.
  for (const side of ["ts", "rs"]) {
    assert.equal((await call(side, "/api/notifications/settings", "PUT", { delay_seconds: 2 })).status, 200);
  }
  const seenIds = await createChat("Seen Before Delay");
  const ntfyStartSeen = { ts: peers.ts.received.length, rs: peers.rs.received.length };
  for (const side of ["ts", "rs"]) {
    const { ws, frames } = await openChat(side, "notifproj", seenIds[side]);
    try {
      ws.send(JSON.stringify({
        type: "message",
        content: "read me quickly",
        permissionMode: "bypassPermissions",
        clientMessageId: crypto.randomUUID(),
      }));
      await waitFor(() => frames.some((f) => f.type === "done"), `${side} seen turn`);
      // Wait for unread mark to land, then mark read well before the 2 s delay elapses.
      await waitFor(async () => {
        const u = await call(side, "/api/project/notifproj/chat/sessions/unread", "GET");
        return u.body?.data?.some((e) => e.sessionId === seenIds[side]);
      }, `${side} seen unread`);
      assert.equal((await call(side, `/api/project/notifproj/chat/sessions/${seenIds[side]}/read`, "POST", {})).status, 200);
    } finally {
      ws.close();
    }
  }
  await Bun.sleep(2500);
  check("stillUnseen suppresses done alert once marked read before delay TS==Rust",
    !peers.ts.received.slice(ntfyStartSeen.ts).some((r) => r?.click?.includes(seenIds.ts))
      && !peers.rs.received.slice(ntfyStartSeen.rs).some((r) => r?.click?.includes(seenIds.rs)),
    {
      tsSeen: peers.ts.received.slice(ntfyStartSeen.ts).filter((r) => r?.click?.includes(seenIds.ts)),
      rsSeen: peers.rs.received.slice(ntfyStartSeen.rs).filter((r) => r?.click?.includes(seenIds.rs)),
    },
  );
} finally {
  globalWs.close();
  peers.ts.stop();
  peers.rs.stop();
}

finish("p8-notification-producers");
