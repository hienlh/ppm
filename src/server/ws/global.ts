import { isMinimalMode } from "../../services/runtime-mode.ts";
import { VERSION } from "../../version.ts";
/**
 * Global event bus WebSocket (`/ws/global`).
 *
 * One connection per browser client, independent of which tabs are open. It owns
 * two things that must not depend on a chat tab being mounted:
 *
 *  1. **Project file watching.** The watcher used to be started by the chat WS, so
 *     it only ran while a chat tab happened to be mounted. Tabs mount lazily now,
 *     so a workspace whose visible tabs are an editor and a terminal would get no
 *     file watching at all — silently breaking editor live-reload, docx/pdf
 *     preview reload, and file-tree invalidation.
 *  2. **Cross-cutting broadcasts** (`file:changed`, `files:index-changed`, `session:unread_changed`,
 *     `session:phase_changed`, `jira:*`, `design:*`). These are app-wide, not session-scoped,
 *     so they belong on an app-wide channel.
 *
 * Events go to global clients only — never also to chat clients — so a client
 * holding both connections cannot receive the same event twice (which would, for
 * example, make an editor re-fetch its file twice per change).
 */
import { startWatching, stopWatching, onFileChange } from "../../services/file-watcher.service.ts";
import { onIndexRebuilt, warmIndex } from "../../services/file-list-index.service.ts";
import { configService } from "../../services/config.service.ts";
import { onDesignEvent } from "../../services/design/design-events.ts";
import { onGitEvent } from "../../services/git-changes/git-events.ts";
import { onSessionFileChanges } from "../../services/session-file-baselines/session-file-changes.service.ts";
import { SESSION_FILE_CHANGES_PUSH } from "../../shared/session-file-changes.ts";
import { subscribeLogs, unsubscribeLogs } from "../../services/logs/log-live.ts";
import { tokenStillValid } from "../../services/agent-transcript/agent-transcript-hub-registry.ts";
import { presenceTracker } from "../../services/presence-tracker.ts";
import { onIssuesChanged } from "../../services/logs/log-issues.ts";
import { LOGS_ISSUES_CHANGED, LOGS_SUBSCRIBE, LOGS_UNSUBSCRIBE } from "../../shared/logs-api.ts";
import { projectNameForPath } from "../../services/project-name-for-path.ts";
import {
  handleAgentActivitySubscribe, handleAgentActivityUnsubscribe,
  handleAgentTranscriptClientClosed, handleAgentTranscriptPing,
  handleAgentTranscriptSubscribe, handleAgentTranscriptUnsubscribe,
} from "../../services/agent-transcript/agent-transcript-hub.ts";
import { CHAT_CLIENT_ID_PARAM, chatClientIdFrom } from "../../shared/chat-client-id.ts";
import { parseUserOpenResult, USER_OPEN_RESULT_EVENT } from "../../shared/open-for-user.ts";
import { userOpenBroker } from "../../services/open-for-user/open-for-user-broker.ts";
import type {
  AgentActivitySubscribeMsg, AgentActivityUnsubscribeMsg,
  AgentTranscriptSubscribeMsg, AgentTranscriptUnsubscribeMsg,
} from "../../shared/agent-transcript-protocol.ts";

type GlobalWsSocket = {
  /**
   * Auth token snapshotted at upgrade (`server/index.ts`) — re-checked on every agent-transcript push.
   * `clientId`: the browser tab, the same per-tab id its chat sockets carry (`chat-client-id.ts`), so
   * a manager's `open_for_user` reaches the tab the user answered from. A routing hint, never a credential.
   */
  data: { type: string; token?: string | null; clientId?: string };
  send: (data: string) => number;
};

/** What a `/ws/global` socket carries, read from its upgrade URL: the one place every server reads it. */
export function globalSocketData(url: URL, token: string | null): { type: "global"; token: string | null; clientId?: string } {
  const clientId = chatClientIdFrom(url.searchParams.get(CHAT_CLIENT_ID_PARAM));
  return { type: "global", token, ...(clientId ? { clientId } : {}) };
}

/**
 * Sends to one socket of the browser tab with this id (the last one it opened); how many it went
 * to. Used for requests meant for the device the user is at, never for broadcasts. A socket whose
 * token has since been rotated gets nothing: the request names a chat or a file of the user's.
 */
export function sendToGlobalClient(clientId: string, event: object): number {
  const json = JSON.stringify(event);
  const sockets = [...clients].filter((ws) => ws.data.clientId === clientId && tokenStillValid(ws)).reverse();
  for (const ws of sockets) {
    try {
      ws.send(json);
      return 1;
    } catch { /* going away; try an older socket of the same tab */ }
  }
  return 0;
}

const clients = new Set<GlobalWsSocket>();
/** Project each client currently watches, so we can release its ref on switch/close. */
const watchedProject = new Map<GlobalWsSocket, string>();

/** Broadcast an app-wide event to every connected global client. */
export function broadcastGlobalEvent(event: unknown): void {
  const json = JSON.stringify(event);
  for (const ws of clients) {
    try { ws.send(json); } catch { /* client is going away; close() will clean up */ }
  }
}

/** Release this client's watch ref, if it holds one. */
function releaseWatch(ws: GlobalWsSocket): void {
  const previous = watchedProject.get(ws);
  if (previous === undefined) return;
  watchedProject.delete(ws);
  stopWatching(previous);
}

