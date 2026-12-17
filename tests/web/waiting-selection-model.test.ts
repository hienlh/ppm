import { describe, expect, it } from "bun:test";
import { nextSelection, resolveSelection } from "../../src/web/components/assistant/waiting/waiting-selection-model";

const ids = (...a: string[]) => a;
const set = (...a: string[]) => new Set(a);

describe("which request opens when the open one leaves", () => {
  it("is the neighbour after it in the order the user was walking", () => {
    expect(nextSelection(ids("a", "b", "c", "d"), set("a", "c", "d"), "b")).toBe("c");
  });

  it("is the one before it when it was the last", () => {
    expect(nextSelection(ids("a", "b", "c"), set("a", "b"), "c")).toBe("b");
  });

  it("skips neighbours that left as well (a held answer, a second answer)", () => {
    expect(nextSelection(ids("a", "b", "c", "d"), set("a", "d"), "b")).toBe("d");
    expect(nextSelection(ids("a", "b", "c", "d"), set("a"), "c")).toBe("a");
  });

  it("is nothing when nothing is left, or when the order never held it", () => {
    expect(nextSelection(ids("a"), set(), "a")).toBeNull();
    expect(nextSelection(ids("a", "b"), set("a", "b"), "z")).toBeNull();
  });

  it("never picks a card that was not in the order: one that only arrived, or came back later", () => {
    // `x` arrived after the user opened `b`; `a` was answered earlier and came back with an update.
    expect(nextSelection(ids("b", "c"), set("a", "c", "x"), "b")).toBe("c");
    expect(nextSelection(ids("b"), set("a", "x"), "b")).toBeNull();
  });
});

describe("the request the window shows", () => {
  it("is the selected one while it is in the list, whatever else arrives, returns or sorts above it", () => {
    for (const rowIds of [ids("a", "b", "c"), ids("x", "a", "b", "c"), ids("c", "b", "a"), ids("urgent", "a", "b")]) {
      expect(resolveSelection({ selected: "b", rowIds, order: ids("a", "b", "c") })).toBe("b");
    }
  });

  it("opens the first request when nothing is selected yet, and the caller pins it", () => {
    expect(resolveSelection({ selected: null, rowIds: ids("a", "b"), order: [] })).toBe("a");
    expect(resolveSelection({ selected: null, rowIds: [], order: [] })).toBeNull();
  });

  it("moves to the neighbour when the selected one leaves, not to the top of the list", () => {
    expect(resolveSelection({ selected: "c", rowIds: ids("a", "b", "d", "e"), order: ids("a", "b", "c", "d", "e") })).toBe("d");
    // a card that sorted above while the user read does not become the answer
    expect(resolveSelection({ selected: "c", rowIds: ids("new", "a", "b", "d"), order: ids("a", "b", "c", "d") })).toBe("d");
  });

  it("falls back to the first request only when the order knows nothing of the selected one", () => {
    expect(resolveSelection({ selected: "gone", rowIds: ids("a", "b"), order: ids("a", "b") })).toBe("a");
  });
});
