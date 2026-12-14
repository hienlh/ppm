import { afterAll, expect, test } from "bun:test";
import { installDom, uninstallDom } from "./helpers/react-dom";
installDom();
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { openWaitingWindow } = await import("../../src/web/components/assistant/waiting/open-waiting-window");
afterAll(uninstallDom);

test("opening Waiting on a phone reuses its tab and updates filters", () => {
  const width = window.innerWidth;
  const before = usePanelStore.getState();
  Object.defineProperty(window, "innerWidth", { value: 390, configurable: true });
  try {
    expect(openWaitingWindow({ project: "alpha", kind: "reports" })).toBe("waiting");
    expect(openWaitingWindow({ project: "beta", kind: "tasks" })).toBe("waiting");
    const panels = Object.values(usePanelStore.getState().panels);
    const waiting = panels.flatMap(p => p.tabs).filter(t => t.type === "waiting");
    expect(waiting).toHaveLength(1);
    expect(waiting[0]!.metadata?.waitingProject).toBe("beta");
    expect(waiting[0]!.metadata?.waitingKind).toBe("tasks");
    expect(usePanelStore.getState().getPanelForTab("waiting")?.id.startsWith("window:")).toBe(false);
  } finally {
    usePanelStore.setState(before);
    Object.defineProperty(window, "innerWidth", { value: width, configurable: true });
  }
});