/**
 * Point a client's file watching at `projectName`.
 * The path is resolved server-side from config rather than taken from the client,
 * so a client cannot ask the server to watch an arbitrary directory.
 */
function setWatch(ws: GlobalWsSocket, projectName: string): void {
  if (watchedProject.get(ws) === projectName) return;
  releaseWatch(ws);
  if (!projectName) return;

  const project = configService.get("projects").find((p) => p.name === projectName);
  if (!project) return;

  void startWatching(projectName, project.path);
  // A client opened this project: have its file list ready before the palette or the chat's
  // @-picker asks for it. Minimal mode too, which keeps the composer.
  warmIndex(project.path);
  watchedProject.set(ws, projectName);
}

// File changes are app-wide: relay them to every global client.
onFileChange((projectName, path) => {
  broadcastGlobalEvent({ type: "file:changed", projectName, path });
});

// A project's file index was rebuilt behind a stale one and now lists other paths. Clients do
// not refetch the index on every `file:changed` (on a large project that is a 22 MB download
// per change); this is what tells them the list they hold is out of date.
onIndexRebuilt((projectPath, changed) => {
  if (!changed) return;
  const projectName = projectNameForPath(projectPath);
  if (projectName) broadcastGlobalEvent({ type: "files:index-changed", projectName });
});

// Design history/comment changes: `.design/` is not watched, so these are the only signal.
// Services know the project path; browsers address projects by name, and a path no
// registered project owns is dropped rather than broadcast.
onGitEvent((event) => broadcastGlobalEvent(event));

// The agent changed files of a session whose changes are open somewhere: just those rows, so the
// changes bar, the turn pills and an open Review tab follow along without asking for the list.
onSessionFileChanges(({ projectPath, sessionId, files, gone }) => {
  const projectName = projectNameForPath(projectPath);
  if (projectName) broadcastGlobalEvent({ type: SESSION_FILE_CHANGES_PUSH, projectName, sessionId, files, gone });
});

// The Logs window and the rail button's badge refetch the issues when this arrives. Not in
// minimal mode, where `/api/logs` is refused and the Logs window is gone.
onIssuesChanged(() => {
  if (!isMinimalMode()) broadcastGlobalEvent({ type: LOGS_ISSUES_CHANGED });
});

onDesignEvent((type, { projectPath, slug, requestId, screenshot }) => {
  const projectName = projectNameForPath(projectPath);
  if (!projectName) return;
  broadcastGlobalEvent({
    type: `design:${type}`, projectName, slug,
    ...(requestId ? { requestId, screenshot: screenshot === true } : {}),
  });
});

userOpenBroker.setSender(sendToGlobalClient);

export const globalWebSocket = {
  open(ws: GlobalWsSocket) {
    clients.add(ws);
    // The version lets a page left open across an upgrade see that it is older than the server
    // (`src/web/lib/stale-web-version.ts`).
    ws.send(JSON.stringify({ type: "global_ready", version: VERSION }));
  },

  message(ws: GlobalWsSocket, raw: string | Buffer) {
    let msg: { type?: string; projectName?: string };
    try {
      msg = JSON.parse(typeof raw === "string" ? raw : raw.toString());
    } catch {
      return;
    }
    // Sent on connect and whenever the active project changes.
    if (msg.type === "watch") return setWatch(ws, msg.projectName ?? "");
    if (msg.type === "agent-transcript:subscribe") return handleAgentTranscriptSubscribe(ws, msg as AgentTranscriptSubscribeMsg);
    if (msg.type === "agent-transcript:unsubscribe") return handleAgentTranscriptUnsubscribe(ws, msg as AgentTranscriptUnsubscribeMsg);
    if (msg.type === "agent-activity:subscribe") return handleAgentActivitySubscribe(ws, msg as AgentActivitySubscribeMsg);
    if (msg.type === "agent-activity:unsubscribe") return handleAgentActivityUnsubscribe(ws, msg as AgentActivityUnsubscribeMsg);
    if (msg.type === "ping") return handleAgentTranscriptPing(ws);
    // A Logs view that is open and following: new records are pushed while it is subscribed.
    // Minimal mode refuses `/api/logs`, and so this half of it too, even for a stale full-mode tab.
    if (msg.type === LOGS_SUBSCRIBE) return isMinimalMode() ? undefined : subscribeLogs(ws, () => tokenStillValid(ws));
    if (msg.type === LOGS_UNSUBSCRIBE) return unsubscribeLogs(ws);
    // A tab answering a manager's `open_for_user`: settles only a request sent to this very tab,
    // and only while its token is still the current one.
    if (msg.type === USER_OPEN_RESULT_EVENT) {
      const result = parseUserOpenResult(msg);
      if (result && tokenStillValid(ws)) userOpenBroker.settle(ws.data.clientId, result);
      return;
    }
    // A person just touched some PPM tab's document. Checked explicitly (unlike the broadcasts
    // above, which only ever originate server-side): presence must not be gameable by an
    // unauthenticated client.
    if (msg.type === "presence:input") {
      if (tokenStillValid(ws)) presenceTracker.noteUserInput();
      return;
    }
  },

  close(ws: GlobalWsSocket) {
    releaseWatch(ws);
    handleAgentTranscriptClientClosed(ws);
    unsubscribeLogs(ws);
    clients.delete(ws);
  },
};
