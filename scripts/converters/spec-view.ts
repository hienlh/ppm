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
const input = await Bun.stdin.json();
const result = Array.isArray(input)
  ? input.map(({state,docs})=>summary(toView(state,docs))).sort((a,b)=>b.updatedAt.localeCompare(a.updatedAt))
  : toView(input.state,input.docs);
await Bun.write(Bun.stdout, JSON.stringify(result));
