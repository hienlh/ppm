/** A read of the notes that started before a write must not be what the block shows after it. */
import { afterAll, expect, test } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { WorkNotesSection } = await import("../../src/web/components/work-notes/work-notes-section");
const { workNotesApi } = await import("../../src/web/lib/api-work-notes");

afterAll(uninstallDom);

const envelope = (data: unknown) => new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const settle = (ms = 30) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

test("a read that answers late does not bring back the old switch", async () => {
  let on = true;
  let reads = 0;
  let release = () => {};
  const held = new Promise<void>((resolve) => { release = resolve; });
  installGlobal("fetch", async (_input: RequestInfo | URL, init?: RequestInit) => {
    if (init?.method === "PUT") {
      on = false;
      return envelope({});
    }
    const asked = on;
    // The read that opening the block starts answers only after the switch was turned off.
    if (++reads === 2) await held;
    return envelope({ on: asked, notes: [] });
  });
  const view = await mount(<WorkNotesSection projectName="app" workKind="spec" workRef="login" />);
  await settle();
  await click(view.container.querySelector("button[aria-expanded]"));
  await settle();
  await act(async () => { await workNotesApi.setOn("app", false); });
  await settle();
  expect(view.container.innerHTML).toBe("");
  release();
  await settle();
  expect(view.container.innerHTML).toBe("");
  await view.unmount();
});
