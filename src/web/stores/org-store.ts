/**
 * The agent org chart as the browser holds it (`GET /api/org`), shared by the rail's button, the
 * drawer's tile, the chart itself and the agent marks in chat lists and tabs, so one read feeds
 * all of them. It reads once when the first of them mounts and again on every `org:changed`
 * (any write, from this device, another one, the CLI or an AI) and on `assistant:managers_changed`
 * (a manager chat was set or unset, which moves a node). There is no polling.
 *
 * The map of agents is derived once per read rather than per row.
 */
import { useEffect } from "react";
import { create } from "zustand";
import { api } from "@/lib/api-client";
import { indexAgents, type OrgAgentMark } from "@/lib/org/org-agent-index";
import { MANAGERS_CHANGED_EVENT } from "../../shared/assistant-managers";
import { ORG_CHANGED_EVENT, type OrgView } from "../../shared/org";

interface OrgState {
  view: OrgView | null;
  /** Agents by session id, empty while the feature is off. */
  agents: Map<string, OrgAgentMark>;
  /** Chats of the chart that wait on the user. */
  needs: number;
  loaded: boolean;
  /** Set when the last read failed and nothing was ever read. */
  error: string | null;
  refetch: () => Promise<void>;
}

/** Managers, agents and listed chats that wait on the user, over every project. */
export function countNeeds(view: OrgView): number {
  let n = 0;
  for (const p of view.projects) {
    if (p.manager?.state === "needs") n += 1;
    for (const m of p.members) if (m.archivedAt === null && m.state === "needs" && m.sessionId !== p.manager?.sessionId) n += 1;
    for (const c of p.children) if (c.state === "needs") n += 1;
  }
  return n;
}

/**
 * A response read as the chart: anything without a projects list (an older server, a proxy's
 * page) is a chart that is off, so it is drawn as empty instead of failing every reader and
 * being read again each time one mounts.
 */
export function normalizeOrgView(raw: unknown): OrgView {
  const value = raw as Partial<OrgView> | null | undefined;
  if (!value || typeof value !== "object" || !Array.isArray(value.projects)) {
    return { enabled: false, assistant: { sessionId: null }, projects: [] };
  }
  return value as OrgView;
}

/** What a read changes in the state: the view and everything derived from it. Pure. */
export function reduceOrgView(raw: OrgView): Pick<OrgState, "view" | "agents" | "needs" | "loaded" | "error"> {
  const view = normalizeOrgView(raw);
  return { view, agents: indexAgents(view), needs: countNeeds(view), loaded: true, error: null };
}

let inFlight: Promise<void> | null = null;
/** When the last read landed. While anything shows the chart, events keep it current. */
let lastReadAt = 0;
/** A view read this recently is reused when a reader mounts again, as the session list does. */
export const ORG_REUSE_MS = 15_000;
/** A change arrived while a read was out: that read may predate it, so read again when it lands. */
let dirty = false;

export const useOrgStore = create<OrgState>((set, get) => ({
  view: null,
  agents: new Map(),
  needs: 0,
  loaded: false,
  error: null,
  refetch: () => {
    // Several events in a burst (a write and its broadcast) share one read, then one more after it.
    if (inFlight) { dirty = true; return inFlight; }
    inFlight = api.get<OrgView>("/api/org")
      .then((view) => { lastReadAt = Date.now(); set(reduceOrgView(view)); })
      .catch((e) => { if (!get().loaded) set({ error: e instanceof Error ? e.message : "Could not read the team" }); })
      .finally(() => {
        inFlight = null;
        if (dirty) { dirty = false; void get().refetch(); }
      });
    return inFlight;
  },
}));

/** Live figures (state, task, titles) change without any org write; re-read at most this often. */
export const ORG_LIVE_THROTTLE_MS = 2000;

/** How long to wait before the next live re-read: zero once the window since the last one has passed. */
export function nextLiveDelay(now: number, last: number, throttle = ORG_LIVE_THROTTLE_MS): number {
  return Math.min(throttle, Math.max(0, throttle - (now - last)));
}

let users = 0;
let stop: (() => void) | null = null;
let liveTimer: ReturnType<typeof setTimeout> | null = null;
let lastLive = 0;

/**
 * A chat's turn started or ended, or an approval card appeared or cleared: the chart's dots, waiting
 * counts, current tasks and titles are read live, so read them again — trailing, at most once per
 * {@link ORG_LIVE_THROTTLE_MS}, and only while something shows the chart and the feature is on.
 */
export function refreshOrgLive(): void {
  if (users === 0 || useOrgStore.getState().view?.enabled !== true || liveTimer) return;
  liveTimer = setTimeout(() => {
    liveTimer = null;
    lastLive = Date.now();
    if (users > 0) void useOrgStore.getState().refetch();
  }, nextLiveDelay(Date.now(), lastLive));
}

function startFeed(): () => void {
  const { refetch, loaded } = useOrgStore.getState();
  // Remounting a list of agent marks right after a read must not read again; an older view, or
  // none, is read now. Events cover every change while the feed is up.
  if (!loaded || Date.now() - lastReadAt > ORG_REUSE_MS) void refetch();
  const onChanged = () => { void refetch(); };
  window.addEventListener(ORG_CHANGED_EVENT, onChanged);
  window.addEventListener(MANAGERS_CHANGED_EVENT, onChanged);
  return () => {
    window.removeEventListener(ORG_CHANGED_EVENT, onChanged);
    window.removeEventListener(MANAGERS_CHANGED_EVENT, onChanged);
  };
}

/** Keeps the store current while anything that shows the chart is mounted. */
export function useOrgFeed(): void {
  useEffect(() => {
    if (users++ === 0) stop = startFeed();
    return () => {
      if (--users === 0) {
        stop?.();
        stop = null;
        if (liveTimer) { clearTimeout(liveTimer); liveTimer = null; }
      }
    };
  }, []);
}

/** After a `/ws/global` reconnect: a change announced while the socket was down never arrived. */
export function resyncOrg(): void {
  if (users > 0) void useOrgStore.getState().refetch();
}

/** Whether the chart is on; false until the first read answers, so nothing flashes in and out. */
export function useOrgEnabled(): boolean {
  useOrgFeed();
  return useOrgStore((s) => s.view?.enabled === true);
}

/** The agent mark for a chat (callers decide what to do with a manager's or an archived one), or null. */
export function useOrgAgent(sessionId: string | null | undefined): OrgAgentMark | null {
  useOrgFeed();
  return useOrgStore((s) => (sessionId ? s.agents.get(sessionId) ?? null : null));
}

/** How many chats of the chart wait on the user, for the rail and drawer badges. */
export function useOrgNeeds(): number {
  useOrgFeed();
  return useOrgStore((s) => s.needs);
}
