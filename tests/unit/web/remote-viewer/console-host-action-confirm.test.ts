import { describe, expect, test } from "bun:test";
import { needsActionConfirm, sensitiveActionLabel } from "../../../../src/web/remote-viewer/console-host/console-host-action-confirm";

describe("which actions through PPM need their own fingerprint", () => {
  test("the direct path never asks", () => {
    for (const s of ["uac", "lock", "login", "elevated", "desktop"] as const) {
      expect(needsActionConfirm("direct", s, "click")).toBe(false);
    }
    expect(needsActionConfirm("direct", "lock", "sas")).toBe(false);
  });

  test("the relay asks on every administrator, lock and sign-in surface, the service's list", () => {
    for (const s of ["uac", "elevated", "lock", "login", "secure"] as const) {
      expect(needsActionConfirm("relay", s, "click")).toBe(true);
      expect(needsActionConfirm("relay", s, "sas")).toBe(true);
    }
  });

  test("the relay does not ask on the normal desktop, Ctrl+Alt+Del included", () => {
    expect(needsActionConfirm("relay", "desktop", "click")).toBe(false);
    expect(needsActionConfirm("relay", "desktop", "sas")).toBe(false);
  });

  test("the prompt names the admin program the service reports", () => {
    expect(sensitiveActionLabel("elevated", "click", "taskmgr.exe")).toBe("Click the administrator window (Task Manager)");
    expect(sensitiveActionLabel("elevated", "click", "C:\\Tools\\foo.exe")).toBe("Click the administrator window (foo.exe)");
    expect(sensitiveActionLabel("uac", "click", null)).toBe("Click the administrator prompt (UAC)");
  });

  test("the prompt names the action in plain words", () => {
    expect(sensitiveActionLabel("uac", "click")).toBe("Click the administrator prompt (UAC)");
    expect(sensitiveActionLabel("lock", "type")).toBe("Type into the lock screen");
    expect(sensitiveActionLabel("desktop", "sas")).toBe("Press Ctrl+Alt+Del");
  });
});
