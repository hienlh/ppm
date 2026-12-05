// The SDK host's Worker for `session.*` (docs/design/sdk-host.md §5, "Event loop and pipe"): transcript reads run
// here, off the loop that carries live chats, and each answer comes back as the `res` frame's UTF-8 bytes,
// transferred rather than copied, so the main thread only cuts it into fragments.
//
// Step 2: `session.messages`, `session.list`, `session.info`; step 3: `session.fork`, `session.rename`. Each is the SDK
// call TS makes, with TS's arguments, and nothing of ppm-rs's own around it: the SDK's error is the answer.
import { readSessionMessagesRetrying } from "./transcript-tail.ts";

declare const self: Worker;

const TEST_OPS = process.env.PPM_SDK_HOST_TEST_OPS === "1";

type Sdk = {
  getSessionMessages: (sessionId: string, options?: any) => Promise<unknown[]>;
  listSessions: (options?: any) => Promise<unknown[]>;
  getSessionInfo: (sessionId: string, options?: any) => Promise<unknown>;
  forkSession: (sessionId: string, options?: any) => Promise<{ sessionId: string }>;
  renameSession: (sessionId: string, title: string, options?: any) => Promise<void>;
};
let sdk: Promise<Sdk> | null = null;
function loadSdk(): Promise<Sdk> {
  sdk ??= import(Bun.resolveSync("@anthropic-ai/claude-agent-sdk", import.meta.dir)) as Promise<Sdk>;
  return sdk;
}

class OpError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
  }
}

const str = (v: unknown): string | undefined => (typeof v === "string" ? v : undefined);
const num = (v: unknown): number | undefined => (typeof v === "number" && Number.isFinite(v) ? v : undefined);

async function run(op: string, args: any): Promise<unknown> {
  switch (op) {
    case "session.messages": {
      // TS `getMessages` → `readSessionMessages(sessionId, sessionDir ? `${sessionDir}.jsonl` : null)`.
      const sessionId = str(args?.sessionId);
      if (!sessionId) throw new OpError("bad_args", "sessionId is required");
      const { getSessionMessages } = await loadSdk();
      return readSessionMessagesRetrying(getSessionMessages, sessionId, str(args?.path) ?? null);
    }
    case "session.list": {
      // TS `sdkListSessions({ dir, limit, offset })`; Rust pages it as `listAllSdkSessions` does.
      const { listSessions } = await loadSdk();
      const options: Record<string, unknown> = {};
      if (str(args?.dir) !== undefined) options.dir = args.dir;
      if (num(args?.limit) !== undefined) options.limit = args.limit;
      if (num(args?.offset) !== undefined) options.offset = args.offset;
      return { sessions: await listSessions(options) };
    }
    case "session.info": {
      // TS `sdkGetSessionInfo(sessionId, { dir })`; `undefined` (not found) answers null.
      const sessionId = str(args?.sessionId);
      if (!sessionId) throw new OpError("bad_args", "sessionId is required");
      const { getSessionInfo } = await loadSdk();
      return { info: (await getSessionInfo(sessionId, { dir: str(args?.dir) })) ?? null };
    }
    case "session.fork": {
      // TS `forkAtMessage(sessionId, messageId, { title, dir })` → `forkSession(sessionId, { upToMessageId, title, dir })`.
      const sessionId = str(args?.sessionId);
      if (!sessionId) throw new OpError("bad_args", "sessionId is required");
      const { forkSession } = await loadSdk();
      const result = await forkSession(sessionId, { upToMessageId: str(args?.upToMessageId), title: str(args?.title), dir: str(args?.dir) });
      return { sessionId: result.sessionId };
    }
    case "session.rename": {
      // TS `sdkRenameSession(id, title, { dir: projectPath })`.
      const sessionId = str(args?.sessionId);
      const title = str(args?.title);
      if (!sessionId || title === undefined) throw new OpError("bad_args", "sessionId and title are required");
      const { renameSession } = await loadSdk();
      await renameSession(sessionId, title, { dir: str(args?.dir) });
      return {};
    }
    default:
      throw new OpError("unsupported", `${op} is not in this build yet`);
  }
}

function encode(frame: unknown): ArrayBuffer {
  const bytes = Buffer.from(JSON.stringify(frame), "utf8");
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

function answer(id: number, frame: unknown): void {
  let bytes: ArrayBuffer;
  try {
    bytes = encode(frame);
  } catch (error) {
    // JSON.stringify of an answer past the engine's string limit throws: answered as too large, never empty.
    bytes = encode({ t: "res", id, ok: false, error: { code: "too_large", message: (error as Error)?.message ?? "answer too large" } });
  }
  self.postMessage({ id, bytes }, [bytes]);
}

self.onmessage = async (event: MessageEvent<{ id: number; op: string; args: any }>) => {
  const { id, op, args } = event.data;
  if (TEST_OPS && op === "test.big") {
    // A large answer for the interleaving test: `bytes` of padding inside an ordinary `res`.
    answer(id, { t: "res", id, ok: true, result: { pad: "x".repeat(Math.max(0, Number(args?.bytes) || 0)) } });
    return;
  }
  try {
    answer(id, { t: "res", id, ok: true, result: await run(op, args) });
  } catch (error) {
    const code = error instanceof OpError ? error.code : "error";
    answer(id, { t: "res", id, ok: false, error: { code, message: (error as Error)?.message ?? String(error) } });
  }
};
