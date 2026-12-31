/** While notes are off for a project there is no block at all; the project's menu holds the switch. */
import { afterAll, expect, test } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
// The dialog's focus trap watches the DOM, and the harness does not install this one.
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
const { act } = await import("react");
const { WorkNotesSection } = await import("../../src/web/components/work-notes/work-notes-section");
const { ProjectWorkNotesDialog } = await import("../../src/web/components/projects/project-work-notes-dialog");

afterAll(uninstallDom);

const envelope = (data: unknown) => new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const settle = (ms = 30) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
const block = (projectName: string) => <WorkNotesSection projectName={projectName} workKind="spec" workRef="login" />;

/** A server whose switch is per project. Returns the URLs written to. */
function server(on: Record<string, boolean>) {
  const writes: string[] = [];
  installGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const project = /\/api\/projects?\/([^/]+)\//.exec(url)![1]!;
    if (init?.method === "PUT") {
      writes.push(url);
      on[project] = JSON.parse(String(init.body)).on;
      return envelope({});
    }
    if (url.endsWith("/settings")) return envelope(on[project] ? { workNotes: true } : {});
    return envelope({ on: !!on[project], notes: [] });
  });
  return writes;
}

test("off, loading and failed all render nothing", async () => {
  for (const answer of [
    async () => envelope({ on: false, notes: [] }),
    () => new Promise<Response>(() => {}),
    async () => new Response("{}", { status: 500 }),
  ]) {
    installGlobal("fetch", answer);
    const view = await mount(block("app"));
    await settle();
    expect(view.container.innerHTML).toBe("");
    await view.unmount();
  }
});

test("on shows the block, without a switch of its own", async () => {
  server({ app: true });
  const view = await mount(block("app"));
  await settle();
  await click(view.container.querySelector("button[aria-expanded]"));
  await settle();
  expect(view.container.querySelector('input[aria-label="Announcement"]')).not.toBeNull();
  expect(view.container.textContent).not.toContain("Turn o");
  await view.unmount();
});

test("the project's switch shows and hides the block of that project only", async () => {
  const writes = server({});
  const app = await mount(block("app"));
  const other = await mount(block("other"));
  const dialog = await mount(<ProjectWorkNotesDialog projectName="app" open onClose={() => {}} />);
  await settle();
  const flip = async () => {
    await click(document.querySelector('[role="switch"]'));
    await settle();
  };
  await flip();
  expect(app.container.textContent).toContain("Work notes");
  expect(other.container.innerHTML).toBe("");
  await flip();
  expect(app.container.innerHTML).toBe("");
  expect(writes.map((u) => new URL(u, "http://localhost/").pathname)).toEqual(Array(2).fill("/api/project/app/work-notes/switch"));
  await dialog.unmount();
  await app.unmount();
  await other.unmount();
});
