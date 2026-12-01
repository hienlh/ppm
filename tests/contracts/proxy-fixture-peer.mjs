import assert from "node:assert/strict";
import net from "node:net";
import http from "node:http";

assert.equal(process.env.HOME, "/scratch/home");

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (req.url !== "api.anthropic.com:443") {
    socket.destroy();
    return;
  }
  const upstream = net.connect(18445, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18446, "127.0.0.1");

Bun.serve({
  hostname: "127.0.0.1",
  port: 18445,
  tls: {
    key: Bun.file("/scratch/peer.key"),
    cert: Bun.file("/scratch/peer.pem"),
  },
  async fetch(request) {
    const path = new URL(request.url).pathname;
    if (path === "/health") return new Response("ok");

    const apiKey = request.headers.get("x-api-key") ?? "";
    const hadClientAuth = request.headers.get("authorization") !== null;
    const version = request.headers.get("anthropic-version") ?? "";

    if (apiKey === "sk-ant-api03-synthetic-rate-limit") {
      return Response.json(
        { type: "error", error: { type: "rate_limit_error", message: "Synthetic 429 rate limit" } },
        { status: 429, headers: { "retry-after": "60" } },
      );
    }
    if (apiKey === "sk-ant-api03-synthetic-bad-auth") {
      return Response.json(
        { type: "error", error: { type: "authentication_error", message: "Synthetic 401 auth error" } },
        { status: 401 },
      );
    }
    if (apiKey !== "sk-ant-api03-synthetic-valid") {
      return Response.json(
        { type: "error", error: { type: "authentication_error", message: "Unexpected key" } },
        { status: 401 },
      );
    }

    const body = await request.json();

    if (path === "/v1/messages/count_tokens") {
      return Response.json({ input_tokens: 42 });
    }

    if (path === "/v1/messages") {
      if (body.stream === true) {
        const encoder = new TextEncoder();
        const stream = new ReadableStream({
          async start(controller) {
            controller.enqueue(encoder.encode(
              `event: message_start\ndata: ${JSON.stringify({
                type: "message_start",
                message: {
                  id: "msg_fixture_stream",
                  type: "message",
                  role: "assistant",
                  model: body.model ?? "claude-sonnet-4-6",
                  content: [],
                  stop_reason: null,
                  stop_sequence: null,
                  usage: { input_tokens: 10, output_tokens: 0 },
                },
              })}\n\n`,
            ));
            controller.enqueue(encoder.encode(
              `event: content_block_start\ndata: ${JSON.stringify({
                type: "content_block_start",
                index: 0,
                content_block: { type: "text", text: "" },
              })}\n\n`,
            ));
            controller.enqueue(encoder.encode(
              `event: content_block_delta\ndata: ${JSON.stringify({
                type: "content_block_delta",
                index: 0,
                delta: { type: "text_delta", text: "chunk-one-" },
              })}\n\n`,
            ));
            // Pause before chunk two so the fixture verifies incremental streaming (no buffering to EOF).
            await Bun.sleep(300);
            controller.enqueue(encoder.encode(
              `event: content_block_delta\ndata: ${JSON.stringify({
                type: "content_block_delta",
                index: 0,
                delta: { type: "text_delta", text: "chunk-two" },
              })}\n\n`,
            ));
            controller.enqueue(encoder.encode(
              `event: content_block_stop\ndata: ${JSON.stringify({ type: "content_block_stop", index: 0 })}\n\n`,
            ));
            controller.enqueue(encoder.encode(
              `event: message_delta\ndata: ${JSON.stringify({
                type: "message_delta",
                delta: { stop_reason: "end_turn", stop_sequence: null },
                usage: { output_tokens: 6 },
              })}\n\n`,
            ));
            controller.enqueue(encoder.encode(
              `event: message_stop\ndata: ${JSON.stringify({ type: "message_stop" })}\n\n`,
            ));
            controller.close();
          },
        });
        return new Response(stream, {
          status: 200,
          headers: {
            "content-type": "text/event-stream",
            "cache-control": "no-cache",
          },
        });
      }

      return Response.json({
        id: "msg_fixture_direct",
        type: "message",
        role: "assistant",
        model: body.model ?? "claude-sonnet-4-6",
        content: [
          {
            type: "text",
            text: `direct-ok|authStripped=${!hadClientAuth}|ver=${version}`,
          },
        ],
        stop_reason: "end_turn",
        stop_sequence: null,
        usage: { input_tokens: 11, output_tokens: 7 },
      });
    }

    return Response.json({ type: "error", error: { type: "not_found_error", message: "unknown" } }, { status: 404 });
  },
});
