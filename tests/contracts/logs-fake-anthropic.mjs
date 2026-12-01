// Synthetic Anthropic Messages API for the p10-logs-issues paired fixture.
// Accepts only the two fixture account keys (fixture-alice, fixture-bob), records each call's
// token and prompt kind, and answers with deterministic JSON for both issues-analyze and report-draft.
const VALID_KEYS = new Set(["fixture-alice", "fixture-bob"]);
const enc = new TextEncoder();
const sse = (event, data) => enc.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);

function streamReply(text, model) {
  return new ReadableStream({
    start(controller) {
      const id = "msg_logs_fixture";
      const usage = { input_tokens: 15, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };
      controller.enqueue(sse("message_start", {
        type: "message_start",
        message: { id, type: "message", role: "assistant", model, content: [], stop_reason: null, stop_sequence: null, usage },
      }));
      controller.enqueue(sse("content_block_start", { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }));
      controller.enqueue(sse("content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } }));
      controller.enqueue(sse("content_block_stop", { type: "content_block_stop", index: 0 }));
      controller.enqueue(sse("message_delta", { type: "message_delta", delta: { stop_reason: "end_turn", stop_sequence: null }, usage: { output_tokens: 25 } }));
      controller.enqueue(sse("message_stop", { type: "message_stop" }));
      controller.close();
    },
  });
}

function systemText(body) {
  if (typeof body?.system === "string") return body.system;
  if (Array.isArray(body?.system)) return body.system.map((b) => (typeof b === "string" ? b : b?.text ?? "")).join("\n");
  return "";
}

const requests = [];

const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  idleTimeout: 0,
  async fetch(req) {
    const url = new URL(req.url);
    if (url.pathname === "/_requests" && req.method === "GET") {
      return Response.json({ requests });
    }
    if (url.pathname === "/_reset" && req.method === "POST") {
      requests.length = 0;
      return Response.json({ ok: true });
    }
    if (url.pathname === "/v1/messages" && req.method === "POST") {
      const token = (req.headers.get("authorization") ?? "").replace(/^Bearer\s+/i, "") || req.headers.get("x-api-key") || "";
      if (!VALID_KEYS.has(token)) {
        requests.push({ token, kind: "rejected", status: 401 });
        return Response.json({ type: "error", error: { type: "authentication_error", message: "Invalid API key" } }, { status: 401 });
      }
      const body = await req.json().catch(() => ({}));
      const sys = systemText(body);
      const isDraft = sys.includes("You write GitHub bug reports");
      const isIssues = sys.includes("You sort the errors and warnings");
      const kind = isDraft ? "draft" : isIssues ? "issues" : "other";
      requests.push({ token, kind, status: 200 });
      const reply = isDraft
        ? JSON.stringify({
            title: "Fixture chat crash report",
            labels: ["bug", "nonexistent-label"],
            what: "Chat failed at 00:00:00 with redacted token.",
            steps: "1. Open chat\n2. Click send",
            expected: "Message succeeds.",
          })
        : JSON.stringify({
            issues: [
              {
                patterns: ["P1"],
                cls: "bug",
                title: "Fixture sorted primary issue",
                area: "Shell",
                why: "Pattern P1 failed repeatedly in the fixture log.",
              },
              {
                patterns: ["P2"],
                cls: "setup",
                title: "Fixture sorted setup issue",
                area: "Accounts",
                why: "Pattern P2 retried after 429.",
                fix: "Check the configured accounts.",
              },
            ],
            attach: [],
          });
      return new Response(streamReply(reply, body?.model ?? "claude-haiku-4-5"), {
        status: 200,
        headers: { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" },
      });
    }
    return new Response("not found", { status: 404 });
  },
});

await Bun.write("/scratch/logs-fake-url", `http://127.0.0.1:${server.port}`);
