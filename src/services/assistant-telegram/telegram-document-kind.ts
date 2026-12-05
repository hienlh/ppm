/**
 * What a file sent to the bot really is, and the name it is saved under. Pure: no disk, no network.
 *
 * Neither the name's extension nor the MIME type Telegram passes on is trusted — both come from the
 * sender's phone. The bytes decide the label the chat is told and the extension the saved copy
 * gets: a "contract.pdf" that is really a Windows program is saved as `contract.pdf.bin` and called
 * a program, so nothing that opens files by extension (a double-click in a file manager, a preview)
 * runs or misreads it.
 */

/** The most a bot may download (`getFile` refuses anything larger). */
export const MAX_DOCUMENT_BYTES = 20 * 1024 * 1024;
export const DOCUMENT_SIZE_TEXT = "20 MB";

export interface FileKind {
  /** What the chat is told it is. */
  label: string;
  /** Extensions a file of this kind may keep; the first is used when its own does not fit. */
  exts: readonly string[];
  /** Saved with `.bin` after its own extension, so nothing that opens files by name runs it. */
  quarantine?: boolean;
}

const ascii = (s: string): number[] => [...s].map((c) => c.charCodeAt(0));
function startsWith(bytes: Uint8Array, signature: readonly number[], at = 0): boolean {
  if (bytes.length < at + signature.length) return false;
  return signature.every((b, i) => bytes[at + i] === b);
}
function contains(bytes: Uint8Array, text: string): boolean {
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).includes(text, 0, "latin1");
}

const PDF: FileKind = { label: "PDF document", exts: ["pdf"] };
// Only the macro-free Office extensions: a file saved as `.docm`/`.xlsm` would run its macros.
const DOCX: FileKind = { label: "Word document", exts: ["docx"] };
const XLSX: FileKind = { label: "Excel workbook", exts: ["xlsx"] };
const PPTX: FileKind = { label: "PowerPoint presentation", exts: ["pptx"] };
const ODF: FileKind = { label: "OpenDocument file", exts: ["odt", "ods", "odp", "odg"] };
const EPUB: FileKind = { label: "EPUB book", exts: ["epub"] };
const ZIP: FileKind = { label: "ZIP archive", exts: ["zip"] };
const OLE: FileKind = { label: "Microsoft Office document (older format)", exts: ["doc", "xls", "ppt", "msg", "vsd"] };
const RTF: FileKind = { label: "RTF document", exts: ["rtf"] };
const PNG: FileKind = { label: "PNG image", exts: ["png"] };
const JPEG: FileKind = { label: "JPEG image", exts: ["jpg", "jpeg"] };
const GIF: FileKind = { label: "GIF image", exts: ["gif"] };
const WEBP: FileKind = { label: "WebP image", exts: ["webp"] };
const GZIP: FileKind = { label: "gzip archive", exts: ["gz", "tgz"] };
const SEVEN_Z: FileKind = { label: "7-Zip archive", exts: ["7z"] };
const RAR: FileKind = { label: "RAR archive", exts: ["rar"] };
const SQLITE: FileKind = { label: "SQLite database", exts: ["db", "sqlite", "sqlite3"] };
/**
 * Kept as data, never under a name that would run it: `.bin` goes after its own extension. A program
 * for some operating system, and an Office file carrying macros (whatever extension it was given).
 */
export const PROGRAM: FileKind = { label: "program (not run)", exts: ["bin"], quarantine: true };
export const MACRO_OFFICE: FileKind = { label: "Office document with macros (not run)", exts: ["bin"], quarantine: true };
export const TEXT: FileKind = { label: "text file", exts: ["txt"] };
export const UNKNOWN: FileKind = { label: "file of unknown type", exts: ["bin"], quarantine: true };

