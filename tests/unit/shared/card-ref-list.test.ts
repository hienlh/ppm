/**
 * `cardRefList`: the card ids a `supersedes` (or `cards`) field names, in the forms models write.
 */
import { describe, expect, it } from "bun:test";
import { cardRefList } from "../../../src/shared/card-withdraw.ts";

describe("cardRefList", () => {
  it("reads one id, ids separated by commas or spaces, and the text of a list", () => {
    expect(cardRefList("916285e9-43c9-421c-9d97-d5d5b8dff56c")).toEqual(["916285e9-43c9-421c-9d97-d5d5b8dff56c"]);
    expect(cardRefList(" a, b ;c  d ")).toEqual(["a", "b", "c", "d"]);
    expect(cardRefList('["a", "b"]')).toEqual(["a", "b"]);
    expect(cardRefList("[a, 'b']")).toEqual(["a", "b"]);
    expect(cardRefList("")).toEqual([]);
  });

  it("keeps only the id-like words when the text has prose around ids, without repeats", () => {
    expect(cardRefList("916285e9 — the question changed")).toEqual(["916285e9"]);
    expect(cardRefList("916285e9, a9d096cb-8e1f and 916285e9")).toEqual(["916285e9", "a9d096cb-8e1f"]);
  });

  it("keeps a real list, and reads nothing else", () => {
    expect(cardRefList(["a", "b"])).toEqual(["a", "b"]);
    expect(cardRefList(["a", 1])).toBeNull();
    expect(cardRefList('[1, 2]')).toBeNull();
    expect(cardRefList(7)).toBeNull();
    expect(cardRefList(undefined)).toBeNull();
  });
});
