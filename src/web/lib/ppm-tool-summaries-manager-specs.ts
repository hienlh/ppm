/**
 * The header line of a manager chat's Spec mode tools (`manager_spec_status`, `_review`, `_task`,
 * `_run`, `_setup`; `manager-spec-tools.ts`), read from the call's arguments and its answer: a
 * first line of text, then on success the details as JSON.
 */
import { isObj, joinParts, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const PHASE_FILE: Record<string, string> = {
  requirements: "requirements", design: "design", tasks: "tasks", drawing: "UI drawing",
};

/** The answer's first line, and the JSON after it when there is one. */
function answerOf(text: string): { line?: string; data: Record<string, unknown> | null } {
  const raw = text.trim();
  if (!raw) return { data: null };
  const nl = raw.indexOf("\n");
  const line = nl < 0 ? raw : raw.slice(0, nl);
  if (nl < 0) return { line, data: null };
  try {
    const parsed: unknown = JSON.parse(raw.slice(nl + 1));
    return { line, data: isObj(parsed) ? parsed : null };
  } catch {
    return { line, data: null };
  }
}

/** A refused or failed call: its first line, so the card says why rather than nothing. */
const refusal = (ctx: PpmToolContext): string | undefined => (ctx.isError ? answerOf(ctx.text).line && oneLine(answerOf(ctx.text).line!, 80) : undefined);
const reasonOf = (ctx: PpmToolContext): string | undefined => {
  const r = str(ctx.args.reason);
  return r ? oneLine(r, 60) : undefined;
};

function status(ctx: PpmToolContext): PpmToolSummary {
  const slug = str(ctx.args.slug);
  const { data } = ctx.ok ? answerOf(ctx.text) : { data: null };
  let badge: string | undefined;
  let detail: string | undefined = slug;
  if (data && Array.isArray(data.specs)) {
    const waiting = data.specs.filter((s) => isObj(s) && s.waitingForReview).length;
    badge = joinParts(plural(data.specs.length, "spec"), waiting ? `${waiting} waiting` : undefined);
  } else if (data && isObj(data.spec)) {
    const s = data.spec;
    detail = joinParts(str(s.title) ?? slug, typeof s.waitingForReview === "string" ? `${PHASE_FILE[s.waitingForReview] ?? s.waitingForReview} waiting` : undefined);
  }
  return { label: labelFor(ctx, "Read specs", "Read specs"), detail: detail ?? refusal(ctx), badge };
}

function review(ctx: PpmToolContext): PpmToolSummary {
  const decision = str(ctx.args.decision);
  const phase = str(ctx.args.phase);
  const what = phase ? PHASE_FILE[phase] ?? phase : undefined;
  const [present, past] = decision === "approve" ? ["Approve spec document", "Approved spec document"]
    : decision === "request_changes" ? ["Request spec changes", "Requested spec changes"]
      : decision === "leave_to_user" ? ["Leave spec to you", "Left spec to you"]
        : ["Review spec", "Reviewed spec"];
  return {
    label: labelFor(ctx, present, past),
    detail: refusal(ctx) ?? joinParts(str(ctx.args.slug), what, reasonOf(ctx)),
  };
}

function task(ctx: PpmToolContext): PpmToolSummary {
  const reset = str(ctx.args.action) === "reset";
  const id = str(ctx.args.task);
  return {
    label: reset ? labelFor(ctx, "Reset spec task", "Reset spec task") : labelFor(ctx, "Run spec task", "Ran spec task"),
    detail: refusal(ctx) ?? joinParts(str(ctx.args.slug), id && `task ${id}`, reasonOf(ctx)),
  };
}

function run(ctx: PpmToolContext): PpmToolSummary {
  const action = str(ctx.args.action);
  const preview = ctx.args.confirm !== true && action !== "stop";
  const [present, past] = action === "stop" ? ["Stop spec run", "Stopped spec run"]
    : action === "check_suite" ? ["Check test suite", preview ? "Previewed suite check" : "Checked test suite"]
      : ["Run all spec tasks", preview ? "Previewed Run all" : "Started Run all"];
  const mode = action === "run_all" ? (str(ctx.args.mode) === "sessions" ? "task chats" : "spec chat") : undefined;
  return {
    label: labelFor(ctx, present, past),
    detail: refusal(ctx) ?? joinParts(str(ctx.args.slug), mode, reasonOf(ctx)),
    badge: ctx.ok && preview ? "preview" : undefined,
  };
}

function setup(ctx: PpmToolContext): PpmToolSummary {
  const action = str(ctx.args.action);
  const sessionId = str(ctx.args.session_id);
  const [present, past] = action === "checks" ? ["Switch spec checks", "Switched spec checks"]
    : action === "attach" ? ["Attach chat to spec", "Attached chat to spec"]
      : action === "create" ? ["Create spec", "Created spec"]
        : ["Set up spec", "Set up spec"];
  const about = action === "create" ? str(ctx.args.title) && `“${oneLine(str(ctx.args.title)!, 50)}”` : str(ctx.args.slug);
  const checks = action === "checks" ? (str(ctx.args.checks) === "thorough" ? "Thorough TDD" : str(ctx.args.checks) === "standard" ? "Standard" : undefined) : undefined;
  return {
    label: labelFor(ctx, present, past),
    detail: refusal(ctx) ?? joinParts(about, checks, reasonOf(ctx)),
    ...(sessionId && (action === "attach" || action === "create") ? { session: { sessionId } } : {}),
  };
}

export function managerSpecToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "manager_spec_status": return status(ctx);
    case "manager_spec_review": return review(ctx);
    case "manager_spec_task": return task(ctx);
    case "manager_spec_run": return run(ctx);
    case "manager_spec_setup": return setup(ctx);
    default: return null;
  }
}
