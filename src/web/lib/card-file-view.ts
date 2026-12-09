/**
 * How a card file's tab (`card-file-tab.tsx`) shows one file on a report card, so nobody has to
 * download a file just to read it. Each mode is one of the editor's own viewers.
 *
 * Pictures, videos and PDFs keep the kind PPM sniffed from their bytes when it stored the copy.
 * Every other file is `other` and served as `application/octet-stream`. A workbook (`.xlsx`,
 * `.xlsm`) and a `.docx` are read by the server, as a project's are. Anything else is shown as
 * text when the name says it is text: Markdown rendered, a CSV as a table, code and any other text
 * in the read-only editor. HTML and SVG are shown as their source, never as a page, because a page
 * would run on PPM's origin. Nothing here trusts the name alone: text bytes must still decode as
 * UTF-8 with no NUL (`decodeCardText`), and the server refuses a workbook or document it cannot
 * read.
 *
 * Kept free of React and stores so it runs under `bun:test`.
 */
import type { CardFile } from "../../shared/card-files";

/** What the viewer draws: the media kinds as they are, text as Markdown or as code, or nothing. */
export type CardFileViewMode = "image" | "video" | "pdf" | "markdown" | "code" | "sheet" | "document" | "none";

export interface CardFileView {
  mode: CardFileViewMode;
  /** For `code`: the language to colour it as (a shiki id or alias); absent for plain text. */
  lang?: string;
  /**
   * Why a file gets no preview: text larger than {@link CARD_TEXT_PREVIEW_MAX_BYTES}, or a workbook
   * or document larger than {@link CARD_OFFICE_PREVIEW_MAX_BYTES}.
   */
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

/** The largest workbook or .docx the server reads for a preview (its `xlsx-sheet` and `docx-html` cap). */
export const CARD_OFFICE_PREVIEW_MAX_BYTES = 50 * 1024 * 1024;

/** Files the server reads for the editor's own viewers: `xlsx-preview.tsx`, `docx-preview.tsx`. */
const OFFICE_EXTENSIONS: Record<string, "sheet" | "document"> = { xlsx: "sheet", xlsm: "sheet", docx: "document" };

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

/**
 * `table[key]` only when the table itself holds it: a name like `a.constructor` must not reach
 * what every object inherits.
 */
function own<T>(table: Record<string, T>, key: string): T | undefined {
  return Object.hasOwn(table, key) ? table[key] : undefined;
}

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
  const named = own(CODE_NAMES, base) ?? (base.startsWith(".env.") ? "dotenv" : undefined);
  const office = own(OFFICE_EXTENSIONS, ext);
  if (office) return file.size > CARD_OFFICE_PREVIEW_MAX_BYTES ? { mode: "none", tooLarge: true } : { mode: office };
  let view: CardFileView;
  if (MARKDOWN_EXTENSIONS.has(ext)) view = { mode: "markdown" };
  else if (own(CODE_EXTENSIONS, ext) !== undefined) view = { mode: "code", ...(CODE_EXTENSIONS[ext] ? { lang: CODE_EXTENSIONS[ext] } : {}) };
  else if (named !== undefined) view = { mode: "code", ...(named ? { lang: named } : {}) };
  else return { mode: "none" };
  return file.size > CARD_TEXT_PREVIEW_MAX_BYTES ? { mode: "none", tooLarge: true } : view;
}

/** The word on the card's button that opens the view. */
export function cardFileOpenLabel(mode: CardFileViewMode): string {
  if (mode === "video") return "Play";
  if (mode === "markdown" || mode === "code" || mode === "sheet" || mode === "document") return "Read";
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
