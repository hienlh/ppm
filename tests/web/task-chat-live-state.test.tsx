/**
 * The chat working on a task shows its own live state, and follows it without a reload (ppm/89).
 *
 * Nothing has written the old "check of handed-off work" since `child_alerts` took over, so a task that still carries
 * one ("stalled 40 min") must not draw it over the chat's real state. And `tasks:link_states`, sent with every turn,
 * re-reads the open task pages only: rows get their state from a hook of their own.
 */
import { afterAll, afterEach, describe, expect, test } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { TaskWorkingSessionBlock } = await import("../../src/web/components/ppm-tasks/task-working-session-block");
const { TaskWorkingSessionChip } = await import("../../src/web/components/ppm-tasks/kit/task-working-session-chip");
// A copy of its own: the store follows the first window it sees, which in a whole run is another test file's.
const ownStore = "../../src/web/stores/ppm-tasks-store?live-state";
const { ensurePpmTasksEvents, ppmTasksStore } = (await import(ownStore)) as typeof import("../../src/web/stores/ppm-tasks-store");
const { ppmTasksClient } = await import("../../src/web/lib/ppm-tasks/ppm-tasks-client");

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

/** What an older server, or a cached answer, may still send. */
const OLD_CHECK = { state: "stalled", since: Date.now() - 40 * 60_000, lastProgressAt: Date.now() - 40 * 60_000 };

function working(state: string) {
  return { kind: "session", session: { sessionId: "chat-1", state, title: "Fix login", providerId: "claude", check: OLD_CHECK } } as never;
}

async function text(node: React.ReactElement): Promise<string> {
  view = await mount(node);
  const out = view.container.textContent ?? "";
  await view.unmount();
  view = null;
  return out;
}

describe("the working chat's state", () => {
  const old = { check: OLD_CHECK } as object;
  for (const [state, label] of [["running", "Running"], ["waiting_card", "Waiting on you"], ["idle", "Idle"]] as const) {
    test(`${state} reads "${label}" in the block, never the old check`, async () => {
      const shown = await text(
        <TaskWorkingSessionBlock task={{ number: 7, project: "demo" }} working={working(state)} {...old} onOpen={() => {}} onStartChat={() => {}} />,
      );
      expect(shown).toContain(label);
      expect(shown.toLowerCase()).not.toContain("stalled");
    });

    test(`${state} is what the chip says`, async () => {
      const shown = await text(<TaskWorkingSessionChip working={working(state)} {...old} onOpen={() => {}} />);
      expect(shown).toBe(state === "waiting_card" ? "Fix login· waiting on you" : "Fix login");
    });
  }
});

describe("tasks:link_states", () => {
  test("re-reads the open task pages of that project and no list", async () => {
    const asked: string[] = [];
    const client = ppmTasksClient as unknown as { list: unknown; get: unknown };
    const real = { list: client.list, get: client.get };
    client.list = async () => { asked.push("list"); return { projects: [], tasks: [] }; };
    client.get = async (id: string) => {
      asked.push(id);
      return { task: { id, project: id === "other" ? "elsewhere" : "demo" }, children: [], linkStates: [], jiraSite: null };
    };
    const store = ppmTasksStore.getState();
    const stop = [store.watchList({ project: "demo", closed: false }), store.watchDetail("open"), store.watchDetail("other")];
    try {
      ensurePpmTasksEvents();
      await Bun.sleep(5);
      asked.length = 0;
      window.dispatchEvent(new CustomEvent("tasks:link_states", { detail: { type: "tasks:link_states", project: "demo" } }));
      await Bun.sleep(5);
      expect(asked).toEqual(["open"]);
      // A change of the tasks themselves still re-reads both.
      asked.length = 0;
      window.dispatchEvent(new CustomEvent("tasks:project_changed", { detail: { type: "tasks:project_changed", project: "demo" } }));
      await Bun.sleep(5);
      expect(asked.sort()).toEqual(["list", "open"]);
    } finally {
      for (const s of stop) s();
      Object.assign(client, real);
    }
  });
});
