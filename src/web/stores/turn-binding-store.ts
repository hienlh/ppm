/**
 * Which turn each live user message opened, as the server said on `turn_started` (or replayed in
 * `session_state.turnBindings` to a socket that joined late). Keyed by the browser's own id for
 * the message (`clientMessageId`, random per send), so a queued message never borrows the turn
 * that was running when it was sent, a steered one gets the running turn it joined, and a Codex
 * session renamed mid-turn still finds its binding.
 *
 * A message from history carries its `turnId` already; this only covers the stretch between a
 * send and the history reload that stamps it.
 */
import { create } from "zustand";

/** Bindings kept per page lifetime; old ones are only ever asked about by a Copy turn link or Bookmark. */
const MAX_BINDINGS = 500;

const uuidKey = (sessionId: string, sdkUuid: string) => `${sessionId}\n${sdkUuid}`;

function putBounded(map: Record<string, string>, key: string, value: string): Record<string, string> {
  if (map[key] === value) return map;
  const keys = Object.keys(map);
  const kept = keys.length >= MAX_BINDINGS
    ? Object.fromEntries(keys.slice(keys.length - MAX_BINDINGS + 1).map((k) => [k, map[k]!]))
    : map;
  return { ...kept, [key]: value };
}

interface TurnBindingState {
  bindings: Record<string, string>;
  /** Turn ids resolved by record uuid (`sessionId\nsdkUuid`), shared across user & assistant buttons. */
  uuidBindings: Record<string, string>;
  /** Record that the message the browser sent as `clientId` belongs to `turnId`. */
  bind: (clientId: string, turnId: string) => void;
  /** Record that the record `sdkUuid` in `sessionId` belongs to `turnId`. */
  bindUuid: (sessionId: string, sdkUuid: string, turnId: string) => void;
}

export const useTurnBindingStore = create<TurnBindingState>((set) => ({
  bindings: {},
  uuidBindings: {},
  bind: (clientId, turnId) => set((state) => {
    const bindings = putBounded(state.bindings, clientId, turnId);
    return bindings === state.bindings ? state : { bindings };
  }),
  bindUuid: (sessionId, sdkUuid, turnId) => set((state) => {
    const uuidBindings = putBounded(state.uuidBindings, uuidKey(sessionId, sdkUuid), turnId);
    return uuidBindings === state.uuidBindings ? state : { uuidBindings };
  }),
}));

/** The turn a live message was bound to, if the server has said. */
export function boundTurnId(clientId: string | undefined): string | undefined {
  return clientId ? useTurnBindingStore.getState().bindings[clientId] : undefined;
}

/** Hook form of {@link boundTurnId}: re-renders only when this message's binding arrives. */
export function useBoundTurnId(clientId: string | undefined): string | undefined {
  return useTurnBindingStore((state) => (clientId ? state.bindings[clientId] : undefined));
}

/** The turn a record uuid in `sessionId` was resolved to, if already known. */
export function boundUuidTurnId(sessionId: string | undefined, sdkUuid: string | undefined): string | undefined {
  return sessionId && sdkUuid ? useTurnBindingStore.getState().uuidBindings[uuidKey(sessionId, sdkUuid)] : undefined;
}

/** Hook form of {@link boundUuidTurnId}: re-renders only when this record's uuid binding arrives. */
export function useBoundUuidTurnId(sessionId: string | undefined, sdkUuid: string | undefined): string | undefined {
  return useTurnBindingStore((state) => (sessionId && sdkUuid ? state.uuidBindings[uuidKey(sessionId, sdkUuid)] : undefined));
}

/** Record every binding of a `session_state.turnBindings` list; anything malformed is skipped. */
export function bindAll(list: unknown): void {
  if (!Array.isArray(list)) return;
  const { bind } = useTurnBindingStore.getState();
  for (const item of list) {
    const b = item as { turnId?: unknown; clientMessageId?: unknown } | null;
    if (b && typeof b.turnId === "string" && typeof b.clientMessageId === "string") bind(b.clientMessageId, b.turnId);
  }
}
