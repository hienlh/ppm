import { tmpdir } from "node:os";
import { isAbsolute, resolve } from "node:path";

/**
 * What the hard-limit rules know about a shell command's own variables and temporary folders, so a
 * delete or an isolated `PPM_HOME` can be judged by where it really points.
 *
 * A variable is known when the same command assigns it exactly once: to a fresh `mktemp -d` (a
 * folder the command just made), or to one literal path. Anything else (assigned twice, from
 * another variable, from a program's output) is unknown, and a rule that needs it asks as before.
 * A temporary path is one strictly inside the OS temp folder (which holds every chat's scratchpad)
 * or `/tmp`, `/var/tmp`; the temp folder itself is not one.
 */

export type ShellVar = { kind: "temp" } | { kind: "path"; value: string } | { kind: "unknown" };

const MKTEMP_DIR = /^(?:\$\(\s*mktemp\s+(?:-[A-Za-z]*d[A-Za-z]*\b[^)]*)\)|`\s*mktemp\s+-[A-Za-z]*d[A-Za-z]*\b[^`]*`)$/;
// bash: `NAME=value` at the start of a statement or after `export`; PowerShell: `$name = "value"` and `$env:NAME = …`.
const BASH_ASSIGN = /(?:^|[;&|\n(]\s*|\bexport\s+)([A-Za-z_][A-Za-z0-9_]*)=(\$\([^)]*\)|`[^`]*`|"[^"$`]*"|'[^']*'|[^\s;&|"'`$()]+)/g;
const PS_ASSIGN = /\$(?:env:)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*("[^"$`]*"|'[^']*'|\(?\s*New-TemporaryFile\b[^;\n]*)/gi;

const unquote = (v: string): string => (/^(["']).*\1$/s.test(v) ? v.slice(1, -1) : v);

/** The command's own variables, by name (bash names are case-sensitive; PowerShell's are folded). */
export function shellVariables(command: string): Map<string, ShellVar> {
  const vars = new Map<string, ShellVar>();
  const set = (name: string, value: ShellVar) => vars.set(name, vars.has(name) ? { kind: "unknown" } : value);
  for (const m of command.matchAll(BASH_ASSIGN)) {
    const raw = m[2]!;
    set(m[1]!, MKTEMP_DIR.test(raw) ? { kind: "temp" } : /^[$`]/.test(raw) ? { kind: "unknown" } : { kind: "path", value: unquote(raw) });
  }
  for (const m of command.matchAll(PS_ASSIGN)) {
    const raw = m[2]!;
    set(m[1]!.toLowerCase(), /New-TemporaryFile/i.test(raw) ? { kind: "unknown" } : { kind: "path", value: unquote(raw) });
  }
  return vars;
}

/** `/c/Users/…` and `C:\Users\…` the same way, lower-cased on Windows. */
function normal(p: string): string {
  let s = p.replace(/\\/g, "/");
  const drive = /^\/([a-zA-Z])(\/|$)/.exec(s);
  if (drive && process.platform === "win32") s = `${drive[1]}:/${s.slice(3)}`;
  s = resolve(s).replace(/\\/g, "/");
  return process.platform === "win32" ? s.toLowerCase() : s;
}

function tempRoots(): string[] {
  const roots = [tmpdir(), process.env.TEMP, process.env.TMP, "/tmp", "/var/tmp"].filter((r): r is string => !!r);
  return [...new Set(roots.map(normal))];
}

/** Whether `path` (absolute) lies strictly inside a temporary folder. */
export function insideTemp(path: string): boolean {
  if (!path || (!isAbsolute(path) && !/^\/[a-zA-Z]\//.test(path) && !/^[A-Za-z]:[\\/]/.test(path))) return false;
  if (/(^|[\\/])\.\.([\\/]|$)/.test(path)) return false;
  const p = normal(path);
  return tempRoots().some((root) => p.startsWith(root.endsWith("/") ? root : `${root}/`) && p.length > root.length + 1);
}

/**
 * A word with the command's own variables filled in: `"$PPM_HOME"`, `$S/out.txt`, `${S}\x`, `$s\m7.csv`.
 * `temp` when it names a folder the command made with `mktemp -d` or something inside it; the
 * expanded text otherwise; null when a variable in it is not known.
 */
export function expandWord(word: string, vars: Map<string, ShellVar>): { temp: true } | { text: string } | null {
  const ref = /^\$(?:env:)?\{?([A-Za-z_][A-Za-z0-9_]*)\}?(.*)$/s.exec(word);
  if (ref) {
    const v = vars.get(ref[1]!) ?? vars.get(ref[1]!.toLowerCase());
    const rest = ref[2] ?? "";
    if (!v || v.kind === "unknown" || /\$|`|\.\./.test(rest)) return null;
    if (v.kind === "temp") return rest === "" || /^[\\/]/.test(rest) ? { temp: true } : null;
    return { text: v.value + rest };
  }
  return /[$`]/.test(word) ? null : { text: word };
}
