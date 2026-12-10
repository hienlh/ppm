/**
 * Where the user last spoke to each chat from: a PPM browser tab (by its per-tab id) or a Telegram
 * chat. Written when the user's own words reach a chat — a message typed in the chat, an OK, a
 * choice or a reply on one of its cards, an Allow, Deny or answer on its approval or question card,
 * in PPM or on Telegram — and read by `open_for_user`, which opens a tab
 * only on that device, or sends a link to that Telegram chat.
 *
 * Only the user's words move it: a schedule, another chat's message or a wake turn leaves it as it
 * was. It is good for `USER_DEVICE_FRESH_MS` after it was written, so a manager that works for an
 * hour after the user left does not open a tab on a screen nobody is looking at. Memory only: a
 * restart forgets it, and the next thing the user says writes it again.
 */
import { USER_DEVICE_FRESH_MS } from "../../shared/open-for-user.ts";

export type UserDevice =
  | { kind: "browser"; clientId: string; at: number }
  | { kind: "telegram"; chatId: string; at: number };

const MAX_SESSIONS = 500;

/**
 * The device a card answer came from: the PPM tab, or the Telegram chat; null when it names neither
 * (an older PPM tab sends no id, and is then not a device `open_for_user` can reach).
 */
export function deviceOfActor(actor: { channel: "ppm" | "telegram"; clientId?: string; telegramChatId?: string }, at: number): UserDevice | null {
  if (actor.channel === "telegram") return actor.telegramChatId ? { kind: "telegram", chatId: actor.telegramChatId, at } : null;
  return actor.clientId ? { kind: "browser", clientId: actor.clientId, at } : null;
}

export function createUserDeviceRegistry(freshMs = USER_DEVICE_FRESH_MS) {
  const devices = new Map<string, UserDevice>();
  function note(sessionId: string, device: UserDevice): void {
    devices.delete(sessionId);
    devices.set(sessionId, device);
    // The oldest entries go first: a long-lived server must not keep every chat ever answered.
    while (devices.size > MAX_SESSIONS) devices.delete(devices.keys().next().value!);
  }
  function forget(sessionId: string): void {
    devices.delete(sessionId);
  }
  return {
    note,
    forget,
    /**
     * The user answered this chat's approval or question from a PPM tab: that tab when it sent its
     * id, otherwise no device (an older tab cannot be reached, and must not leave an earlier device
     * standing in for it).
     */
    answeredFromTab(sessionId: string, clientId: string | undefined, at: number): void {
      if (clientId) note(sessionId, { kind: "browser", clientId, at });
      else forget(sessionId);
    },
    /**
     * A chat socket sent the user's words or answered the chat's card. Only a person's tab counts:
     * a loopback socket a program opened (a script schedule's `ai.chat`, the `ppm` CLI) carries an
     * `origin` or is a non-viewer, and leaves the device as it was.
     */
    fromChatSocket(sessionId: string, socket: { clientId?: string; origin?: unknown; nonViewer?: boolean }, at: number): void {
      if (socket.origin || socket.nonViewer) return;
      if (socket.clientId) note(sessionId, { kind: "browser", clientId: socket.clientId, at });
      else forget(sessionId);
    },
    /** The device the user spoke from, while it is still recent; null otherwise. */
    current(sessionId: string, now: number): UserDevice | null {
      const device = devices.get(sessionId);
      if (!device) return null;
      return now - device.at <= freshMs ? device : null;
    },
    clear(): void {
      devices.clear();
    },
  };
}

export type UserDeviceRegistry = ReturnType<typeof createUserDeviceRegistry>;

export const userDevices = createUserDeviceRegistry();
