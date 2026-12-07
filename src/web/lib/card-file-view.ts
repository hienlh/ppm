/**
 * How the card-file viewer (`card-file-viewer.tsx`) shows one file on a report card, so nobody
 * has to download a file just to read it.
 *
 * Pictures, videos and PDFs keep the kind PPM sniffed from their bytes when it stored the copy.
 * Every other file is `other` and served as `application/octet-stream`; the viewer reads those
 * bytes itself and shows them as text when the name says they are text: Markdown rendered, code
 * and any other text with syntax colours. HTML and SVG are shown as their source, never as a page,
 * because a page would run on PPM's origin. Nothing here trusts the name alone: the bytes must
 * still decode as UTF-8 with no NUL (`decodeCardText`), or the viewer says there is no preview.
 *
 * Kept free of React and stores so it runs under `bun:test`.
 */
import type { CardFile } from "../../shared/card-files";

/** What the viewer draws: the media kinds as they are, text as Markdown or as code, or nothing. */
export type CardFileViewMode = "image" | "video" | "pdf" | "markdown" | "code" | "none";

export interface CardFileView {
  mode: CardFileViewMode;
  /** For `code`: the language to colour it as (a shiki id or alias); absent for plain text. */
  lang?: string;
  /** Why a text file gets no preview: it is larger than {@link CARD_TEXT_PREVIEW_MAX_BYTES}. */
  tooLarge?: boolean;
}

/** The largest text file the viewer reads into the page; larger ones are Download only. */
export const CARD_TEXT_PREVIEW_MAX_BYTES = 2 * 1024 * 1024;
/**
 * Text larger than this is shown plain, Markdown included: colouring 256 KB of code already
 * takes half a second, and the Markdown renderer's math pass grows faster than the text (a
 * 300 KB document with one `\(` held the page for 22 s).
 */
export const CARD_TEXT_FORMAT_MAX_BYTES = 256 * 1024;

const MARKDOWN_EXTENSIONS = new Set(["md", "markdown", "mdown", "mkd", "mdx"]);

/** Text extensions, each with the language shiki colours it as (`""`: plain text). */
const CODE_EXTENSIONS: Record<string, string> = {
  txt: "", text: "", log: "", out: "", csv: "csv", tsv: "tsv",
  json: "json", jsonc: "jsonc", jsonl: "json", ndjson: "json", json5: "json5",
  yaml: "yaml", yml: "yaml", toml: "toml", ini: "ini", cfg: "ini", conf: "ini", properties: "properties", env: "dotenv",
  xml: "xml", html: "html", htm: "html", svg: "xml", css: "css", scss: "scss", sass: "sass", less: "less",
  js: "javascript", mjs: "javascript", cjs: "javascript", jsx: "jsx",
  ts: "typescript", mts: "typescript", cts: "typescript", tsx: "tsx", vue: "vue", svelte: "svelte",
  py: "python", rb: "ruby", go: "go", rs: "rust", java: "java", kt: "kotlin", kts: "kotlin", scala: "scala",
  swift: "swift", c: "c", h: "c", cc: "cpp", cpp: "cpp", cxx: "cpp", hpp: "cpp", cs: "csharp", fs: "fsharp",
  php: "php", pl: "perl", lua: "lua", r: "r", dart: "dart", ex: "elixir", exs: "elixir", erl: "erlang",
  sh: "bash", bash: "bash", zsh: "bash", fish: "fish", ps1: "powershell", psm1: "powershell", bat: "bat", cmd: "bat",
  sql: "sql", graphql: "graphql", gql: "graphql", proto: "proto", prisma: "prisma",
  diff: "diff", patch: "diff", tf: "hcl", hcl: "hcl", gradle: "groovy", groovy: "groovy",
  rst: "rst", adoc: "asciidoc", tex: "latex", srt: "", vtt: "",
};
/** Names that carry no extension but are text. */
const CODE_NAMES: Record<string, string> = {
  dockerfile: "docker", makefile: "make", license: "", readme: "", changelog: "",
  ".gitignore": "", ".gitattributes": "", ".editorconfig": "ini", ".npmrc": "ini", ".env": "dotenv",
  ".bashrc": "bash", ".zshrc": "bash", ".profile": "bash", ".prettierrc": "json", ".eslintrc": "json",
};

/** The file's extension, lowercased, without the dot; `""` for none (`.env` has none). */
function extensionOf(name: string): string {
  const base = name.slice(Math.max(name.lastIndexOf("/"), name.lastIndexOf("\\")) + 1).toLowerCase();
  const dot = base.lastIndexOf(".");
  return dot > 0 ? base.slice(dot + 1) : "";
}

/** How the viewer shows `file`; the card offers its in-PPM view whenever this is not `none`. */
export function cardFileView(file: Pick<CardFile, "kind" | "name" | "size">): CardFileView {
  if (file.kind !== "other") return { mode: file.kind };
  const base = file.name.slice(Math.max(file.name.lastIndexOf("/"), file.name.lastIndexOf("\\")) + 1).toLowerCase();
  const ext = extensionOf(base);
  // `.env.local`, `.env.production`: the same environment files under another suffix.
  const named = CODE_NAMES[base] ?? (base.startsWith(".env.") ? "dotenv" : undefined);
  let view: CardFileView;
  if (MARKDOWN_EXTENSIONS.has(ext)) view = { mode: "markdown" };
  else if (ext in CODE_EXTENSIONS) view = { mode: "code", ...(CODE_EXTENSIONS[ext] ? { lang: CODE_EXTENSIONS[ext] } : {}) };
  else if (named !== undefined) view = { mode: "code", ...(named ? { lang: named } : {}) };
  else return { mode: "none" };
  return file.size > CARD_TEXT_PREVIEW_MAX_BYTES ? { mode: "none", tooLarge: true } : view;
}

/** The word on the card's button that opens the view. */
export function cardFileOpenLabel(mode: CardFileViewMode): string {
  if (mode === "video") return "Play";
  if (mode === "markdown" || mode === "code") return "Read";
  if (mode === "pdf") return "View";
  return "Open";
}

/**
 * The bytes as text, or null when they are not: invalid UTF-8 or a NUL anywhere means a binary
 * file wearing a text name, which the viewer then refuses to show. A UTF-16 file is read as such
 * when it starts with its BOM (Windows PowerShell 5.1 writes `>` redirects that way). A leading
 * BOM is dropped.
 */
export function decodeCardText(bytes: Uint8Array): string | null {
  const encoding = bytes[0] === 0xff && bytes[1] === 0xfe ? "utf-16le" : bytes[0] === 0xfe && bytes[1] === 0xff ? "utf-16be" : "utf-8";
  let text: string;
  try {
    text = new TextDecoder(encoding, { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
  if (text.includes("\u0000")) return null;
  return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
}

/**
 * `text` as one fenced Markdown code block, so code goes through the same renderer (and the same
 * shiki colours) as a code block in chat. The fence is one backtick longer than the longest run of
 * backticks in the text, so nothing inside can close it early.
 */
export function fencedCode(text: string, lang?: string): string {
  let longest = 0;
  for (const run of text.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
  const fence = "`".repeat(Math.max(3, longest + 1));
  const body = text.endsWith("\n") ? text : `${text}\n`;
  return `${fence}${lang ?? ""}\n${body}${fence}\n`;
}