/** Kinds whose label the chat may be told; anything else claiming to be a label is refused. */
export const FILE_KIND_LABELS: ReadonlySet<string> = new Set(
  [PDF, DOCX, XLSX, PPTX, ODF, EPUB, ZIP, OLE, RTF, PNG, JPEG, GIF, WEBP, GZIP, SEVEN_Z, RAR, SQLITE, PROGRAM, MACRO_OFFICE, TEXT, UNKNOWN].map((k) => k.label),
);

/**
 * The only extensions a text file keeps: formats that open in an editor or a viewer and run
 * nothing. Any other (a script, a web page, a shortcut, a disk image) gets `.txt` after it. An
 * allow-list rather than a list of dangerous extensions, because that list is never complete.
 */
const SAFE_TEXT_EXTS = new Set([
  "txt", "text", "md", "markdown", "rst", "adoc", "org", "tex", "csv", "tsv", "json", "jsonl", "ndjson", "log", "yaml", "yml",
  "toml", "ini", "cfg", "conf", "env", "properties", "sql", "diff", "patch", "srt", "vtt", "ts", "tsx", "go", "rs", "java",
  "kt", "c", "h", "cpp", "hpp", "cc", "cs", "swift", "dart", "scala", "proto", "graphql", "gql", "css", "scss", "less",
]);

/** Valid UTF-8 with no NUL and few other control characters: a file a person can read as text. */
function looksLikeText(bytes: Uint8Array): boolean {
  if (!bytes.length) return true;
  const sample = bytes.subarray(0, 64 * 1024);
  let control = 0;
  for (const b of sample) {
    if (b === 0) return false;
    if (b < 0x20 && b !== 0x09 && b !== 0x0a && b !== 0x0d && b !== 0x0c && b !== 0x1b) control++;
  }
  if (control > sample.length / 100) return false;
  try {
    // A sample cut mid-character is fine: only the end may be incomplete, and `stream` allows that.
    new TextDecoder("utf-8", { fatal: true }).decode(sample, { stream: sample.length < bytes.length });
    return true;
  } catch {
    return false;
  }
}

