/**
 * Files between a Remote Desktop viewer and this machine. The Console Host service never moves
 * files: PPM does, with the signed-in user's own rights, through the same guarded fs code every
 * other upload and download uses.
 *
 * - Sending: a file lands in the user's Downloads folder under its own name, numbered when that
 *   name is taken ("report (1).pdf"), never overwriting anything.
 * - Fetching: the files the user copied on this machine (Explorer's Ctrl+C, the clipboard's file
 *   list) are listed, and each one is downloaded through `/api/fs/download/token`.
 * - Restarting the machine: `shutdown /r` with the user's rights, five seconds of warning.
 */
import { stat } from "node:fs/promises";
import { homedir } from "node:os";
import { extname, join } from "node:path";
import { getKnownFolders } from "../host-info/host-known-folders.ts";
import { defaultRunner, type Runner } from "../host-info/spawn-runner.ts";
import { uploadFile, type UploadResult } from "../fs-ops/fs-ops-upload.service.ts";

export interface CopiedFile { path: string; name: string; size: number; isDir: boolean }

/** The name a sent file is stored under: its last path segment, with nothing a path could use. */
export function safeFileName(raw: string): string | null {
  const last = raw.split(/[\\/]/).pop() ?? "";
  // Windows refuses these characters and control codes; a trailing dot or space is dropped by it.
  const cleaned = last.replace(/[<>:"|?*\u0000-\u001f]/g, "_").replace(/[. ]+$/, "").trim().slice(0, 200);
  if (!cleaned || cleaned === "." || cleaned === "..") return null;
  // Windows device names, with or without an extension: it also treats the superscript digits
  // ¹ ² ³ as port numbers, and CONIN$ / CONOUT$ open the console.
  if (/^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(\..*)?$/i.test(cleaned)) return `_${cleaned}`;
  return cleaned;
}

/** "name.ext" → "name (n).ext"; a leading-dot name keeps its dot. */
export function numberedName(name: string, n: number): string {
  if (n === 0) return name;
  const ext = name.startsWith(".") && name.indexOf(".", 1) < 0 ? "" : extname(name);
  return `${name.slice(0, name.length - ext.length)} (${n})${ext}`;
}

/**
 * The OS's own answer first (a redirected or localised Downloads), else `~/Downloads` when it
 * exists: a Linux home with no `user-dirs.dirs` has no answer to give but usually has the folder.
 */
export async function downloadsFolder(): Promise<string | null> {
  const warnings: string[] = [];
  const folders = await getKnownFolders(process.platform, homedir(), warnings);
  const known = folders.find((f) => f.key === "downloads")?.path;
  if (known) return known;
  const fallback = join(homedir(), "Downloads");
  try {
    return (await stat(fallback)).isDirectory() ? fallback : null;
  } catch {
    return null;
  }
}

const SEP = process.platform === "win32" ? "\\" : "/";

/**
 * Streams one sent file into Downloads. A taken name is found out before the body is read
 * (`uploadFile` refuses an existing target up front), so the stream is only consumed once.
 */
export async function saveToDownloads(
  rawName: string,
  body: ReadableStream<Uint8Array> | null,
  folder: () => Promise<string | null> = downloadsFolder,
): Promise<UploadResult> {
  const name = safeFileName(rawName);
  if (!name) throw Object.assign(new Error("A file name is required"), { status: 400, code: "EINVAL" });
  const dir = await folder();
  if (!dir) throw Object.assign(new Error("This machine has no Downloads folder PPM can find"), { status: 409, code: "ENOENT" });
  for (let n = 0; n < 1000; n++) {
    try {
      return await uploadFile(`${dir}${SEP}${numberedName(name, n)}`, body, false);
    } catch (e) {
      if ((e as { code?: string }).code !== "EEXIST") throw e;
    }
  }
  throw Object.assign(new Error("Too many files with that name in Downloads"), { status: 409, code: "EEXIST" });
}

/**
 * The clipboard's file list, read in the user's own session. Base64 on the way out, because
 * PowerShell writes its console in whatever code page is active and a Vietnamese file name would
 * not survive that.
 */
const READ_COPIED_FILES = [
  "$ErrorActionPreference='Stop'",
  "$l = Get-Clipboard -Format FileDropList",
  "$o = @(foreach ($f in $l) { $i = Get-Item -LiteralPath $f.FullName -ErrorAction SilentlyContinue; if ($i) { [pscustomobject]@{ path = $i.FullName; name = $i.Name; isDir = [bool]$i.PSIsContainer; size = $(if ($i.PSIsContainer) { 0 } else { $i.Length }) } } })",
  "[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $o -Compress)))",
].join("; ");

/** Parses what the script prints; anything malformed is dropped, never passed on. Exported for tests. */
export function parseCopiedFiles(stdout: string): CopiedFile[] {
  let list: unknown;
  try {
    list = JSON.parse(Buffer.from(stdout.trim(), "base64").toString("utf8"));
  } catch {
    return [];
  }
  const items = Array.isArray(list) ? list : list && typeof list === "object" ? [list] : [];
  const out: CopiedFile[] = [];
  for (const it of items as Array<Record<string, unknown>>) {
    if (typeof it?.path !== "string" || typeof it.name !== "string") continue;
    const size = typeof it.size === "number" && Number.isSafeInteger(it.size) && it.size >= 0 ? it.size : 0;
    out.push({ path: it.path, name: it.name, size, isDir: it.isDir === true });
  }
  return out.slice(0, 500);
}

export async function readCopiedFiles(run: Runner = defaultRunner, platform = process.platform): Promise<{ supported: boolean; files: CopiedFile[]; error?: string }> {
  if (platform !== "win32") return { supported: false, files: [] };
  const r = await run(["powershell.exe", "-NoProfile", "-NonInteractive", "-STA", "-Command", READ_COPIED_FILES], 10_000);
  if (r.code !== 0) return { supported: true, files: [], error: r.timedOut ? "reading the clipboard timed out" : "could not read the clipboard" };
  return { supported: true, files: parseCopiedFiles(r.stdout) };
}

/** Restarts this machine in five seconds, as the signed-in user could from the Start menu. */
export async function restartMachine(run: Runner = defaultRunner, platform = process.platform): Promise<{ ok: boolean; error?: string }> {
  if (platform !== "win32") return { ok: false, error: "restarting from PPM is only offered on Windows" };
  const r = await run(["shutdown.exe", "/r", "/t", "5", "/c", "Restarted from PPM Remote Desktop"], 10_000);
  return r.code === 0 ? { ok: true } : { ok: false, error: "Windows refused the restart" };
}
