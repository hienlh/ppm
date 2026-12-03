import { judgeRun } from "./spec-test-judge.ts";
import { setTaskChecked } from "../../src/shared/spec-format.ts";
import { evaluateSpec, type GateDocs } from "./spec-gates.ts";
import { phaseFileName, SPECS_DIR, type SpecPhase, type SpecState } from "../../src/shared/spec-types.ts";
import type {SpecView} from "../../src/shared/spec-view.ts";

function toView(state: SpecState, docs: GateDocs, runs: string[] = [], taskRuns:Record<string,unknown> = {}, runLive=false, drawingHash: string | null = null) {
  const ev = evaluateSpec(docs, state, { drawingHash });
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
      testing: taskRuns[t.id] ?? null,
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
    baseline: state.baseline ?? null, baselineRunning: runs.includes("baseline"),
    suite: state.suite ?? null, suiteRunning: runs.includes("suite"),
    run: state.run ?? null,
    runLive,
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

type ApprovalView = Pick<SpecView, "kind" | "current" | "order" | "phases" | "needsDrawing" | "drawing">;

const joinFiles = (files: string[]) =>
  files.length <= 1 ? files.join("") : `${files.slice(0, -1).join(", ")} and ${files.at(-1)}`;

export function approvalMessage(view: ApprovalView, phase: SpecPhase | "drawing"): string {
  const what = phase === "drawing" ? "the UI drawing" : phaseFileName(view.kind, phase);
  const lines = [`I approved ${what}.`];

  // Documents after it that were approved before this change stay approved: the AI has to say
  // whether they still hold, or Run all would build from a plan written for the old version.
  const from = phase === "drawing" ? view.order.indexOf("design") : view.order.indexOf(phase) + 1;
  const later = from < 0 ? [] : view.order.slice(from).filter((p) => view.phases[p].status === "approved").map((p) => view.phases[p].file);
  if (later.length > 0) {
    const one = later.length === 1;
    lines.push(`${joinFiles(later)} ${one ? "is" : "are"} still approved as written. If this change affects ${one ? "it" : "them"}, update ${one ? "it" : "them"} and submit again.`);
  }

  if (view.current === "execution") {
    lines.push(`${later.length > 0 ? "Otherwise every" : "Every"} document is approved: wait for me to start the tasks (Start task or Run all), do not start them yourself.`);
    return lines.join(" ");
  }
  const next = view.phases[view.current];
  if (view.current === "design" && view.needsDrawing && view.drawing !== "approved" && next.status === "approved") {
    lines.push("The UI drawing is not approved yet; wait for my review of it.");
  } else if (next.status === "stale") {
    lines.push(`${next.file} changed since I approved it: check it, then submit it again.`);
  } else if (next.submitted && next.status === "draft") {
    lines.push(`${next.file} is submitted and waits for my review.`);
  } else if (next.status !== "approved") {
    lines.push(`Go on with ${next.file}${next.status === "missing" ? "" : " (its template is there)"}, and submit it when it is ready.`);
  }
  return lines.join(" ");
}

function submission(state: SpecState, docs: GateDocs, phase: SpecPhase, approve: boolean, by?: unknown, drawingHash: string | null = null) {
  const ev = evaluateSpec(docs, state, { drawingHash });
  const quick = state.kind === "quick" && !(phase === "design" && state.checks === "thorough");
  const check = approve || quick ? ev.canApprove(phase) : ev.canSubmit(phase);
  if (!check.ok) return {error: check.reason};
  const hash = ev.phases[phase].hash;
  if (quick || approve) {
    state.approvals[phase] = {hash: hash!, at: new Date().toISOString(),
      ...(by ? { by: by as SpecState["approvals"][SpecPhase] extends { by?: infer B } ? B : never } : {}),
      ...(phase === "tasks" ? {preDone: ev.tasks?.topLevel.filter(t => t.done).map(t => t.id) ?? []} : {})};
  } else if (hash) {
    (state.submitted ??= {})[phase] = hash;
  }
  const next = ev.order[ev.order.indexOf(phase)+1];
  return {state, approved: quick || approve, next: (quick || approve) && next && docs[next] === null ? next : null};
}

function tickTask(state:SpecState,docs:GateDocs,id:string,drawingHash:string|null=null) {
  const task=evaluateSpec(docs,state,{drawingHash}).task(id);
  return task && !task.heading && docs.tasks!==null ? setTaskChecked(docs.tasks,task.line,true) : docs.tasks;
}
function finishTask(state: SpecState,docs: GateDocs,id:string,drawingHash:string|null=null) {
  const ev=evaluateSpec(docs,state,{drawingHash});
  const step=ev.nextStep(id);
  if (step !== "done") return {error:step === "red" ? "This spec is Thorough: call task_red once the task's tests fail, then task_green."
    : step === "green" ? "Call task_green: PPM runs the tests and finishes the task when they pass."
    : step === "finished" ? `Task ${id} is already done.` : `Task ${id} is not running; call task_start first.`};
  return {doc:tickTask(state,docs,id)};
}

function runReport(input: {command:string,output:string,exitCode:number|null,timedOut:boolean,durationMs:number}){
  const verdict=judgeRun({...input,code:input.exitCode});
  const {outcome,failing,passed,failed,weak}=verdict;
  const output=input.output.length>12000 ? input.output.slice(0,4000)+"\n…\n"+input.output.slice(-8000) : input.output;
  return {verdict,record:{at:new Date().toISOString(),command:input.command,outcome,failing,passed,failed,weak,output,durationMs:input.durationMs}};
}
export function runAllMessage(view: Pick<SpecView, "checks">): string {
  const steps = view.checks === "thorough"
    ? "task_start, write the task's tests, task_red, write the code, task_green"
    : "task_start, do the work, task_done with a one-line summary";
  return [
    "Run all: run every open task of this spec, here in this chat, in tasks.md order — wave by wave, a task only once its _Deps:_ are done.",
    `Hand each task to a subagent of its own (your Agent tool) with the task's full text and this spec's rules; the subagent does ${steps}, then reports back.`,
    "Tasks of one wave that share no _Files:_ may run as parallel subagents. Check each result before moving on, and stop to tell me when a task fails twice or needs a decision of mine.",
    "If you have no subagent tool, do the tasks yourself, one at a time. Do not open new PPM chats for them (spec_run_sessions) unless I ask for that.",
  ].join("\n");
}

const input = await Bun.stdin.json();
const result = Array.isArray(input)
  ? input.map(({state,docs,drawingHash})=>summary(toView(state,docs,[],{},false,drawingHash ?? null))).sort((a,b)=>b.updatedAt.localeCompare(a.updatedAt))
  : input.format === "judge" ? runReport(input)
  : input.format === "tick" ? tickTask(input.state,input.docs,input.task,input.drawingHash ?? null)
  : input.format === "done" ? finishTask(input.state,input.docs,input.task,input.drawingHash ?? null)
  : input.format === "start" ? evaluateSpec(input.docs,input.state,{drawingHash:input.drawingHash ?? null}).canStartTask(input.task)
  : input.format === "runAllMessage" ? runAllMessage(input.view)
  : input.format === "approvalMessage" ? approvalMessage(input.view,input.phase)
  : ["submit","approve"].includes(input.format) ? submission(input.state,input.docs,input.phase,input.format === "approve",input.by,input.drawingHash ?? null)
  : input.format === "status" ? formatSpecStatus(toView(input.state,input.docs,input.runs,input.taskRuns,input.runLive,input.drawingHash ?? null) as SpecView) : toView(input.state,input.docs,input.runs,input.taskRuns,input.runLive,input.drawingHash ?? null);
await Bun.write(Bun.stdout, JSON.stringify(result));
