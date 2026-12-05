// A stand-in for api.anthropic.com for the Stop measurement. The user message holding FIRST is answered, by
// scenario, with a slow text stream (one delta per 100 ms for 8 s) or a Bash `sleep 8` tool call; a tool result
// after FIRST gets a slow text stream; SECOND and anything else get "ok" at once. Records when each request came.
const enc = new TextEncoder();
const sse = (event: string, data: unknown) => enc.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);

export type Scenario = "stream" | "tool";
export interface Fake {
  url: string;
  scenario: Scenario;
  log: { at: number; kind: string }[];
  firstDeltaAt: number | null;
  toolSentAt: number | null;
  stop(): void;
}

const textOf = (c: unknown): string =>
  typeof c === "string" ? c : Array.isArray(c) ? c.map((b: any) => (b?.type === "text" ? b.text : "")).join("\n") : "";

export function startFake(port: number): Fake {
  const fake: Fake = { url: "", scenario: "stream", log: [], firstDeltaAt: null, toolSentAt: null, stop: () => {} };
  const head = (c: ReadableStreamDefaultController<Uint8Array>) =>
    c.enqueue(sse("message_start", {
      type: "message_start",
      message: { id: `msg_${crypto.randomUUID().slice(0, 8)}`, type: "message", role: "assistant", model: "claude-sonnet-4-5",
        content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 10, output_tokens: 0 } },
    }));
  const tail = (c: ReadableStreamDefaultController<Uint8Array>, stop: string) => {
    c.enqueue(sse("content_block_stop", { type: "content_block_stop", index: 0 }));
    c.enqueue(sse("message_delta", { type: "message_delta", delta: { stop_reason: stop, stop_sequence: null }, usage: { output_tokens: 5 } }));
    c.enqueue(sse("message_stop", { type: "message_stop" }));
    c.close();
  };
  const quick = (text: string) => new Response(new ReadableStream<Uint8Array>({
    start(c) {
      head(c);
      c.enqueue(sse("content_block_start", { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }));
      c.enqueue(sse("content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } }));
      tail(c, "end_turn");
    },
  }), { headers: { "content-type": "text/event-stream" } });
  const slow = () => {
    let timer: ReturnType<typeof setInterval> | undefined;
    return new Response(new ReadableStream<Uint8Array>({
      start(c) {
        head(c);
        c.enqueue(sse("content_block_start", { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }));
        let n = 0;
        timer = setInterval(() => {
          try {
            if (n === 0) fake.firstDeltaAt = Date.now();
            c.enqueue(sse("content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: `w${n} ` } }));
            if (++n >= 80) { clearInterval(timer); tail(c, "end_turn"); }
          } catch { clearInterval(timer); }
        }, 100);
      },
      cancel() { clearInterval(timer); },
    }), { headers: { "content-type": "text/event-stream" } });
  };
  const tool = () => new Response(new ReadableStream<Uint8Array>({
    start(c) {
      head(c);
      c.enqueue(sse("content_block_start", { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "toolu_stopmeasure0001", name: "Bash", input: {} } }));
      c.enqueue(sse("content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "input_json_delta", partial_json: JSON.stringify({ command: "sleep 8", description: "wait" }) } }));
      tail(c, "tool_use");
      fake.toolSentAt = Date.now();
    },
  }), { headers: { "content-type": "text/event-stream" } });

  const server = Bun.serve({
    hostname: "127.0.0.1", port, idleTimeout: 0,
    async fetch(req) {
      const path = new URL(req.url).pathname;
      if (path.endsWith("/count_tokens")) return Response.json({ input_tokens: 10 });
      if (path !== "/v1/messages" || req.method !== "POST") return Response.json({});
      const body: any = await req.json();
      const msgs: any[] = body.messages ?? [];
      const last = msgs[msgs.length - 1];
      const lastText = last ? textOf(last.content) : "";
      const hasResult = Array.isArray(last?.content) && last.content.some((b: any) => b?.type === "tool_result");
      const all = msgs.map((m) => textOf(m.content)).join("\n");
      let kind = "other";
      if (lastText.includes("SECOND")) kind = "second";
      else if (lastText.includes("FIRST")) kind = `first-${fake.scenario}`;
      else if (hasResult && all.includes("FIRST")) kind = "after-tool";
      fake.log.push({ at: Date.now(), kind });
      if (kind === "first-stream" || kind === "after-tool") return slow();
      if (kind === "first-tool") return tool();
      return quick("ok");
    },
  });
  fake.url = server.url.href.replace(/\/$/, "");
  fake.stop = () => server.stop(true);
  return fake;
}
