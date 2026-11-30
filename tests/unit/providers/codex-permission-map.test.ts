import { describe, it, expect } from "bun:test";
import { permissionModeToCodex } from "../../../src/providers/codex-app-server/codex-permission-map.ts";

describe("permissionModeToCodex", () => {
  it("maps bypassPermissions → Full access", () => {
    expect(permissionModeToCodex("bypassPermissions")).toEqual({ sandbox: "danger-full-access", approvalPolicy: "untrusted" });
  });
  it("maps acceptEdits (Smart) → workspace-write + untrusted, so every command reaches PPM's rules", () => {
    expect(permissionModeToCodex("acceptEdits")).toEqual({ sandbox: "workspace-write", approvalPolicy: "untrusted" });
  });
  it("maps default → read-only + untrusted", () => {
    expect(permissionModeToCodex("default")).toEqual({ sandbox: "read-only", approvalPolicy: "untrusted" });
  });
  it("maps plan → read-only + never", () => {
    expect(permissionModeToCodex("plan")).toEqual({ sandbox: "read-only", approvalPolicy: "never" });
  });
  it("falls back to bypassPermissions for unknown / undefined", () => {
    expect(permissionModeToCodex("nonsense")).toEqual({ sandbox: "danger-full-access", approvalPolicy: "untrusted" });
    expect(permissionModeToCodex(undefined)).toEqual({ sandbox: "danger-full-access", approvalPolicy: "untrusted" });
  });
});
