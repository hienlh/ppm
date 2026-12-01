import { describe, expect, test } from "bun:test";
import { needsActionConfirm, sensitiveActionLabel } from "../../../../src/web/remote-viewer/console-host/console-host-action-confirm";

describe("which actions through PPM need their own fingerprint", () => {
  test("the direct path never asks", () => {
    for (const s of ["uac", "lock", "login", "elevated", "desktop"] as const) {
      expect(needsActionConfirm("direct", s, "click")).toBe(false);
    }
    expect(needsActionConfirm("direct", "lock", "sas")).toBe(false);
  });

  test("the relay asks on every administrator and sign-in surface, and for Ctrl+Alt+Del anywhere", () => {
    for (const s of ["uac", "elevated", "lock", "login", "cad", "secure"] as const) {
      expect(needsActionConfirm("relay", s, "click")).toBe(true);
      expect(needsActionConfirm("relay", s, "type")).toBe(true);
    }
    expect(needsActionConfirm("relay", "desktop", "sas")).toBe(true);
  });

  test("the relay does not ask on the normal desktop", () => {
    expect(needsActionConfirm("relay", "desktop", "click")).toBe(false);
    expect(needsActionConfirm("relay", "desktop", "type")).toBe(false);
  });

  test("the prompt names the action in plain words", () => {
    expect(sensitiveActionLabel("uac", "click")).toBe("Click the administrator prompt (UAC)");
    expect(sensitiveActionLabel("lock", "type")).toBe("Type into the lock screen");
    expect(sensitiveActionLabel("desktop", "sas")).toBe("Press Ctrl+Alt+Del");
  });
});
