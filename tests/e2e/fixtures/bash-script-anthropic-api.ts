/**
 * A stand-in for api.anthropic.com that plays a script of tool calls: every `RUN: <command>` line
 * of the latest user message holding any becomes one Bash tool call, in order, one per request;
 * once all have a result the reply is plain text. Enough for the real Claude CLI to run whole
 * turns of commands, one script per turn, with no live credentials.
 *
 * Two more line kinds, for the PPM Assistant's permission e2e:
 *  - `PS: <script>` is one call to the CLI's `PowerShell` tool (Windows);
 *  - `EDIT: <path> | <old> | <new>` is a `Read` of the file followed by an `Edit` replacing `old`
 *    with `new` (the CLI refuses an edit to a file it has not read).
 * Lines of every kind run in the order written. Every request is recorded (`requests`): the tools
 * the CLI offered and the tool results it sent back, so a test can tell "not offered" from
 * "refused" and see exactly when a call's result arrived.
 */
export interface ScriptedToolResult {
  toolUseId: string;
  isError: boolean;
  text: string;
}
export interface ScriptedRequest {
  at: number;
  model: string;
  system: string;
  effort?: string;
  /** Names of the tools the CLI offered in this request. */
  tools: string[];
  /** Every tool result the request carries, in message order. */
  results: ScriptedToolResult[];
  /** The call this request was answered with, if any. */
  answeredWith?: { name: string; input: Record<string, unknown> };
  /** The text of the request's last message, when the user sent it (what a turn PPM starts carries). */
  prompt?: string;
  /** Every text the request carries after the model's last answer, tool results and system reminders included: a
   *  message typed while a tool ran reaches the model there, as the CLI's queued-command attachment. */
  newText?: string;
}
export interface BashScriptApi {
  url: string;
  stop: () => void;
  requests: ScriptedRequest[];
  prompts: string[];
  nextReplies: { match?: string; text: string }[];
  scriptRules: { match: string; script: string }[];
}

const enc = new TextEncoder();
const sse = (event: string, data: unknown) => enc.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);

interface ToolCall { name: string; input: Record<string, unknown> }
/** A tool call may carry `lead`: text the same assistant message says just before it (`LEAD:` in a script). */
type Block = { type: "text"; text: string } | { type: "tool_use"; call: ToolCall; lead?: string };

function reply(block: Block): Response {
  const stream = new ReadableStream<Uint8Array>({
    start(c) {
      c.enqueue(sse("message_start", {
        type: "message_start",
        message: {
          id: `msg_fake_${crypto.randomUUID().slice(0, 8)}`, type: "message", role: "assistant", model: "claude-sonnet-4-5",
          content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 10, output_tokens: 0 },
        },
      }));
      let index = 0;
      const text = block.type === "text" ? block.text : block.lead;
      if (text !== undefined) {
        c.enqueue(sse("content_block_start", { type: "content_block_start", index, content_block: { type: "text", text: "" } }));
        c.enqueue(sse("content_block_delta", { type: "content_block_delta", index, delta: { type: "text_delta", text } }));
        c.enqueue(sse("content_block_stop", { type: "content_block_stop", index }));
        index++;
      }
      if (block.type === "tool_use") {
        const id = `toolu_${crypto.randomUUID().replace(/-/g, "").slice(0, 20)}`;
        c.enqueue(sse("content_block_start", { type: "content_block_start", index, content_block: { type: "tool_use", id, name: block.call.name, input: {} } }));
        c.enqueue(sse("content_block_delta", {
          type: "content_block_delta", index,
          delta: { type: "input_json_delta", partial_json: JSON.stringify(block.call.input) },
        }));
        c.enqueue(sse("content_block_stop", { type: "content_block_stop", index }));
      }
      c.enqueue(sse("message_delta", {
        type: "message_delta", delta: { stop_reason: block.type === "tool_use" ? "tool_use" : "end_turn", stop_sequence: null },
        usage: { output_tokens: 5 },
      }));
      c.enqueue(sse("message_stop", { type: "message_stop" }));
      c.close();
    },
  });
  return new Response(stream, { headers: { "content-type": "text/event-stream" } });
}

const textOf = (content: unknown): string =>
  typeof content === "string" ? content : Array.isArray(content) ? content.map((b: any) => b?.text ?? "").join("\n") : "";

