import { evaluateSpec, type GateDocs } from "./spec-gates.ts";
import { phaseFileName, SPECS_DIR, type SpecPhase, type SpecState } from "../../src/shared/spec-types.ts";
import type {SpecView} from "../../src/shared/spec-view.ts";

function toView(state: SpecState, docs: GateDocs) {
  const ev = evaluateSpec(docs, state, { drawingHash: null });
  const waveOf = new Map<string, number>();
  ev.waves.waves.forEach((w, i) => w.forEach((id) => waveOf.set(id, i)));
  const tasks = (ev.tasks?.topLevel ?? []).map((t) => {
    const st = state.tasks[t.id];
    const done = ev.isTaskDone(t.id);
    const next = ev.nextStep(t.id);
    const can = next === "blocked" ? ev.canStartTask(t.id) : null;
    return {
      id: t.id, title: t.title, line: t.line, optional: t.optional,
      status: done ? "done" : st?.status ?? "todo", done, next,
      blockedReason: can && !can.ok ? can.reason : null,
      wave: waveOf.get(t.id) ?? null,
      requirements: [...new Set([...t.requirements, ...t.children.flatMap((c) => c.requirements)])],
      deps: t.deps, files: t.allFiles, tests: t.allTests, noTest: t.noTest ?? null, screen: t.screen ?? null,
      children: t.children.map((c) => ({ id: c.id, title: c.title, done: c.done })),
      run: st ?? null,
      testing: null,
    };
  });
  const phases = {} as SpecView["phases"];
  for (const p of ["requirements", "design", "tasks"] as SpecPhase[]) {
    const approvable = ev.canApprove(p);
    phases[p] = { status: ev.phases[p].status, file: `${SPECS_DIR}/${state.slug}/${phaseFileName(state.kind, p)}`, issues: ev.phases[p].issues, text: docs[p],
      submitted: ev.phases[p].status === "draft" && !!ev.phases[p].hash && state.submitted?.[p] === ev.phases[p].hash,
      approveBlocked: approvable.ok ? null : approvable.reason };
  }

  return {
    slug: state.slug, title: state.title, kind: state.kind, workflow: state.workflow, checks: state.checks,
    folder: `${SPECS_DIR}/${state.slug}`,
    current: ev.current, order: ev.order, phases,
    needsDrawing: ev.needsDrawing, drawing: ev.drawing, designSlug: state.designSlug ?? null,
    testCommand: ev.design?.testCommand ?? null,
    waves: ev.waves, tasks,
    approvals: state.approvals,
    baseline: state.baseline ?? null, baselineRunning: false,
    suite: state.suite ?? null, suiteRunning: false,
    run: state.run ?? null,
    runLive: false,
    sessionId: state.sessionId ?? null,
    changeRequests: state.changeRequests ?? [],
    updatedAt: state.updatedAt,
  };
}

function summary(view: SpecView) {
  const required = view.tasks.filter(t => !t.optional);
  return {
    slug:view.slug,title:view.title,kind:view.kind,checks:view.checks,current:view.current,
    tasksDone:required.filter(t=>t.done).length,tasksTotal:required.length,
    red:view.tasks.filter(t=>t.status==="red").length,
    running:view.tasks.filter(t=>t.status==="running"||t.status==="red").length,
    waitingForYou:view.current!=="execution" && view.phases[view.current].submitted,
    tasks:view.tasks.map(t=>({id:t.id,title:t.title,status:t.done?"done":t.status,optional:t.optional,sessionId:t.run?.sessionId??null})),
    sessionId:view.sessionId,updatedAt:view.updatedAt
  };
}
export function formatSpecStatus(v: SpecView): string {
  const lines = [`Spec "${v.title}" — ${v.folder}/ — ${v.kind}, ${v.checks}. Phase: ${v.current}.`];
  for (const p of v.order) {
    const ph = v.phases[p];
    const issues = ph.issues.filter((i) => i.severity === "error").slice(0, 3).map((i) => `line ${i.line}: ${i.message}`);
    lines.push(`- ${ph.file}: ${ph.status}${issues.length ? ` — ${issues.join("; ")}` : ""}`);
  }
  if (v.needsDrawing) lines.push(`- UI drawing: ${v.drawing}`);
  if (v.testCommand) lines.push(`Test commands — task: ${v.testCommand.task}; suite: ${v.testCommand.suite}`);
  if (v.tasks.length) {
    lines.push("Tasks (wave = which run side by side):");
    for (const t of v.tasks) {
      const why = t.blockedReason ? ` — ${t.blockedReason}` : "";
      lines.push(`- ${t.id}${t.optional ? "*" : ""}. ${t.title} [${t.done ? "done" : t.status}] wave ${t.wave === null ? "-" : t.wave + 1}, next: ${t.next}${why}`);
    }
    for (const m of v.waves.moved) lines.push(`  (task ${m.id} moved to a later wave: ${m.reason})`);
  }
  if (v.baseline) lines.push(`Baseline: ${v.baseline.outcome}, ${v.baseline.failing.length} failing before the work.`);
  if (v.suite) lines.push(`Last suite: ${v.suite.outcome}; new failures: ${v.suite.newFailures.join("; ") || "none"}.`);
  return lines.join("\n");
}

function submission(state: SpecState, docs: GateDocs, phase: SpecPhase) {
  const ev = evaluateSpec(docs, state, {drawingHash: null});
  const quick = state.kind === "quick" && !(phase === "design" && state.checks === "thorough");
  const check = quick ? ev.canApprove(phase) : ev.canSubmit(phase);
  if (!check.ok) return {error: check.reason};
  const hash = ev.phases[phase].hash;
  if (quick) {
    state.approvals[phase] = {hash: hash!, at: new Date().toISOString(),
      ...(phase === "tasks" ? {preDone: ev.tasks?.topLevel.filter(t => t.done).map(t => t.id) ?? []} : {})};
  } else if (hash) {
    (state.submitted ??= {})[phase] = hash;
  }
  return {state, quick};
}

const input = await Bun.stdin.json();
const result = Array.isArray(input)
  ? input.map(({state,docs})=>summary(toView(state,docs))).sort((a,b)=>b.updatedAt.localeCompare(a.updatedAt))
  : input.format === "submit" ? submission(input.state,input.docs,input.phase)
  : input.format === "status" ? formatSpecStatus(toView(input.state,input.docs) as SpecView) : toView(input.state,input.docs);
await Bun.write(Bun.stdout, JSON.stringify(result));
