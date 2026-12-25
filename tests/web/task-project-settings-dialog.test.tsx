/** Task settings offer nothing PPM does not act on: the timer behind "Check handed-off work every" is gone (ppm/89). */
import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", window.MutationObserver);
afterAll(uninstallDom);
const { TaskProjectSettingsDialog } = await import("../../src/web/components/ppm-tasks/settings/task-project-settings-dialog");
const { ppmTasksClient } = await import("../../src/web/lib/ppm-tasks/ppm-tasks-client");

test("the General tab has the switch and no check interval", async () => {
  const client = ppmTasksClient as unknown as { settings: unknown };
  const real = client.settings;
  client.settings = async () => ({ project: { name: "demo", enabled: true, checkIntervalMin: 45 }, statuses: [], members: [], fieldDefs: [] });
  const view = await mount(<TaskProjectSettingsDialog open onOpenChange={() => {}} project="demo" />);
  try {
    await Bun.sleep(20);
    const shown = document.body.textContent ?? "";
    expect(shown).toContain("Tasks for demo");
    expect(shown).not.toContain("handed-off work");
    expect(document.querySelector('[aria-label="Check interval in minutes"]')).toBeNull();
  } finally {
    await view.unmount();
    client.settings = real;
  }
});
