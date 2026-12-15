/**
 * The Total row, the column header and the process rows must put every column in the same
 * place. They already shared one grid template; what differed was the scrollbar: the scrolling
 * body reserves a gutter on its right and the header and Total row, which do not scroll, did
 * not — so their columns sat one scrollbar-width to the right of the rows' (ppm/166).
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { ProcessTable } = await import("../../src/web/components/system/process-table");
const { PROCESS_ROW_GRID_CLASS } = await import("../../src/web/components/system/process-columns-grid");

function proc(pid: number) {
  return {
    pid, ppid: -1, name: "p" + pid, command: "p" + pid, cpu: 1, ramMB: 10, ppm: false, protected: false,
    swapMB: 1, diskReadBps: 0, diskWriteBps: 0, gpuPct: 0, gpuMemMB: 0, netInBps: 0, netOutBps: 0,
  };
}

const SNAPSHOT = {
  ts: 0, platform: "linux", tier: "full", intervalMs: 2000,
  system: { gpus: [], processCount: 3 },
  groups: [], processes: [proc(1), proc(2), proc(3)],
  processColumns: { swap: true, disk: true, gpu: true, net: true },
  total: { cpu: 3, ramMB: 30, processCount: 3 }, warnings: [],
} as never;

describe("process table column alignment", () => {
  it("header, rows and Total row share one grid template and one scrollbar gutter", async () => {
    // happy-dom gives the virtualizer no height, so the table draws no rows; a row is mounted on its own.
    const { buildProcessGrid } = await import("../../src/web/components/system/process-columns-grid");
    const { ProcessRow } = await import("../../src/web/components/system/process-row");
    const grid = buildProcessGrid(SNAPSHOT.processColumns, null);
    const rowView = await mount(<ProcessRow proc={proc(1) as never} indent={false} grid={grid} onKillClick={() => {}} />);
    const view = await mount(<ProcessTable snapshot={SNAPSHOT} />);
    try {
      const root = view.container.querySelector('[data-testid="sysmon-processes"]') as HTMLElement;
      const total = root.querySelector('[data-testid="sysmon-total"]') as HTMLElement;
      const header = root.querySelector('[role="row"]') as HTMLElement;
      const body = root.querySelector(".overflow-y-auto") as HTMLElement;
      const row = rowView.container.querySelector('[data-testid="sysmon-process-row"]') as HTMLElement;

      for (const el of [header, total, row]) {
        for (const cls of PROCESS_ROW_GRID_CLASS.split(" ")) expect(el.className).toContain(cls);
      }
      // Same number of cells as a row: name, cpu, ram, 4 optional columns, action.
      expect(total.children.length).toBe(row.children.length);
      expect(header.children.length).toBe(row.children.length);

      // The scrolling body and the two fixed rows reserve the same gutter.
      for (const el of [body, header, total]) expect(el.className).toContain("[scrollbar-gutter:stable]");
      // `scrollbar-gutter` only applies to a scroll container.
      for (const el of [header, total]) expect(el.className).toContain("overflow-hidden");
    } finally {
      await view.unmount();
      await rowView.unmount();
    }
  });
});
