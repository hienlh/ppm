/**
 * Spec mode's steps (`ppm-specs`) in the chat, read from the text `ppm-server/src/specs/mcp.rs` answers (and
 * `formatSpecStatus` in `scripts/converters/spec-view.ts` for `spec_status`): real answers, refusals and odd input,
 * under Claude's name and Codex's.
 */
import { describe, expect, it } from "bun:test";
import { ppmToolIcon, ppmToolName, ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";

const line = (name: string, input: unknown, output?: string, isError = false) => {
  const s = ppmToolSummary(name, input, { output, isError })!;
  return `${s.label}${s.detail ? ` · ${s.detail}` : ""}${s.badge ? ` [${s.badge}]` : ""}`;
};
const claude = (tool: string) => `mcp__ppm-specs__${tool}`;

const STATUS = `Spec "Export invoices" — specs/export-invoices/ — feature, thorough. Phase: tasks.
- specs/export-invoices/requirements.md: approved
- specs/export-invoices/design.md: approved
- specs/export-invoices/tasks.md: approved
Tasks (wave = which run side by side):
- 1. Add the CSV writer [done] wave 1, next: nothing
- 2*. Add the button [running] wave 2, next: call task_green
- 3. Wire the route [todo] wave 2, next: task_start`;

describe("Spec mode step lines", () => {
  it("is read as a PPM tool under both names, with the spec icon", () => {
    expect(ppmToolName(claude("spec_status"))).toEqual({ server: "specs", tool: "spec_status" });
    expect(ppmToolName("ppm_specs:task_red")).toEqual({ server: "specs", tool: "task_red" });
    expect(ppmToolIcon(claude("task_done"))).toBe("spec");
  });

  it("spec_status names the spec, its phase and how many tasks are done", () => {
    expect(line(claude("spec_status"), {}, STATUS)).toBe("Read spec · Export invoices · phase tasks [1/3 tasks done]");
    expect(line(claude("spec_status"), {}, "This chat is not in Spec mode. Start a spec with spec_create when the user asks for one.", true))
      .toBe("Read spec · This chat is not in Spec mode. Start a spec with spec_create when the user asks…");
  });

  it("spec_create names the title and the folder it made", () => {
    expect(line(claude("spec_create"), { title: "Export invoices", kind: "feature" },
      "Spec \"Export invoices\" started in specs/export-invoices/ (feature, checks: standard). Next: write specs/export-invoices/requirements.md — the template is already there."))
      .toBe("Started spec · “Export invoices” · specs/export-invoices");
    expect(line(claude("spec_create"), { title: "X" }, "This chat already works on spec \"a\"; finish it, or ask the user to start a new chat for another.", true))
      .toBe("Start spec · This chat already works on spec \"a\"; finish it, or ask the user to start a new …");
  });

  it("spec_submit says whether the document waits or was approved", () => {
    expect(line(claude("spec_submit"), { phase: "design" },
      "design is submitted: PPM shows it to the user. Stop here and wait — the approval or the requested changes arrive as the user's next message."))
      .toBe("Submitted design · waiting for approval");
    expect(line("ppm_specs:spec_submit", { server: "ppm_specs", tool: "spec_submit", arguments: { phase: "requirements" } },
      "requirements approved (Quick spec). Continue with the next document.")).toBe("Approved requirements · Quick spec");
    expect(line(claude("spec_submit"), { phase: "nope" }, 'phase must be "requirements", "design", "tasks" or "drawing".', true))
      .toBe('Submit nope · phase must be "requirements", "design", "tasks" or "drawing".');
  });

  it("spec_open_design names the drawing", () => {
    expect(line(claude("spec_open_design"), {},
      "The drawing is designs/export-invoices-screens/ and is open in PPM for the user. Draw the screens in designs/export-invoices-screens/index.html as one self-contained page."))
      .toBe("Opened spec drawing · designs/export-invoices-screens");
  });

  it("the task steps name the task and what came of it", () => {
    expect(line(claude("task_start"), { task: "3" }, "Task 3 started. Write the code, then call task_done."))
      .toBe("Started spec task · task 3 · Write the code, then call task_done.");
    expect(line(claude("task_done"), { task: 3, summary: "route wired" }, "Task 3 done.")).toBe("Finished spec task · task 3 · route wired");
    expect(line(claude("task_red"), { task: "2" },
      "Red: fail (2 failing, 0 passing) — assertion failed\nFailing: a; b\n--- last lines ---\nx\nThe test files are now locked. Write the code, then call task_green."))
      .toBe("Tests fail as expected · task 2 · 2 failing, 0 passing");
    expect(line(claude("task_green"), { task: "2" }, "Green: task 2 done. Whole suite: no new failures."))
      .toBe("Tests pass · task 2 · suite: no new failures");
    expect(line(claude("task_green"), { task: "2" }, "Not green yet: fail (1 failing, 3 passing) — assertion failed", true))
      .toBe("Run tests (green) · Not green yet: fail (1 failing, 3 passing) — assertion failed");
  });

  it("suite_check and spec_run_sessions say what the run answered", () => {
    expect(line(claude("suite_check"), {}, "Whole suite: no new failures.")).toBe("Checked test suite · no new failures");
    expect(line(claude("suite_check"), {}, "Whole suite: 2 new failures since the baseline — a; b. Fix them, then check the suite again.", true))
      .toBe("Check test suite · 2 new failures");
    expect(line(claude("spec_run_sessions"), {},
      "Running from wave 1. PPM opens a chat per task and finishes them wave by wave; the Spec pane shows each one."))
      .toBe("Started spec task chats · Running from wave 1.");
  });

  it("while running, failed with odd output, or with odd input: a line, never 'undefined'", () => {
    expect(line(claude("task_start"), { task: "4" })).toBe("Start spec task · task 4");
    for (const tool of ["spec_status", "spec_create", "spec_submit", "spec_open_design", "task_start", "task_done", "task_red", "task_green", "suite_check", "spec_run_sessions"]) {
      for (const out of [undefined, "[1,2]", ""]) {
        const got = line(claude(tool), { task: null, title: 3, phase: 7, summary: {} }, out, out === "");
        expect(got, tool).not.toContain("undefined");
        expect(got.trim().length, tool).toBeGreaterThan(0);
      }
    }
  });
});
