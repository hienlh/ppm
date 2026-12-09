/**
 * Windows command lines, quoted the way the child will split them again.
 *
 * Windows hands a process one string, and the C runtime (Bun included) splits it back into
 * arguments with `CommandLineToArgvW`'s rules: whitespace separates, a `"…"` span keeps it, and a
 * run of backslashes is literal unless it precedes a quote. A path with a space that reaches the
 * child unquoted therefore arrives in pieces — under the user "Games Room", `bun run
 * C:\Users\Games Room\…\index.ts` ran `C:\Users\Games` and failed with "Module not found".
 * Windows PowerShell 5.1's `Start-Process -ArgumentList <array>` joins the array with spaces and
 * quotes nothing, which is why callers build the line here and pass it as one string.
 */

/** One argument, quoted only when it needs to be (empty, whitespace or a quote inside). */
export function quoteWindowsArg(arg: string): string {
  if (arg !== "" && !/[\s"]/.test(arg)) return arg;
  let out = '"';
  let backslashes = 0;
  for (const ch of arg) {
    if (ch === "\\") {
      backslashes++;
      continue;
    }
    // Backslashes before a quote are doubled, and the quote itself escaped.
    if (ch === '"') out += "\\".repeat(backslashes * 2 + 1) + '"';
    else out += "\\".repeat(backslashes) + ch;
    backslashes = 0;
  }
  // Trailing backslashes sit before the closing quote, so they are doubled too.
  return out + "\\".repeat(backslashes * 2) + '"';
}

/** Arguments joined into one command-line string. */
export function windowsCommandLine(args: readonly string[]): string {
  return args.map(quoteWindowsArg).join(" ");
}
