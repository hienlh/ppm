/**
 * Moving files between the person's device and this machine, done by PPM with the signed-in
 * user's rights (the service never touches files). The same two actions serve both paths: the
 * framed service page asks for them by `postMessage`, the relay viewer by callback.
 */
import { toast } from "sonner";
import { getAuthToken } from "@/lib/api-client";
import {
  CONSOLE_HOST_FILE_DROP_MESSAGE,
  CONSOLE_HOST_FILE_PULL_MESSAGE,
} from "../../../shared/console-host";

export type FrameFileRequest = { kind: "drop"; files: File[] } | { kind: "pull" };

/**
 * A file request counts only from the frame PPM made, at the service's origin: any other window
 * could post a look-alike and make PPM write into Downloads.
 */
export function parseFrameFileMessage(
  ev: { origin: string; source: unknown; data: unknown },
  expectedOrigin: string,
  frameWindow: unknown,
): FrameFileRequest | null {
  if (ev.origin !== expectedOrigin || !frameWindow || ev.source !== frameWindow) return null;
  const d = ev.data as { type?: unknown; files?: unknown } | null;
  if (!d || typeof d !== "object") return null;
  if (d.type === CONSOLE_HOST_FILE_PULL_MESSAGE) return { kind: "pull" };
  if (d.type !== CONSOLE_HOST_FILE_DROP_MESSAGE || !Array.isArray(d.files)) return null;
  const files = d.files.filter((f): f is File => typeof File !== "undefined" && f instanceof File);
  return files.length ? { kind: "drop", files } : null;
}

export interface FileNote { text: string; tone: "info" | "error" }

/**
 * Streams each file to `PUT /api/console-host/files` and says where each one landed: through
 * `report` (PPM's strip above the viewer) when given, since toasts are hidden while the service's
 * page is framed on screen, otherwise as toasts.
 */
export async function sendFilesToMachine(files: File[], report?: (note: FileNote) => void): Promise<number> {
  let saved = 0;
  const say = {
    loading: (text: string) => (report ? (report({ text, tone: "info" }), undefined) : toast.loading(text)),
    success: (id: string | number | undefined, text: string, description: string) =>
      report ? report({ text: `${text}: ${description}`, tone: "info" }) : toast.success(text, { id, description }),
    error: (id: string | number | undefined, text: string, description: string) =>
      report ? report({ text: `${text}: ${description}`, tone: "error" }) : toast.error(text, { id, description }),
  };
  for (const file of files) {
    const id = say.loading(`Sending ${file.name}…`);
    try {
      const token = getAuthToken();
      const res = await fetch(`/api/console-host/files?name=${encodeURIComponent(file.name)}`, {
        method: "PUT",
        headers: token ? { Authorization: `Bearer ${token}` } : {},
        body: file,
      });
      const json = (await res.json().catch(() => null)) as { ok?: boolean; data?: { path: string }; error?: string } | null;
      if (!res.ok || !json?.ok || !json.data) throw new Error(json?.error ?? `HTTP ${res.status}`);
      const where = json.data.path;
      say.success(id, "Saved in Downloads", where);
      saved++;
    } catch (e) {
      say.error(id, `Could not send ${file.name}`, e instanceof Error ? e.message : String(e));
    }
  }
  return saved;
}