/** The tool calls one scripted line stands for; RUN lines are exactly what they always were. */
function callsOf(kind: string, rest: string): ToolCall[] {
  if(kind==="ASSISTANT" && rest==="settings") return [
    {name:"mcp__ppm-assistant__settings_get",input:{keys:["fixture.unknown"]}},
    {name:"mcp__ppm-assistant__settings_history",input:{limit:1}},
  ];
  // The settings tools, scripted as "ASSISTANT: get|set <json>", "ASSISTANT: undo <changeId>" and
  // "ASSISTANT: sets <n>" (n device-name changes in one turn, each asking its own card or not).
  if(kind==="ASSISTANT" && /^(get|set) /.test(rest)) return [{name:`mcp__ppm-assistant__settings_${rest.slice(0,3)}`,input:JSON.parse(rest.slice(4))}];
  // Any other Assistant tool: "ASSISTANT: tool <name> <json>" is one call, "ASSISTANT: seq [[name,input],…]" several in order.
  if(kind==="ASSISTANT" && rest.startsWith("tool ")){const m=/^tool (\w+) ?(.*)$/.exec(rest)!;return [{name:`mcp__ppm-assistant__${m[1]}`,input:m[2]?JSON.parse(m[2]):{}}];}
  if(kind==="ASSISTANT" && rest.startsWith("seq ")) return (JSON.parse(rest.slice(4)) as [string,Record<string,unknown>][]).map(([name,input])=>({name:`mcp__ppm-assistant__${name}`,input}));
  if(kind==="ASSISTANT" && rest.startsWith("undo ")) return [{name:"mcp__ppm-assistant__settings_undo",input:{changeId:Number(rest.slice(5))}}];
  if(kind==="ASSISTANT" && rest.startsWith("sets ")) return Array.from({length:Number(rest.slice(5))},(_,i)=>({name:"mcp__ppm-assistant__settings_set",input:{changes:[{key:"device_name",value:`Probe ${i+1}`}]}}));
  if(kind==="ASSISTANT")return [{name:"mcp__ppm-assistant__projects_list",input:{}}];
  if (kind === "SPECTASK") return [
    {name:"mcp__ppm-specs__spec_open_design",input:{}},
    {name:"mcp__ppm-specs__spec_submit",input:{phase:"requirements"}},
    {name:"mcp__ppm-specs__task_start",input:{task:rest}},
    {name:"mcp__ppm-specs__spec_run_sessions",input:{}},
  ];
  if (kind === "CANVAS") return [{name:"mcp__ppm-design__design_check",input:{screenshot:rest==="image"}}];
  if (kind === "DBTOOL") { const {name,input}=JSON.parse(rest); return [{name:"mcp__ppm-db__"+name,input}]; }
  if (kind === "VAULTTOOL") { const {name,input}=JSON.parse(rest); return [{name:"mcp__ppm-sessions__"+name,input}]; }
  // The tab tools (`ppm-tabs`): "TABTOOL: [[name,input],…]" is those calls in order.
  if (kind === "TABTOOL") return (JSON.parse(rest) as [string,Record<string,unknown>][]).map(([name,input])=>({name:"mcp__ppm-tabs__"+name,input}));
  if (kind === "SPEC" && rest.startsWith("drawing ")) return [{name:"mcp__ppm-specs__spec_open_design",input:JSON.parse(rest.slice(8))}];
  if (kind === "SPEC") return [
    {name:"mcp__ppm-specs__spec_create",input:{title:rest}},
    {name:"mcp__ppm-specs__spec_status",input:{}},
    {name:"mcp__ppm-specs__spec_create",input:{title:"Second spec"}},
    {name:"mcp__ppm-specs__task_start",input:{}},
  ];
  if (kind === "EXT") return [{name:"mcp__ppm-ext__sample_echo",input:{marker:rest}}];
  if (kind === "MCP") return [{ name: "mcp__fixture__echo", input: { marker: rest } }];
  if (kind === "TOOL") { const {name,input}=JSON.parse(rest); return [{name,input}]; }
  if (kind === "RUN") return [{ name: "Bash", input: { command: rest, description: "scripted" } }];
  if (kind === "PS") return [{ name: "PowerShell", input: { command: rest, description: "scripted" } }];
  const [path, oldText, newText] = rest.split(" | ");
  if (!path || oldText === undefined || newText === undefined) throw new Error(`EDIT needs "<path> | <old> | <new>": ${rest}`);
  return [
    { name: "Read", input: { file_path: path } },
    { name: "Edit", input: { file_path: path, old_string: oldText, new_string: newText } },
  ];
}

const resultText = (content: unknown): string =>
  typeof content === "string" ? content : Array.isArray(content) ? content.map((c: any) => c?.text ?? "").join("") : "";

