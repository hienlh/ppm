/**
 * The header line of the session-history tools (`search_sessions`, `list_session_turns`,
 * `read_session_turns`), `report_to_assistant` and the `session_schedule_*` tools, read from the
 * call's arguments and from what they answer (`session-history-tools.ts`, `turn-render.ts`,
 * `manager-report-env.ts`, `collab-schedules.ts`, `collab-schedule-proposals.ts`), the Assistant's
 * `ui_open_file_browser`, `session_set_mode` (`collab-set-mode.ts`) and `memory_wait`
 * (`collab-memory-wait.ts`). The tools that replace `ppm` commands in a chat are read in
 * `ppm-tool-summaries-cli-tools.ts`.
 */
import { taskCode } from "./ppm-tool-summaries-tasks";
import {
  isObj, joinParts, jsonAnswer, labelFor, oneLine, plural, posInt, str, type PpmToolContext, type PpmToolSummary,
} from "./ppm-tool-summary-types";
import { cardRefList } from "../../shared/card-withdraw";
import { modelDisplayName } from "./model-display-name";
import { isValidSpecSlug } from "../../shared/spec-types";
import { cliToolSummary } from "./ppm-tool-summaries-cli-tools";

/** A search hit: `- <session id> · <provider> · …`, one per title or content match. */
const SEARCH_HIT = /^- \S+ · \S+ · /;
/** `Session <id> · <provider> · <project> · <n> turns` (list) or `… · Turn <n> · …` (a read turn). */
const LIST_HEAD = /^Session (\S+) · (\S+) · .*? · (\d+) turns?\b/;
const TURN_HEAD = /^Session (\S+) · (\S+) · (.*?) · Turn (\d+) · /;

/**
 * The project a read turn's header names (`turnProjectLabel`): undefined for the chat's own
 * ("this project (demo)"), the name for another one ("project web, not this chat's project").
 */
