/**
 * Which project, provider and title a chat id belongs to, found without knowing its project first.
 *
 * A card in the PPM Assistant's window names another project's chat by id alone (the Assistant has no
 * project of its own to look in), and while the call is still waiting the tool has answered nothing
 * that names the project. `GET /api/chat/sessions/status` lists the recent chats of every registered
 * project with exactly those three fields, so one request answers for every card on screen; it is
 * shared and kept for a few seconds so a transcript with many cards asks once.
 */
import { api } from "@/lib/api-client";

export interface KnownChat {
  sessionId: string;
  projectName: string;
  providerId: string;
  title: string | null;
}

/** How far back the server looks for a chat's last activity. A chat idle for longer is "not found". */
const SINCE_HOURS = 720;
const FRESH_MS = 10_000;

/** The chats a status body lists, by id; anything malformed is dropped. */
export function parseChatIndex(body: unknown): Map<string, KnownChat> {
  const out = new Map<string, KnownChat>();
  const rows = (body as { sessions?: unknown } | null)?.sessions;
  if (!Array.isArray(rows)) return out;
  for (const row of rows) {
    if (!row || typeof row !== "object") continue;
    const r = row as Record<string, unknown>;
    if (typeof r.sessionId !== "string" || !r.sessionId || typeof r.projectName !== "string" || !r.projectName) continue;
    out.set(r.sessionId, {
      sessionId: r.sessionId,
      projectName: r.projectName,
      providerId: typeof r.providerId === "string" && r.providerId ? r.providerId : "claude",
      title: typeof r.title === "string" && r.title.trim() ? r.title : null,
    });
  }
  return out;
}

let held: { at: number; byId: Map<string, KnownChat> } | null = null;
let inFlight: Promise<Map<string, KnownChat>> | null = null;

async function chatIndex(force: boolean): Promise<Map<string, KnownChat>> {
  if (!force && held && Date.now() - held.at < FRESH_MS) return held.byId;
  inFlight ??= api
    .get<unknown>(`/api/chat/sessions/status?sinceHours=${SINCE_HOURS}`)
    .then((body) => {
      held = { at: Date.now(), byId: parseChatIndex(body) };
      return held.byId;
    })
    .finally(() => { inFlight = null; });
  return inFlight;
}

/** The chat with this id, or null when no registered project lists it. Rejects when the lookup itself failed. */
export async function lookupChat(sessionId: string, opts: { force?: boolean } = {}): Promise<KnownChat | null> {
  const byId = await chatIndex(!!opts.force);
  if (byId.has(sessionId)) return byId.get(sessionId)!;
  // A chat made a moment ago is not in an index fetched before it: look once more before giving up.
  if (!opts.force && held && Date.now() - held.at > 1_000) return (await chatIndex(true)).get(sessionId) ?? null;
  return null;
}

/** Forgets what was fetched, so a test starts from nothing. */
export function resetChatLookupForTest(): void {
  held = null;
  inFlight = null;
}
