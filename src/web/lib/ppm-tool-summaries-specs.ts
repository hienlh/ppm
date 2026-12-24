/**
 * The header line of Spec mode's own steps (`ppm-specs`: `spec_status`, `spec_create`, `spec_submit`,
 * `spec_open_design`, `task_start`, `task_done`, `task_red`, `task_green`, `suite_check`,
 * `spec_run_sessions`), read from the call's arguments and the text `ppm-server/src/specs/mcp.rs`
 * answers: one plain message, or for `spec_status` the status text `formatSpecStatus` writes
 * (`scripts/converters/spec-view.ts`). A refusal is its first line, so the card says why.
 */
import { joinParts, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const PHASES: Record<string, string> = { requirements: "requirements", design: "design", tasks: "tasks", drawing: "UI drawing" };

/** The answer's first non-blank line, cut to one card line. */
const firstLine = (text: string, max = 80): string | undefined => {
  const line = text.split("\n").find((l) => l.trim());
  return line ? oneLine(line, max) : undefined;
};

/** The task a call names: its `task` argument (text or a number), as "task 3". */
const taskOf = (ctx: PpmToolContext): string | undefined => {
  const v = ctx.args.task;
  const id = typeof v === "number" && Number.isFinite(v) ? String(v) : str(v);
  return id ? `task ${oneLine(id, 12)}` : undefined;
};

/** What failed, when it did: the answer's first line. */
const refusal = (ctx: PpmToolContext): string | undefined => (ctx.isError ? firstLine(ctx.text) : undefined);

function status(ctx: PpmToolContext): PpmToolSummary {
  const label = labelFor(ctx, "Read spec", "Read spec");
  if (!ctx.ok) return { label, detail: refusal(ctx) };
  // `Spec "<title>" — <folder>/ — <kind>, <checks>. Phase: <current>.`
  const head = /^Spec "(.*)" — .*Phase: ([^.\n]+)\./.exec(ctx.text.trim());
  const tasks = [...ctx.text.matchAll(/^- \S+?\*?\. .* \[(\w+)\] wave /gm)].map((m) => m[1]);
  const done = tasks.filter((s) => s === "done").length;
  return {
    label,
    detail: head ? joinParts(oneLine(head[1]!, 50), `phase ${head[2]!.trim()}`) : firstLine(ctx.text),
    badge: tasks.length ? `${done}/${plural(tasks.length, "task")} done` : undefined,
  };
}

function create(ctx: PpmToolContext): PpmToolSummary {
  const title = str(ctx.args.title);
  const kind = str(ctx.args.kind);
  // `Spec "<title>" started in <folder>/ (<kind>, checks: <checks>). Next: …`
  const folder = ctx.ok ? /started in (\S+)\//.exec(ctx.text)?.[1] : undefined;
  return {
    label: labelFor(ctx, "Start spec", "Started spec"),
    detail: refusal(ctx) ?? joinParts(title && `“${oneLine(title, 50)}”`, folder ?? kind),
  };
}

function submit(ctx: PpmToolContext): PpmToolSummary {
  const phase = str(ctx.args.phase);
  const what = phase ? PHASES[phase] ?? oneLine(phase, 20) : "spec document";
  const approved = ctx.ok && /\bapproved\b/i.test(firstLine(ctx.text) ?? "") && !/waiting for/i.test(ctx.text);
  return {
    label: ctx.ok ? (approved ? `Approved ${what}` : `Submitted ${what}`) : `Submit ${what}`,
    detail: refusal(ctx) ?? (ctx.ok ? (approved ? "Quick spec" : "waiting for approval") : undefined),
  };
}

function openDesign(ctx: PpmToolContext): PpmToolSummary {
  const design = ctx.ok ? /designs\/([^/\s]+)\//.exec(ctx.text)?.[1] : str(ctx.args.design);
  return {
    label: labelFor(ctx, "Open spec drawing", "Opened spec drawing"),
    detail: refusal(ctx) ?? (design ? `designs/${oneLine(design, 40)}` : undefined),
  };
}

function start(ctx: PpmToolContext): PpmToolSummary {
  // `Task <id> started. <next step>` or `Task <id> is already started for this chat; next: <step>.`
  const next = ctx.ok ? /(?:started\.|next:)\s*(.+)$/m.exec(ctx.text)?.[1] : undefined;
  return {
    label: labelFor(ctx, "Start spec task", "Started spec task"),
    detail: refusal(ctx) ?? joinParts(taskOf(ctx), next && oneLine(next, 60)),
  };
}

function finish(ctx: PpmToolContext): PpmToolSummary {
  const summary = str(ctx.args.summary);
  return {
    label: labelFor(ctx, "Finish spec task", "Finished spec task"),
    detail: refusal(ctx) ?? joinParts(taskOf(ctx), summary && oneLine(summary, 60)),
  };
}

/** `task_red` / `task_green`: PPM runs the task's tests and judges them. */
function testRun(ctx: PpmToolContext, red: boolean): PpmToolSummary {
  // Red: `Red: fail (2 failing, 0 passing) — <reason>`; green: `Green: task 3 done. Whole suite: …`.
  const counts = ctx.ok ? /\((\d+ failing, \d+ passing)\)/.exec(ctx.text)?.[1] : undefined;
  const suite = ctx.ok && !red ? /Whole suite: ([^\n]+?)(?:\.|$)/m.exec(ctx.text)?.[1] : undefined;
  return {
    label: red ? labelFor(ctx, "Run tests (red)", "Tests fail as expected") : labelFor(ctx, "Run tests (green)", "Tests pass"),
    detail: refusal(ctx) ?? joinParts(taskOf(ctx), counts, suite && `suite: ${oneLine(suite, 50)}`),
  };
}

function suiteCheck(ctx: PpmToolContext): PpmToolSummary {
  // `Whole suite: no new failures.` or `Whole suite: 2 new failures since the baseline — a; b. Fix them, …` (an error).
  const said = /Whole suite: ([^\n]+?)(?: since the baseline| — |\.|$)/m.exec(ctx.text)?.[1];
  return {
    label: labelFor(ctx, "Check test suite", "Checked test suite"),
    detail: said ? oneLine(said, 60) : refusal(ctx),
  };
}

function runSessions(ctx: PpmToolContext): PpmToolSummary {
  // `<scheduler message> PPM opens a chat per task and finishes them wave by wave; …`
  const said = ctx.ok ? /^(.*?)\s*PPM opens a chat per task/m.exec(ctx.text)?.[1] : undefined;
  return {
    label: labelFor(ctx, "Run spec tasks in their own chats", "Started spec task chats"),
    detail: refusal(ctx) ?? (said ? oneLine(said, 60) : undefined),
  };
}

export function specToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "spec_status": return status(ctx);
    case "spec_create": return create(ctx);
    case "spec_submit": return submit(ctx);
    case "spec_open_design": return openDesign(ctx);
    case "task_start": return start(ctx);
    case "task_done": return finish(ctx);
    case "task_red": return testRun(ctx, true);
    case "task_green": return testRun(ctx, false);
    case "suite_check": return suiteCheck(ctx);
    case "spec_run_sessions": return runSessions(ctx);
    default: return null;
  }
}
