/**
 * Client for the service's narrow control API: one JSON line in, one JSON line out, then the
 * pipe closes. Five commands exist (`hello`, `status`, `off`, `stage-ui`, `stage-core`); none
 * of them controls the desktop, so PPM may call them with its user's rights alone.
 *
 * The answer is data from another process: it is size-capped, parsed defensively, and only
 * known fields are taken out of it (`console-host-status.ts`).
 */
import { consoleHostPipes } from "./console-host-pipes.ts";
import { connectLocalPipe } from "./local-pipe-connect.ts";

export type ControlCommand = "hello" | "status" | "off" | "stage-ui" | "stage-core";

/** Largest answer accepted; status and hello are a few hundred bytes. */
const MAX_ANSWER_BYTES = 64 * 1024;

export type ControlResult =
  | { ok: true; answer: Record<string, unknown> }
  | { ok: false; reason: "absent" | "timeout" | "refused" | "bad-answer"; detail?: string };

export interface ControlOptions {
  pipePath?: string;
  timeoutMs?: number;
}

export function controlRequest(
  cmd: ControlCommand,
  args: Record<string, unknown> = {},
  opts: ControlOptions = {},
): Promise<ControlResult> {
  const path = opts.pipePath ?? consoleHostPipes().control;
  const timeoutMs = opts.timeoutMs ?? 3_000;
  return new Promise((resolve) => {
    let settled = false;
    const chunks: Buffer[] = [];
    let size = 0;
    let sock: ReturnType<typeof connectLocalPipe> | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const done = (r: ControlResult) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      sock?.destroy();
      resolve(r);
    };
    const pipe = connectLocalPipe(path, (e) => {
      done(e.code === "ENOENT" ? { ok: false, reason: "absent" } : { ok: false, reason: "refused", detail: e.code });
    });
    sock = pipe;
    // A busy pipe makes Bun wait 30 s before failing; the caller gets an answer sooner.
    timer = setTimeout(() => done({ ok: false, reason: "timeout" }), timeoutMs);
    pipe.on("connect", () => pipe.write(`${JSON.stringify({ cmd, ...args })}\n`));
    pipe.on("data", (d: Buffer) => {
      size += d.length;
      if (size > MAX_ANSWER_BYTES) { done({ ok: false, reason: "bad-answer", detail: "answer too large" }); return; }
      chunks.push(d);
      const text = Buffer.concat(chunks).toString("utf8");
      const nl = text.indexOf("\n");
      if (nl >= 0) done(parseAnswer(text.slice(0, nl)));
    });
    pipe.on("end", () => done(chunks.length ? parseAnswer(Buffer.concat(chunks).toString("utf8")) : { ok: false, reason: "bad-answer", detail: "empty answer" }));
  });
}

function parseAnswer(line: string): ControlResult {
  try {
    const v: unknown = JSON.parse(line.trim());
    if (v && typeof v === "object" && !Array.isArray(v)) return { ok: true, answer: v as Record<string, unknown> };
  } catch { /* fall through */ }
  return { ok: false, reason: "bad-answer", detail: "not a JSON object" };
}
