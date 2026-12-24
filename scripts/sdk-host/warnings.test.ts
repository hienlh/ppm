// bun test scripts/sdk-host/ (from a scratch copy: Bun runs only in scratch folders on the shared PC).
import { describe, expect, test } from "bun:test";

import { SHADOWED_CODE, silenceShadowedCanUseTool, warningCode } from "./warnings.ts";

function fakeProcess() {
  const seen: unknown[][] = [];
  const target = { emitWarning: (...args: unknown[]) => void seen.push(args) } as { emitWarning: (w: string | Error, ...r: unknown[]) => void };
  silenceShadowedCanUseTool(target);
  return { target, seen };
}

describe("silenceShadowedCanUseTool", () => {
  test("drops the SDK's warning, in the options form it uses", () => {
    const { target, seen } = fakeProcess();
    target.emitWarning("canUseTool will not be invoked: permissionMode 'bypassPermissions' …", { code: SHADOWED_CODE });
    expect(seen).toEqual([]);
  });

  test("drops it in the (type, code) form and from an Error carrying the code", () => {
    const { target, seen } = fakeProcess();
    target.emitWarning("x", "Warning", SHADOWED_CODE);
    target.emitWarning(Object.assign(new Error("x"), { code: SHADOWED_CODE }));
    expect(seen).toEqual([]);
  });

  test("lets every other warning through untouched", () => {
    const { target, seen } = fakeProcess();
    target.emitWarning("something else", { code: "OTHER" });
    target.emitWarning("plain");
    target.emitWarning("typed", "DeprecationWarning", "DEP0001");
    expect(seen).toEqual([["something else", { code: "OTHER" }], ["plain"], ["typed", "DeprecationWarning", "DEP0001"]]);
  });

  test("warningCode reads each form", () => {
    expect(warningCode("w", [{ code: "A" }])).toBe("A");
    expect(warningCode("w", ["Warning", "B"])).toBe("B");
    expect(warningCode(Object.assign(new Error("w"), { code: "C" }), [])).toBe("C");
    expect(warningCode("w", [])).toBeUndefined();
  });
});
