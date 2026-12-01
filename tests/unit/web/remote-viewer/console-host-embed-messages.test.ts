import { describe, expect, test } from "bun:test";
import { parseParentMessage } from "../../../../src/web/console-host-page/embed-messages";

const parent = {};

describe("messages the embedded console host page accepts", () => {
  test("a fit from its own parent", () => {
    expect(parseParentMessage({ source: parent, data: { type: "ppm-console-host", event: "fit", width: 390, height: 700 } }, parent))
      .toEqual({ type: "ppm-console-host", event: "fit", width: 390, height: 700 });
  });

  test("nothing from any other window, even a well-formed fit", () => {
    expect(parseParentMessage({ source: {}, data: { type: "ppm-console-host", event: "fit", width: 1, height: 1 } }, parent)).toBeNull();
  });

  test("no other instruction from the parent", () => {
    for (const data of [
      { type: "ppm-console-host", event: "ready" },
      { type: "ppm-console-host", event: "input", code: "KeyA" },
      { type: "ppm-console-host", event: "fit", width: "390", height: 700 },
      { type: "ppm-file-drop" },
      "fit",
      null,
    ]) {
      expect(parseParentMessage({ source: parent, data }, parent)).toBeNull();
    }
  });
});
