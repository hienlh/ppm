/**
 * What a chat's code block says about itself: its language's name, the file it names, its diff
 * lines. Nothing here is guessed from the text around the block or from what the code looks like.
 */
import { EDITOR_LANGUAGES } from "@/components/editor/editor-language-picker";
import { reviewLanguage } from "@/components/session-review/review-tokens";
import { FILE_EXT_RE, GLOB_CHARS_RE } from "@/components/shared/markdown-context";
import { normalizeLang } from "@/theme/adapters/shiki-adapter";

/** Names the editor's picker does not list (`EDITOR_LANGUAGES` covers the rest). */
const MORE_LABELS: Record<string, string> = {
  bash: "Shell", shellscript: "Shell", console: "Shell", shellsession: "Shell", "shell-session": "Shell",
  tsx: "TSX", jsx: "JSX", jsonc: "JSON", rust: "Rust", go: "Go", java: "Java", kotlin: "Kotlin", swift: "Swift",
  c: "C", cpp: "C++", csharp: "C#", php: "PHP", ruby: "Ruby", svelte: "Svelte", vue: "Vue", toml: "TOML",
  ini: "INI", docker: "Dockerfile", powershell: "PowerShell", diff: "Diff", patch: "Diff",
};

const PLAIN = new Set(["", "text", "txt", "plain", "plaintext"]);

export function languageLabel(lang: string): string {
  const id = normalizeLang(lang);
  if (PLAIN.has(id)) return "Plain text";
  return MORE_LABELS[id] ?? EDITOR_LANGUAGES.find((l) => l.id === id)?.label ?? lang;
}

export const isDiffLang = (lang: string): boolean => /^(diff|patch)$/i.test(lang);

const isFilePath = (s: string): boolean => FILE_EXT_RE.test(s) && !GLOB_CHARS_RE.test(s);

/** The file a diff's own headers name: the new side, or the old one for a deleted file. */
function diffFile(code: string): string | undefined {
  // `--- ` directly above `+++ `, as `diffRows` reads them: alone, either is a changed line.
  const pair = code.match(/^--- ([^\t\n]+)[^\n]*\n\+\+\+ ([^\t\n]+)/m);
  const git = code.match(/^diff --git \S+ (\S+)/m);
  for (const named of [pair?.[2], pair?.[1], git?.[1]]) {
    const path = named?.replace(/^[ab]\//, "");
    if (path && path !== "/dev/null") return path;
  }
  return undefined;
}

/**
 * A fence's language and file. A file is named only by ` ```ts:path/x.ts `, ` ```path/x.ts ` or a
 * diff's headers.
 */
export function fenceInfo(info: string | undefined, code: string): { lang: string; file?: string } {
  const text = info ?? "";
  const colon = text.indexOf(":");
  if (colon > 0 && isFilePath(text.slice(colon + 1))) return { lang: text.slice(0, colon), file: text.slice(colon + 1) };
  if (isFilePath(text)) return { lang: reviewLanguage(text) ?? "", file: text };
  return { lang: text, file: isDiffLang(text) ? diffFile(code) : undefined };
}

export interface DiffRow {
  kind: "add" | "del" | "same" | "meta";
  /** The line without its sign: the sign is painted, so a selection copies clean code. */
  text: string;
}

export function diffRows(code: string): DiffRow[] {
  const lines = code.split("\n");
  const header = (i: number) => /^(@@|diff --git |index |new file mode |deleted file mode |\\ )/.test(lines[i]!)
    || (lines[i]!.startsWith("--- ") && !!lines[i + 1]?.startsWith("+++ "))
    || (lines[i]!.startsWith("+++ ") && !!lines[i - 1]?.startsWith("--- "));
  const kinds = lines.map((l, i): DiffRow["kind"] => (header(i) ? "meta" : l.startsWith("+") ? "add" : l.startsWith("-") ? "del" : "same"));
  // A unified diff puts a space before its context lines; an AI's hand-written one often does not.
  const padded = lines.every((l, i) => kinds[i] !== "same" || l === "" || l.startsWith(" "));
  return lines.map((l, i) => {
    const kind = kinds[i]!;
    return { kind, text: kind === "add" || kind === "del" || (kind === "same" && padded) ? l.slice(1) : l };
  });
}

/**
 * Has the fenced block in `source` (one `<pre>`'s own slice of the Markdown) got its closing
 * fence? False for text that is not a fence.
 */
export function fenceClosed(source: string): boolean {
  const open = source.match(/^(`{3,}|~{3,})/)?.[1];
  if (!open) return false;
  const lines = source.replace(/\n+$/, "").split("\n");
  const close = lines.length > 1 ? lines[lines.length - 1]!.match(/^[ \t>]*(`{3,}|~{3,})[ \t]*$/)?.[1] : undefined;
  return !!close && close[0] === open[0] && close.length >= open.length;
}