/** What the bytes are; the name and the sender's MIME type are never asked. */
export function sniffFileKind(bytes: Uint8Array): FileKind {
  if (startsWith(bytes, ascii("%PDF-"))) return PDF;
  if (startsWith(bytes, [0x50, 0x4b, 0x03, 0x04]) || startsWith(bytes, [0x50, 0x4b, 0x05, 0x06])) {
    // A ZIP's entry names are in it as plain text: Office and OpenDocument files say which they are.
    // Macros live in `vbaProject.bin`, whatever extension the file was given.
    if (contains(bytes, "vbaProject.bin")) return MACRO_OFFICE;
    if (contains(bytes, "word/document.xml")) return DOCX;
    if (contains(bytes, "xl/workbook.xml")) return XLSX;
    if (contains(bytes, "ppt/presentation.xml")) return PPTX;
    if (contains(bytes, "application/epub+zip")) return EPUB;
    if (contains(bytes, "application/vnd.oasis.opendocument.")) return ODF;
    return ZIP;
  }
  if (startsWith(bytes, [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1])) return OLE;
  if (startsWith(bytes, ascii("{\\rtf"))) return RTF;
  if (startsWith(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return PNG;
  if (startsWith(bytes, [0xff, 0xd8, 0xff])) return JPEG;
  if (startsWith(bytes, ascii("GIF87a")) || startsWith(bytes, ascii("GIF89a"))) return GIF;
  if (startsWith(bytes, ascii("RIFF")) && startsWith(bytes, ascii("WEBP"), 8)) return WEBP;
  if (startsWith(bytes, [0x1f, 0x8b])) return GZIP;
  if (startsWith(bytes, [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c])) return SEVEN_Z;
  if (startsWith(bytes, ascii("Rar!\x1a\x07"))) return RAR;
  if (startsWith(bytes, ascii("SQLite format 3\0"))) return SQLITE;
  // Windows (MZ), Linux (ELF), macOS (Mach-O, both byte orders, and fat binaries), Java classes, WebAssembly.
  if (startsWith(bytes, ascii("MZ")) || startsWith(bytes, [0x7f, 0x45, 0x4c, 0x46])
    || [[0xfe, 0xed, 0xfa, 0xce], [0xfe, 0xed, 0xfa, 0xcf], [0xce, 0xfa, 0xed, 0xfe], [0xcf, 0xfa, 0xed, 0xfe], [0xca, 0xfe, 0xba, 0xbe]].some((s) => startsWith(bytes, s))
    || startsWith(bytes, [0x00, 0x61, 0x73, 0x6d])) return PROGRAM;
  if (looksLikeText(bytes)) return TEXT;
  return UNKNOWN;
}

/** Control characters, bidi overrides and the characters a marker or a quote is built from. */
const UNSAFE_DISPLAY = /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff"[\]<>`\\]/g;

/**
 * The name as the chat and the bot say it: the last path segment of what Telegram sent, with
 * nothing that could break a line, a marker or a quote, at most 120 characters.
 */
export function displayFileName(raw: string | undefined): string {
  const last = (raw ?? "").normalize("NFC").split(/[/\\]/).pop() ?? "";
  const clean = last.replace(UNSAFE_DISPLAY, " ").replace(/\s+/g, " ").trim();
  if (!clean || /^\.+$/.test(clean)) return "file";
  return clean.length > 120 ? `${clean.slice(0, 117)}…` : clean;
}

/**
 * At most this many UTF-8 bytes of the name's own part: a file name may be 255 bytes on Linux and
 * macOS, and 80 Chinese characters are already 240 of them; the prefix and extension need the rest.
 */
const MAX_STEM_BYTES = 150;
const MAX_EXT_CHARS = 16;

function cutToBytes(text: string, max: number): string {
  let out = "";
  for (const ch of text) {
    if (Buffer.byteLength(out + ch, "utf8") > max) break;
    out += ch;
  }
  return out;
}

/** Letters and digits only, lower case, with no combining mark lower-casing may add ("İ" → "i̇"). */
const cleanExt = (ext: string): string => ext.toLowerCase().normalize("NFC").replace(/[^\p{L}\p{N}]/gu, "").slice(0, MAX_EXT_CHARS);

/**
 * The name the file is saved under, inside PPM's uploads folder: letters, digits, `.`, `_` and `-`
 * only (no separator, so it cannot leave the folder; no leading dot, so it is never hidden), and an
 * extension decided by the bytes ({@link sniffFileKind}), never one that runs when opened.
 */
export function storedFileName(raw: string | undefined, kind: FileKind): string {
  const base = displayFileName(raw);
  const safe = base.replace(/[^\p{L}\p{N}._-]+/gu, "_").replace(/_+/g, "_").replace(/^[._]+/, "").replace(/[._]+$/, "");
  const dot = safe.lastIndexOf(".");
  const ext = dot > 0 ? cleanExt(safe.slice(dot + 1)) : "";
  const stem = cutToBytes(dot > 0 ? safe.slice(0, dot) : safe, MAX_STEM_BYTES).replace(/[._]+$/, "") || "file";
  let tail: string;
  if (kind === TEXT) {
    // Readable as text, never run: `.txt` goes after any extension that is not plainly text.
    tail = !ext ? "txt" : SAFE_TEXT_EXTS.has(ext) ? ext : `${ext}.txt`;
  } else if (kind.quarantine) {
    tail = ext && ext !== "bin" ? `${ext}.bin` : "bin";
  } else {
    tail = kind.exts.includes(ext) ? ext : kind.exts[0]!;
  }
  return `${stem}.${tail}`;
}

/** Why a document is refused before anything is downloaded, or null. `fileSize` is what Telegram declares. */
export function documentRefusal(name: string, fileSize: number | undefined): string | null {
  if (fileSize !== undefined && fileSize > MAX_DOCUMENT_BYTES) {
    return `“${name}” was not received: it is larger than ${DOCUMENT_SIZE_TEXT}, the most a Telegram bot can download. Put it in the project folder and tell me where.`;
  }
  return null;
}