function otherProjectOf(label: string | undefined): string | undefined {
  if (!label || label.startsWith("this project")) return undefined;
  const m = /^project (.+?)(?:, not this chat's project)?$/.exec(label);
  return m ? str(m[1]) : undefined;
}

const REPORT_KINDS: Record<string, string> = {
  done: "Done", failed: "Failed", needs_decision: "Needs decision", urgent: "Urgent", digest: "Digest",
};

/** A provider id the card can open a chat with. */
const provider = (v: string | undefined): string | undefined => (v && v !== "?" ? v : undefined);

function searchSessions(ctx: PpmToolContext): PpmToolSummary {
  const query = str(ctx.args.query);
  const detail = query ? `“${oneLine(query, 40)}”` : undefined;
  if (!ctx.ok) return { label: "Search sessions", detail };
  const text = ctx.text;
  const hits = text.split("\n").filter((line) => SEARCH_HIT.test(line.trim())).length;
  const none = /No session matches\b/.test(text);
  return { label: "Searched sessions", detail, badge: hits || none ? plural(hits, "result") : undefined };
}

function listTurns(ctx: PpmToolContext): PpmToolSummary {
  const sessionId = str(ctx.args.session_id);
  const head = ctx.ok ? LIST_HEAD.exec(ctx.text.trim()) : null;
  const session = sessionId ? { sessionId, ...(provider(head?.[2]) ? { providerId: head![2] } : {}) } : undefined;
  return {
    label: labelFor(ctx, "List turns", "Listed turns"),
    ...(head ? { badge: plural(Number(head[3]), "turn") } : {}),
    ...(session ? { session } : {}),
  };
}

function readTurns(ctx: PpmToolContext): PpmToolSummary {
  const { args } = ctx;
  const sessionId = str(args.session_id);
  const ids = Array.isArray(args.turn_ids) ? args.turn_ids.filter((id): id is string => typeof id === "string" && !!id.trim()) : [];
  const from = posInt(args.from_turn);
  const to = posInt(args.to_turn);
  const read = ctx.ok
    ? ctx.text.split("\n").map((line) => TURN_HEAD.exec(line.trim())).filter((m): m is RegExpExecArray => !!m)
    : [];
  const numbers = [...new Set(read.map((m) => Number(m[4])))];
  // "Read turns 490, 491", "Read turns 3–5", "Read 2 turns" (before the answer names them).
  const [label, turns] = numbers.length
    ? [numbers.length === 1 ? "Read turn" : "Read turns", `${numbers.slice(0, 4).join(", ")}${numbers.length > 4 ? "…" : ""}`]
    : from && to ? [from === to ? "Read turn" : "Read turns", from === to ? String(from) : `${from}–${to}`]
    : [ids.length === 1 ? "Read turn" : ids.length > 1 ? `Read ${ids.length} turns` : "Read turns", undefined];
  // A turn the user linked from another project is read without `project`: its header says where it is.
  const project = str(args.project) ?? otherProjectOf(read[0]?.[3]);
  const providerId = provider(read[0]?.[2]);
  const session = sessionId ? {
    sessionId,
    ...(providerId ? { providerId } : {}),
    ...(ids.length === 1 ? { turnId: ids[0] } : {}),
    ...(project ? { project } : {}),
  } : undefined;
  return { label, detail: joinParts(turns, project && `in ${oneLine(project, 30)}`), ...(session ? { session } : {}) };
}

function report(ctx: PpmToolContext): PpmToolSummary {
  const asked = str(ctx.args.kind);
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const kind = str(answer?.kind) ?? asked;
  const title = str(ctx.args.title);
  const kindLabel = kind ? (REPORT_KINDS[kind] ?? oneLine(kind, 20)) : undefined;
  // Cards it replaced: counted from the answer when there is one, else from what was asked.
  const replaced = Array.isArray(answer?.withdrawn)
    ? answer.withdrawn.filter((w) => isObj(w) && w.outcome === "withdrawn").length
    : cardRefList(ctx.args.supersedes)?.length ?? 0;
  // Files the manager attached, from what was asked: the answer does not list them.
  const files = Array.isArray(ctx.args.files) ? ctx.args.files.filter((f) => typeof f === "string").length : 0;
  const settings = settingsNamed(ctx.args);
  // Held behind another card of the same matter: shown once that card is answered.
  const position = answer?.queued === true && typeof answer.position === "number" ? answer.position : null;
  return {
    label: labelFor(ctx, "Report to Assistant", "Reported to Assistant"),
    detail: joinParts(kindLabel, title && oneLine(title, 80), files > 0 ? plural(files, "file") : undefined, replaced > 0 ? `replaces ${replaced}` : undefined,
      settings > 0 ? `a press changes ${plural(settings, "setting")}` : undefined,
      position !== null ? `waits in line (${position === 1 ? "next" : `#${position}`})` : undefined),
  };
}

/**
 * How many PPM Settings the card's buttons (or its OK) say they change (`effects`), counted once per setting: a press on
 * such a button lets the Assistant make exactly those changes later.
 */
function settingsNamed(args: Record<string, unknown>): number {
  const keys = new Set<string>();
  const add = (effects: unknown) => {
    if (!Array.isArray(effects)) return;
    for (const e of effects) if (isObj(e) && typeof e.setting === "string") keys.add(e.setting);
  };
  add(args.effects);
  if (Array.isArray(args.options)) for (const o of args.options) if (isObj(o)) add(o.effects);
  return keys.size;
}

/**
 * `report_update`: a manager rewrote one of its open cards in place. The line names the card (its
 * first 8 characters), what changed and the reason the user reads under it; the answer's version
 * when there is one.
 */
function update(ctx: PpmToolContext): PpmToolSummary {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const card = str(answer?.cardId) ?? str(ctx.args.card);
  const changed = (["title", "body", "options", "does"] as const).filter((k) => ctx.args[k] !== undefined);
  const rev = typeof answer?.rev === "number" ? `version ${answer.rev + 1}` : undefined;
  const reason = str(ctx.args.reason);
  return {
    label: labelFor(ctx, "Update card", "Updated card"),
    detail: joinParts(
      card && card.slice(0, 8),
      changed.length ? `${changed.join(", ")} changed` : undefined,
      rev,
      reason && oneLine(reason, 80),
    ),
  };
}

/**
 * `report_withdraw`: with no cards it lists the manager's open cards; otherwise it withdraws them.
 * The line says how many went and why, from the answer, or what was asked when there is none.
 */
function withdraw(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const asked = cardRefList(ctx.args.cards)?.length ?? 0;
  if (!asked) {
    const listed = Array.isArray(answer?.listed) ? answer.listed.length : undefined;
    return {
      label: labelFor(ctx, "List open cards", "Listed open cards"),
      detail: listed === undefined ? undefined : listed === 0 ? "none waiting" : `${listed} waiting`,
    };
  }
  const reason = str(ctx.args.reason);
  const list = Array.isArray(answer?.withdrawn) ? answer.withdrawn.filter(isObj) : null;
  const done = list ? list.filter((w) => w.outcome === "withdrawn").length : undefined;
  const count = done === undefined ? `${asked} card${asked === 1 ? "" : "s"}`
    : done === asked ? `${done} card${done === 1 ? "" : "s"}` : `${done} of ${asked} cards`;
  const replaced = str(ctx.args.superseded_by) ? "replaced" : undefined;
  return {
    label: labelFor(ctx, "Withdraw cards", "Withdrew cards"),
    detail: joinParts(count, replaced, reason && oneLine(reason, 80)),
  };
}

/** A schedule's name and next fire as an answer gives them. */
function scheduleOf(v: unknown): { id?: number; name?: string; next?: string } {
  if (!isObj(v)) return {};
  const next = isObj(v.nextFire) ? str(v.nextFire.local) : undefined;
  return { id: posInt(v.id), name: str(v.name), next };
}

function schedule(ctx: PpmToolContext): PpmToolSummary | null {
  const { tool, args } = ctx;
  // Read on an error too: a declined or stale card answers `{ done: false, outcome }` as an error.
  const answer = jsonAnswer(ctx.text);
  const named = (s: { id?: number; name?: string }) => joinParts(s.id ? `#${s.id}` : undefined, s.name && `“${oneLine(s.name, 50)}”`);
  switch (tool) {
    case "session_schedule_create": {
      const s = scheduleOf(answer);
      const inputName = str(args.name) ?? (str(args.prompt) && oneLine(str(args.prompt)!, 50));
      if (answer?.created === true) return { label: "Scheduled prompt", detail: joinParts(named(s) ?? inputName, s.next && `next ${s.next}`) };
      return { label: "Schedule prompt", detail: joinParts(inputName && `“${inputName}”`, str(args.cron)) };
    }
    case "session_schedule_list": {
      if (!ctx.ok || !answer) return { label: "List schedules" };
      const own = Array.isArray(answer.schedules) ? answer.schedules.length : undefined;
      const project = Array.isArray(answer.projectSchedules) ? answer.projectSchedules.length : 0;
      return { label: "Listed schedules", badge: own === undefined ? undefined : plural(own, "schedule"), detail: project ? `${project} more in the project` : undefined };
    }
    case "session_schedule_delete": {
      const id = posInt(args.id) ?? (typeof args.id === "string" && /^\d+$/.test(args.id) ? Number(args.id) : undefined);
      if (answer?.deleted === true) return { label: "Deleted schedule", detail: named({ id: posInt(answer.id) ?? id, name: str(answer.name) }) };
      return { label: "Delete schedule", detail: id ? `#${id}` : undefined };
    }
    case "session_schedule_set_enabled": {
      const on = args.enabled === true;
      const id = posInt(args.id);
      const changed = answer?.updated === true ? scheduleOf(answer[on ? "turnedOn" : "paused"]) : null;
      if (changed) return { label: on ? "Turned on schedule" : "Paused schedule", detail: named(changed) };
      const stale = answer?.done === false ? str(answer.outcome) : undefined;
      return { label: args.enabled === false ? "Pause schedule" : "Turn on schedule", detail: id ? `#${id}` : undefined, badge: stale && oneLine(stale.replace(/_/g, " "), 20) };
    }
    case "session_schedule_claim": {
      const id = posInt(args.id);
      if (answer?.claimed === true) return { label: "Claimed schedule", detail: named({ id: posInt(answer.id) ?? id, name: str(answer.name) }) };
      return { label: "Claim schedule", detail: id ? `#${id}` : undefined };
    }
    case "session_schedule_propose_script": {
      const s = scheduleOf(answer?.schedule);
      if (answer?.created === true) return { label: "Created script schedule", detail: named(s) };
      // The card waits in PPM; the call returned at once (a deferred card).
      if (answer?.pending === true) {
        return { label: "Proposed script schedule", detail: joinParts(str(args.name) && `“${oneLine(str(args.name)!, 50)}”`), badge: "waiting in PPM" };
      }
      const declined = answer?.done === false ? str(answer.outcome) : undefined;
      return { label: "Propose script schedule", detail: joinParts(str(args.name) && `“${oneLine(str(args.name)!, 50)}”`), badge: declined && oneLine(declined.replace(/_/g, " "), 20) };
    }
    default:
      return null;
  }
}

/**
 * The Assistant's `ui_open_file_browser`: the file it selected, or the folder it opened
 * (`assistant-open-file-browser.ts`); the path asked for while it runs or when it was refused.
 */
function openFileBrowser(ctx: PpmToolContext): PpmToolSummary {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const shown = str(answer?.select) ?? str(answer?.dir) ?? str(ctx.args.path);
  return { label: labelFor(ctx, "Open file browser", "Opened file browser"), detail: shown && oneLine(shown, 80) };
}

const MODE_NAMES: Record<string, string> = { plan: "Plan", default: "Ask", acceptEdits: "Smart", bypassPermissions: "Bypass" };
const modeName = (mode: string | undefined): string | undefined => (mode ? MODE_NAMES[mode] ?? mode : undefined);

/**
 * `session_set_mode`: which chat, from which mode to which, from the answer; what was asked while it
 * runs, or when it was refused or denied. The Open button opens the chat it changed.
 */
function setMode(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const sessionId = str(answer?.session_id) ?? str(ctx.args.session_id);
  const providerId = str(answer?.provider);
  const title = str(answer?.title);
  const to = modeName(str(answer?.to) ?? str(ctx.args.mode));
  const from = modeName(str(answer?.from));
  const move = from && to && from !== to ? `${from} → ${to}` : to ? `→ ${to}` : undefined;
  const session = sessionId ? { session: { sessionId, ...(providerId ? { providerId } : {}) } } : {};
  if (ctx.ok && answer?.changed === false) {
    return { label: "Chat mode unchanged", detail: joinParts(title && oneLine(title, 60), to && `already ${to}`), ...session };
  }
  const refused = !ctx.ok && (answer?.refused === "not_allowed" ? "not changed" : answer?.refused ? "refused" : undefined);
  return {
    label: labelFor(ctx, "Change chat mode", "Changed chat mode"),
    detail: joinParts(
      title && oneLine(title, 60), move,
      ctx.ok && answer?.approved_by_user === true ? "you allowed it" : undefined,
      ctx.ok && answer?.bypass_allowed_for_project === true ? "Bypass allowed for this project" : undefined,
      refused,
    ),
    // `now` needs no badge: that is what a mode change does. A Codex chat is paused between two
    // steps first; the fallback waits for the running turn to end.
    ...(ctx.ok && answer?.takes_effect === "next_turn" ? { badge: "next turn" } : {}),
    ...(ctx.ok && answer?.takes_effect === "after_pause" ? { badge: "after a pause" } : {}),
    ...(ctx.ok && answer?.takes_effect === "after_agent" ? { badge: "after its agent" } : {}),
    ...session,
  };
}

/** A model and effort as the card shows them: `Sonnet 5.5 · Low`. */
function modelAndEffort(model: string | undefined, effort: string | undefined): string | undefined {
  const m = model ? modelDisplayName(model) : undefined;
  const e = effort ? effort[0]!.toUpperCase() + effort.slice(1) : undefined;
  return m && e ? `${m} · ${e}` : m ?? e;
}

/**
 * `session_set_model`: which chat, from which model and effort to which, from the answer; what was asked
 * while it runs, or when it was refused. The Open button opens the chat it changed.
 */
function setModel(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const sessionId = str(answer?.session_id) ?? str(ctx.args.session_id);
  const providerId = str(answer?.provider);
  const title = str(answer?.title);
  const from = isObj(answer?.from) ? modelAndEffort(str(answer.from.model), str(answer.from.effort)) : undefined;
  const to = isObj(answer?.to)
    ? modelAndEffort(str(answer.to.model), str(answer.to.effort))
    : modelAndEffort(str(ctx.args.model), str(ctx.args.effort));
  const move = from && to && from !== to ? `${from} → ${to}` : to ? `→ ${to}` : undefined;
  const session = sessionId ? { session: { sessionId, ...(providerId ? { providerId } : {}) } } : {};
  if (ctx.ok && answer?.changed === false) {
    return { label: "Chat model unchanged", detail: joinParts(title && oneLine(title, 60), to && `already ${to}`), ...session };
  }
  const refused = !ctx.ok && answer?.refused ? "refused" : undefined;
  return {
    label: labelFor(ctx, "Change chat model", "Changed chat model"),
    detail: joinParts(title && oneLine(title, 60), move, refused),
    // `now` needs no badge: an idle chat starts its next message on it. A running turn finishes first.
    ...(ctx.ok && answer?.takes_effect === "next_turn" ? { badge: "next turn" } : {}),
    ...session,
  };
}

/** A number of GB as the card shows it: `12 GB`, `10.4 GB`. */
const gbText = (v: unknown): string | undefined =>
  typeof v === "number" && Number.isFinite(v) && v >= 0 ? `${Math.round(v * 10) / 10} GB` : undefined;

/**
 * `memory_wait`: how much free memory the chat waits for and how much there is now, from the
 * answer; the amount asked while it runs or when it was refused.
 */
function memoryWait(ctx: PpmToolContext): PpmToolSummary {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const asked = gbText(ctx.args.free_gb);
  const now = gbText(answer?.free_now_gb);
  switch (str(answer?.status)) {
    case "waiting": return { label: "Waiting for memory", detail: joinParts(asked && `wake at ${asked} free`, now && `${now} now`) };
    case "free_now": return { label: "Memory already free", detail: joinParts(now && `${now} free`, asked && `asked ${asked}`) };
    case "cancelled": return { label: "Memory wait cancelled" };
    case "not_waiting": return { label: "No memory wait to cancel" };
    default: return { label: labelFor(ctx, "Wait for memory", "Waited for memory"), detail: asked && ctx.args.free_gb !== 0 ? `${asked} free` : undefined };
  }
}

/** The parent task or spec a work note call named, for the card to open. The answer names the parent of a child task. */
function workNotesLink(ctx: PpmToolContext): Pick<PpmToolSummary, "task" | "spec"> {
  const ref = str(ctx.args.work_ref);
  const project = str(ctx.args.project);
  if (ctx.args.work_kind === "task") {
    const task = (ctx.ok ? taskCode(jsonAnswer(ctx.text)?.task) : undefined) ?? taskCode(ref, project);
    return task ? { task } : {};
  }
  return ctx.args.work_kind === "spec" && isValidSpecSlug(ref) ? { spec: { slug: ref, ...(project ? { project } : {}) } } : {};
}

/** `work_notes_read`: the batch, and how many notes it holds once answered. */
function workNotesRead(ctx: PpmToolContext): PpmToolSummary {
  const notes = ctx.ok ? jsonAnswer(ctx.text)?.notes : undefined;
  const count = Array.isArray(notes) ? `${notes.length} ${notes.length === 1 ? "note" : "notes"}` : undefined;
  return { label: labelFor(ctx, "Read work notes", "Read work notes"), detail: joinParts(str(ctx.args.work_ref), count), ...workNotesLink(ctx) };
}

/**
 * `open_for_user`: what a manager opened on the user's screen (a chat by its title, a file by its
 * path) and what came of it — opened, a link sent on Telegram, no device, or why it was refused.
 * The chat it named can be opened from the card. A refusal or an answer it cannot read falls back
 * to what was asked.
 */
function openForUser(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const file = str(ctx.args.file) ?? str(answer?.file);
  const chat = str(answer?.chat) ?? str(ctx.args.chat);
  const title = str(answer?.title);
  const what = file ? oneLine(file, 70) : title ? `“${oneLine(title, 60)}”` : chat ? oneLine(chat, 40) : undefined;
  const session = !file && chat ? { session: { sessionId: chat } } : {};
  const noun = file ? "file" : "chat";
  switch (str(answer?.status)) {
    case "opened": return { label: `Opened ${noun} for you`, detail: what, ...session };
    case "link_sent": return { label: "Sent link on Telegram", detail: what, ...session };
    case "no-device": return { label: "No device to open on", detail: what, ...session };
    case "refused":
    case "failed":
    case "timeout": {
      const why = str(answer?.message);
      return { label: `Could not open ${noun}`, detail: joinParts(what, why && oneLine(why, 120)) };
    }
    default: return { label: labelFor(ctx, `Open ${noun} for you`, `Opened ${noun} for you`), detail: what, ...session };
  }
}

/** A day, "23 Dec 2026", from epoch ms; undefined when it is not a time. */
function shortDay(ms: unknown): string | undefined {
  if (typeof ms !== "number" || !Number.isFinite(ms)) return undefined;
  return new Date(ms).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
}

/**
 * `design_share_create`: which design, for how long, from the answer's link (never its url: the url is
 * the secret) or from what was asked while it waits for the user's card or when it was refused.
 */
function designShareCreate(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const link = isObj(answer?.link) ? answer.link : undefined;
  const design = str(link?.design) ?? str(ctx.args.design);
  const label = str(link?.label) ?? str(ctx.args.label);
  const until = ctx.ok ? shortDay(link?.expiresAt) : undefined;
  const days = typeof ctx.args.days === "number" ? plural(ctx.args.days, "day") : undefined;
  return {
    label: labelFor(ctx, "Share design", "Shared design"),
    detail: joinParts(design && oneLine(design, 50), label && `“${oneLine(label, 40)}”`, until ? `until ${until}` : days),
    ...(ctx.ok && str(link?.id) ? { badge: "link made" } : {}),
  };
}

/** `design_share_list`: how many links still open, of one design or of the project. */
function designShareList(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const links = Array.isArray(answer?.links) ? answer.links : undefined;
  return {
    label: labelFor(ctx, "List share links", "Listed share links"),
    detail: str(ctx.args.design) && oneLine(str(ctx.args.design)!, 50),
    ...(links ? { badge: plural(links.length, "link") } : {}),
  };
}

/** `design_share_revoke`: which link of which design stopped opening. */
function designShareRevoke(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const design = str(answer?.design) ?? str(ctx.args.design);
  const id = str(ctx.args.id);
  return {
    label: labelFor(ctx, "Revoke share link", "Revoked share link"),
    detail: joinParts(design && oneLine(design, 50), id && `link ${oneLine(id, 20)}`),
  };
}

/**
 * `overnight_propose`: the manager's plan for tonight's Overnight run — how many items, the first
 * titles — and what PPM answered (it starts by itself, waits for the user's card, or nothing runs).
 * A refusal shows PPM's reason; an answer it cannot read falls back to the items asked for.
 */
function overnightPropose(ctx: PpmToolContext): PpmToolSummary {
  const items = Array.isArray(ctx.args.items) ? ctx.args.items.filter(isObj) : [];
  const titles = items.map((i) => str(i.title)).filter((t): t is string => !!t);
  const what = items.length === 0 ? "nothing tonight" : joinParts(plural(items.length, "item"), oneLine(titles.slice(0, 2).join(", "), 90));
  const answer = str(ctx.text);
  if (ctx.isError) return { label: "Overnight plan refused", detail: joinParts(what, answer && oneLine(answer, 120)) };
  return { label: labelFor(ctx, "Plan tonight's Overnight", "Planned tonight's Overnight"), detail: what };
}

export function sessionToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "design_share_create": return designShareCreate(ctx);
    case "design_share_list": return designShareList(ctx);
    case "design_share_revoke": return designShareRevoke(ctx);
    case "ui_open_file_browser": return openFileBrowser(ctx);
    case "search_sessions": return searchSessions(ctx);
    case "list_session_turns": return listTurns(ctx);
    case "read_session_turns": return readTurns(ctx);
    case "report_to_assistant": return report(ctx);
    case "report_withdraw": return withdraw(ctx);
    case "report_reply": return { label: labelFor(ctx, "Reply to card", "Replied to card"), detail: joinParts(str(ctx.args.outcome), str(ctx.args.card)?.slice(0, 8), str(ctx.args.body) && oneLine(String(ctx.args.body), 80)) };
    case "report_update": return update(ctx);
    case "session_set_mode": return setMode(ctx);
    case "session_set_model": return setModel(ctx);
    case "memory_wait": return memoryWait(ctx);
    case "work_note_add": return { label: labelFor(ctx, "Add work note", "Added work note"), detail: joinParts(str(ctx.args.kind), str(ctx.args.work_ref), str(ctx.args.text) && oneLine(String(ctx.args.text), 80)), ...workNotesLink(ctx) };
    case "work_notes_read": return workNotesRead(ctx);
    case "open_for_user": return openForUser(ctx);
    case "overnight_propose": return overnightPropose(ctx);
    // The tools that stand in for `ppm ext`, `ppm git worktree`, `ppm design create`, `ppm chat stop` and `delete`.
    default: return ctx.tool.startsWith("session_schedule_") ? schedule(ctx) : cliToolSummary(ctx);
  }
}