export function startBashScriptApi(): BashScriptApi {
  const requests: ScriptedRequest[] = [];
  const prompts: string[] = [];
  const nextReplies: { match?: string; text: string }[] = [];
  const scriptRules: { match: string; script: string }[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 0,
    async fetch(req) {
      const path = new URL(req.url).pathname;
      if (path.endsWith("/count_tokens")) return Response.json({ input_tokens: 10 });
      if (path !== "/v1/messages" || req.method !== "POST") return Response.json({});
      const body: any = await req.json();
      // Debug aid: BASH_SCRIPT_API_DUMP=<dir> keeps every request body as sent, numbered.
      if (process.env.BASH_SCRIPT_API_DUMP) await Bun.write(`${process.env.BASH_SCRIPT_API_DUMP}/${String(requests.length).padStart(3, "0")}.json`, JSON.stringify(body, null, 1));
      const messages: any[] = body.messages ?? [];
      const lastUser = [...messages].reverse().find((m) => m?.role === "user");
      const lastText = textOf(lastUser?.content);
      if (lastText) prompts.push(lastText);
      const system = typeof body.system === "string"
        ? body.system
        : Array.isArray(body.system)
          ? body.system.map((b: any) => b?.text ?? "").join("\n")
          : "";
      const record: ScriptedRequest = {
        at: Date.now(),
        model: String(body.model ?? ""),
        system,
        ...(body.output_config?.effort ? { effort: String(body.output_config.effort) } : {}),
        tools: Array.isArray(body.tools) ? body.tools.map((t: any) => String(t?.name ?? "")) : [],
        results: messages.flatMap((m) => (Array.isArray(m.content) ? m.content : []))
          .filter((b: any) => b?.type === "tool_result")
          .map((b: any) => ({ toolUseId: String(b.tool_use_id ?? ""), isError: b.is_error === true, text: resultText(b.content) })),
      };
      if (messages.at(-1)?.role === "user") record.prompt = textOf(messages.at(-1)?.content);
      const lastAnswer = messages.map((m) => m?.role).lastIndexOf("assistant");
      const deep = (c: unknown): string => typeof c === "string" ? c : Array.isArray(c) ? c.map((b: any) => (b?.text ?? "") + deep(b?.content)).join("\n") : "";
      record.newText = messages.slice(lastAnswer + 1).map((m) => deep(m?.content)).join("\n");
      requests.push(record);
      if (textOf(messages.at(-1)?.content).includes("wait for extension cancel fixture")) {
        await Bun.sleep(8000);
        return reply({type:"text",text:"fixture completed without cancellation"});
      }
      const nextIdx = nextReplies.findIndex((r) => !r.match || lastText.includes(r.match) || system.includes(r.match));
      if (nextIdx >= 0) {
        const [queued] = nextReplies.splice(nextIdx, 1);
        return reply({ type: "text", text: queued!.text });
      }
      const parseScript = (txt: string): ToolCall[] =>
        [...txt.matchAll(/^(RUN|PS|EDIT|TOOL|MCP|EXT|SPEC|SPECTASK|ASSISTANT|DBTOOL|VAULTTOOL|TABTOOL|CANVAS): (.*)$/gm)].flatMap((x) => callsOf(x[1]!, x[2]!));
      let scriptAt = -1;
      let calls: ToolCall[] = [];
      messages.forEach((m, i) => {
        if (m.role !== "user") return;
        const txt = textOf(m.content);
        let found = parseScript(txt);
        if (!found.length) {
          const rule = scriptRules.find((r) => txt.includes(r.match));
          if (rule) found = parseScript(rule.script);
        }
        if (found.length) [scriptAt, calls] = [i, found];
      });
      const echoOf = (txt: string) => [...txt.matchAll(/^ECHO: (.*)$/gm)].map((m) => m[1]!);
      // Side requests (a title, a summary) carry no script: answer them with text.
      if (!calls.length) {
        const echoed = echoOf(lastText);
        return reply({ type: "text", text: echoed.length ? echoed.join("\n") : "Scripted session" });
      }
      const done = messages.slice(scriptAt + 1)
        .flatMap((m) => (Array.isArray(m.content) ? m.content.filter((b: any) => b.type === "tool_result") : [])).length;
      if (done < calls.length) {
        record.answeredWith = calls[done]!;
        // `LEAD: text` lines say that text in the same message as the script's last call, as a real answer does before
        // a closing `next_step` (the call is refused when no answer text comes after the last tool call).
        const lead = done === calls.length - 1 ? [...textOf(messages[scriptAt]?.content).matchAll(/^LEAD: (.*)$/gm)].map((m) => m[1]!) : [];
        return reply({ type: "tool_use", call: calls[done]!, ...(lead.length && { lead: lead.join("\n") }) });
      }
      const lastEchoed = echoOf(lastText);
      if (lastEchoed.length) return reply({ type: "text", text: lastEchoed.join("\n") });
      const echoed = echoOf(textOf(messages[scriptAt]?.content));
      if (echoed.length) return reply({ type: "text", text: echoed.join("\n") });
      const followup = JSON.stringify(messages).includes("fixture background follow-up");
      return reply({ type: "text", text: followup ? "FOLLOW-UP RECEIVED" : "DONE" });
    },
  });
  return { url: server.url.href.replace(/\/$/, ""), stop: () => server.stop(true), requests, prompts, nextReplies, scriptRules };
}
