/** The line under a chat's last turn (ppm/154): drawn for a rough or failed run only; "Runs" opens Learning on its project. */
import { afterAll, expect, it } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { RunOutcomeLine } = await import("../../src/web/components/chat/run-outcome-line");
const { learningProject } = await import("../../src/web/components/learning/open-learning");
const { useWindowStore } = await import("../../src/web/components/floating-window/window-store");

const outcome = (grade: "clean" | "rough" | "failed" | "cancelled") => ({
  id: 1, sessionId: "s", project: "alpha", providerId: "claude", turnId: "t", origin: "ws", startedAt: 0, endedAt: 1,
  grade, endKind: "done", subtype: grade === "failed" ? "error_max_turns" : "success", toolErrors: grade === "rough" ? 3 : 0,
  errors: 0, approvalsDenied: 0, hardLimits: 0, corrected: false, costUsd: null, tokensIn: null, tokensOut: null,
});

it("draws nothing for a clean or stopped run, or none", async () => {
  for (const o of [null, outcome("clean"), outcome("cancelled")]) {
    const view = await mount(<RunOutcomeLine outcome={o} />);
    expect(view.container.querySelector('[data-testid="run-outcome-line"]')).toBeNull();
    await view.unmount();
  }
});

it("says why a run was rough or failed, and Runs opens Learning on its project", async () => {
  const view = await mount(<RunOutcomeLine outcome={outcome("failed")} />);
  const line = view.container.querySelector('[data-testid="run-outcome-line"]')!;
  expect(line.getAttribute("data-grade")).toBe("failed");
  expect(line.textContent).toContain("Failed run · hit the turn limit");
  await act(async () => { line.querySelector("button")!.click(); });
  expect(learningProject()).toBe("alpha");
  expect(Object.values(useWindowStore.getState().windows).some((w) => w.kind === "learning")).toBe(true);
  await view.unmount();

  const rough = await mount(<RunOutcomeLine outcome={outcome("rough")} />);
  expect(rough.container.textContent).toContain("Rough run · 3 tool errors");
  await rough.unmount();
});
