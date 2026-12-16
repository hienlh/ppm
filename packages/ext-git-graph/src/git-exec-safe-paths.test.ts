import { describe, expect, test } from "bun:test";
import { assertSafeFilePaths } from "./git-exec.ts";

// A name that starts with `-` is a legal file name (`-.png`, `--output=x`). Every git call puts
// the path after `--`, so the guard must let it through and still refuse the rest.
describe("assertSafeFilePaths", () => {
  const root = "/work/repo";

  test("accepts a file named with a leading dash", () => {
    expect(() => assertSafeFilePaths(["-.png", "--output=x", "-", "dir/-b"], root)).not.toThrow();
  });

  test("still refuses empty, absolute, control-character and escaping paths", () => {
    for (const bad of ["", "/etc/passwd", "a\nb", "a\0b"]) {
      expect(() => assertSafeFilePaths([bad], root)).toThrow("Invalid file path");
    }
    for (const bad of ["../x", "a/../../x", "-/../../x"]) {
      expect(() => assertSafeFilePaths([bad], root)).toThrow("escapes project root");
    }
  });
});
