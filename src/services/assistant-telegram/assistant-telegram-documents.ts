/**
 * A file sent to the bot "as a file" (a PDF, a DOCX, anything), fetched and saved where a chat can
 * read it — PPM's uploads folder, where the composer's attachments and Telegram voice messages go —
 * the way a photo is fetched in `assistant-telegram-photos.ts`.
 *
 * In order, and nothing is written until every check passed: the size Telegram declares (over
 * 20 MB is refused before any download), the size `getFile` reports, the download itself (which
 * stops counting at the cap whatever the server says), then the bytes are sniffed for what the file
 * really is (`telegram-document-kind.ts`), and the copy is written under a name the server makes up,
 * never over an existing file. Nothing here opens or runs the file.
 */
import { existsSync, lstatSync, unlinkSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { ensureUploadsDir, getUploadsDir } from "../chat-upload-storage.service.ts";
import type { TelegramBotClient } from "../telegram/telegram-bot-client.ts";
import type { TelegramDocument } from "../telegram/telegram-types.ts";
import type { SentFile } from "../../shared/sent-file-message.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { DOCUMENT_SIZE_TEXT, MAX_DOCUMENT_BYTES, displayFileName, documentRefusal, sniffFileKind, storedFileName } from "./telegram-document-kind.ts";

export type DocumentResult = { ok: true; file: SentFile } | { ok: false; reason: string };

/** `<8 hex>-tg-<clean name>`: the only names {@link isStoredTelegramFilePath} accepts. */
const STORED_NAME_RE = /^[0-9a-f]{8}-tg-[\p{L}\p{N}_-][\p{L}\p{N}._-]*$/u;

export async function fetchDocument(client: TelegramBotClient, doc: TelegramDocument, dir: string = ensureUploadsDir()): Promise<DocumentResult> {
  const name = displayFileName(doc.file_name);
  const refusal = documentRefusal(name, doc.file_size);
  if (refusal) return { ok: false, reason: refusal };
  if (!doc.file_id) return { ok: false, reason: `Telegram did not hand over “${name}”.` };
  const file = await client.getFile(doc.file_id);
  if (!file.ok) {
    // Telegram's own answer for a file over its bot limit.
    if (/too big/i.test(file.description)) return { ok: false, reason: documentRefusal(name, MAX_DOCUMENT_BYTES + 1)! };
    return { ok: false, reason: `Telegram did not hand over “${name}”.` };
  }
  if (!file.result.file_path) return { ok: false, reason: `Telegram did not hand over “${name}”.` };
  const declared = documentRefusal(name, file.result.file_size);
  if (declared) return { ok: false, reason: declared };
  const bytes = await client.downloadFile(file.result.file_path, MAX_DOCUMENT_BYTES);
  if (!bytes.ok) {
    return { ok: false, reason: bytes.description === "file too large"
      ? documentRefusal(name, MAX_DOCUMENT_BYTES + 1)!
      : `“${name}” could not be downloaded from Telegram.` };
  }
  const kind = sniffFileKind(bytes.result);
  const stored = `${crypto.randomUUID().slice(0, 8)}-tg-${storedFileName(doc.file_name, kind)}`;
  const path = join(dir, stored);
  // The name has no separator, but the folder and the name are checked anyway: the copy goes
  // nowhere else, under no name the rest of PPM would refuse to recognise as one of these.
  if (resolve(dirname(path)) !== resolve(dir) || !STORED_NAME_RE.test(stored)) return { ok: false, reason: `“${name}” could not be saved in PPM.` };
  try {
    // `wx`: never over an existing file.
    writeFileSync(path, bytes.result, { flag: "wx" });
  } catch {
    return { ok: false, reason: `“${name}” could not be saved in PPM.` };
  }
  markFromInternet(path);
  return { ok: true, file: { path, name, label: kind.label, bytes: bytes.result.byteLength } };
}

/**
 * On Windows, the Mark of the Web a browser puts on a download (`Zone.Identifier`, zone 3): Office
 * then opens the file in Protected View with macros blocked, and SmartScreen asks before anything
 * runs, should someone double-click the copy. Best effort; the saved name already never runs.
 */
function markFromInternet(path: string): void {
  if (process.platform !== "win32") return;
  try {
    writeFileSync(`${path}:Zone.Identifier`, "[ZoneTransfer]\r\nZoneId=3\r\n");
  } catch { /* a file system without alternate streams (FAT, a network share) */ }
}

/** What the bot says once a file is saved. */
export const receivedFileHtml = (name: string): string => `📎 Received file <b>${escapeTelegramHtml(name)}</b>.`;

/**
 * The documents of one message or album, fetched and saved in order. The user is told about each
 * one — received, or why not — through `say` (HTML); a network error is one more refusal, never a throw.
 */
export async function takeDocuments(
  client: TelegramBotClient, messages: readonly { document?: TelegramDocument }[], say: (html: string) => void, dir?: string,
): Promise<SentFile[]> {
  const files: SentFile[] = [];
  for (const m of messages) {
    if (!m.document) continue;
    let result: DocumentResult;
    try {
      result = await fetchDocument(client, m.document, dir);
    } catch {
      result = { ok: false, reason: `“${displayFileName(m.document.file_name)}” could not be downloaded from Telegram.` };
    }
    if (result.ok) {
      files.push(result.file);
      say(receivedFileHtml(result.file.name));
    } else {
      say(`⚠️ ${escapeTelegramHtml(result.reason)}`);
    }
  }
  return files;
}

/**
 * Whether a path names a file this bridge saved: directly in PPM's uploads folder, under a name
 * {@link fetchDocument} makes, and still there. What a card reply or a forward may name as the
 * user's file; anything else — another folder, another upload, a path a body made up — is refused.
 */
export function isStoredTelegramFilePath(path: unknown): path is string {
  if (typeof path !== "string" || !path) return false;
  const full = resolve(path);
  if (resolve(dirname(full)) !== resolve(getUploadsDir())) return false;
  if (!STORED_NAME_RE.test(basename(full))) return false;
  try {
    // `lstat`: a link put in a saved file's place is not that file.
    return existsSync(full) && lstatSync(full).isFile();
  } catch {
    return false;
  }
}

/**
 * Removes saved files nothing will refer to: a message or reply that was not sent, a backlog
 * message skipped. A file a sent message names is kept, as every chat attachment is.
 */
export function discardStoredFiles(files: readonly Pick<SentFile, "path">[] | undefined): void {
  if (!files?.length) return;
  for (const f of files) {
    if (!isStoredTelegramFilePath(f.path)) continue;
    try { unlinkSync(f.path); } catch { /* already gone */ }
  }
}

export { DOCUMENT_SIZE_TEXT, MAX_DOCUMENT_BYTES };
