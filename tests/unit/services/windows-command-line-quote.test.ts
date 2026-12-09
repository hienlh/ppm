/**
 * A path with a space reaches a Windows child in one piece only if the command line quotes it:
 * under the user "Games Room", an unquoted `C:\Users\Games Room\…\index.ts` arrived as
 * `C:\Users\Games` ("Module not found").
 */
import { describe, expect, it } from "bun:test";
import { quoteWindowsArg, windowsCommandLine } from "../../../src/services/windows-command-line-quote.ts";

describe("quoteWindowsArg", () => {
  it("leaves a plain argument alone", () => {
    expect(quoteWindowsArg("__ensure_supervisor__")).toBe("__ensure_supervisor__");
    expect(quoteWindowsArg("C:\\p\\index.ts")).toBe("C:\\p\\index.ts");
  });

  it("quotes a path with a space", () => {
    expect(quoteWindowsArg("C:\\Users\\Games Room\\.bun\\index.ts")).toBe('"C:\\Users\\Games Room\\.bun\\index.ts"');
  });

  it("quotes an empty argument so it is not dropped", () => {
    expect(quoteWindowsArg("")).toBe('""');
  });

  it("escapes a quote and the backslashes before it", () => {
    expect(quoteWindowsArg('say "hi"')).toBe('"say \\"hi\\""');
    expect(quoteWindowsArg('a\\"b')).toBe('"a\\\\\\"b"');
  });

  it("doubles trailing backslashes so the closing quote stays a quote", () => {
    expect(quoteWindowsArg("C:\\Games Room\\")).toBe('"C:\\Games Room\\\\"');
  });
});

describe("windowsCommandLine", () => {
  it("joins the arguments, quoting only what needs it", () => {
    expect(windowsCommandLine(["run", "C:\\Users\\Games Room\\s.ts", "8080", "_"]))
      .toBe('run "C:\\Users\\Games Room\\s.ts" 8080 _');
  });
});
