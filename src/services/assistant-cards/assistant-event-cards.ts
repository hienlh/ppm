import { createLogger } from "../logger.ts";
import type { AssistantBudgetEvent } from "../assistant/assistant-budget-events.ts";
import type { ManagerRulesEvent, RulesChangeLine } from "../assistant-managers/manager-rules-events.ts";
import type { AssistantCards, NewCard } from "./assistant-cards.service.ts";
import type { CardRow } from "./assistant-cards-db.ts";
import { cleanCardBody } from "./card-text-cleaning.ts";

/**
 * Cards for what PPM itself decided about the Assistant and its managers: a change to a project's
 * manager rules (a note, or a held change waiting on the user) and the Assistant pausing its own
 * messages when a budget ran out. Quoted rule lines came from a manager AI or the user's editor:
 * they are shown as text, revealed and neutralized like any report.
 */

export interface EventCardsDeps {
  cards: AssistantCards;
  now(): number;
  /** Open cards of `kind` whose payload `field` is `value`. */
  openBy(kind: "rules_change" | "budget", field: string, value: string): CardRow[];
}

const MAX_LINES = 40;
const BUDGET_TEXT: Record<string, string> = {
  hour: "it used its hourly allowance of messages it sends on its own",
  day: "it used its daily allowance of messages it sends on its own",
  pair: "it sent one manager chat as many messages on its own as allowed",
};
const HELD_TEXT: Record<string, string> = {
  existing_file: "The project already had a rules file; the built-in rules are in force until you choose.",
  removed: "The manager removed or changed lines.",
  structural: "The manager added a heading, comment, quote or markup.",
  keyword: "An added line uses a word that can loosen the rules.",
  too_complex: "The change was too large to compare line by line.",
  too_large: "The file is larger than PPM keeps; it is held whole.",
  relaxes_or_unclear: "The check did not call every added line a restriction.",
  check_failed: "The check could not run, so the change waits for you.",
  over_org_limit: "The change is over a size limit of the agent rules.",
  duty: "An added line orders an action, and these rules are read by other chats as PPM's own.",
  hidden_characters: "An added line holds characters you cannot see, so it is not put in force as written.",
  approval_required: "Every rule change an AI makes waits for you (Settings → PPM Assistant → Manager chats). Nothing changes until you approve it.",
};

const MAX_LINE = 500;
const lines = (list: readonly string[]): string[] => list.slice(0, MAX_LINES).map((l) => cleanCardBody(l, MAX_LINE));
const log = createLogger("assistant-cards");

/**
 * A held change as its card shows it, and whether that is the whole change: no line left out, cut
 * or altered by cleaning (a revealed or neutralized line is not the text Approve would put in
 * force). Anything less is decided in Settings, which shows the full text.
 */
export function heldChangePayload(diff: readonly RulesChangeLine[] | null): { changes: RulesChangeLine[]; rulesComplete?: true } {
  if (!diff) return { changes: [] };
  const changes = diff.slice(0, MAX_LINES).map((c) => ({ op: c.op, line: cleanCardBody(c.line, MAX_LINE) }));
  const complete = diff.length > 0 && diff.length <= MAX_LINES && changes.every((c, i) => c.line === diff[i]!.line.trim());
  return complete ? { changes, rulesComplete: true } : { changes };
}

const ACTION_TEXT = { edit: "edited", approve: "approved a change to", keep: "kept the rules against a change to" } as const;

/** The agent's own reason for a change it proposed, quoted on the card after PPM's words. */
const withNote = (body: string, note: string | undefined): string => (note ? `${body} Its reason: “${cleanCardBody(note, 400)}”` : body);

const byWords = (by: string): string => (by === "manager" ? "A manager" : "An agent");

const plural = (n: number, word: string): string => `${n} ${word}${n === 1 ? "" : "s"}`;

/** Said on the note for an AI's change that is already in force. */
const RESTORE_TEXT = "In force now. To undo it, restore an earlier version from the layer's History on the Rules screen.";

type LayerEvent = Extract<ManagerRulesEvent, { type: "rules_layer_changed" | "rules_layer_pending" | "rules_layer_decided" | "rules_change_withdrawn" }>;

/**
 * The events about a layer an AI wrote through `org_rules_propose` (a managed project's layer too)
 * and the held changes of layers other than a managed project's (that one has events of its own).
 */
function layerEventCard(deps: EventCardsDeps, e: LayerEvent): void {
  if (e.type === "rules_change_withdrawn") {
    // A decision that named a change no longer held: the sweep that follows every rules event closes
    // that card after checking its own layer, since a hash alone could name another layer's change.
    if (e.why === "gone") return;
    const note = e.why === "replaced" ? "Replaced by a newer proposal" : "The rules were edited, so there is nothing left to decide";
    for (const row of deps.openBy("rules_change", "rulesHash", e.hash)) {
      deps.cards.transition(row.id, "resolved", { by: "ppm", channel: "ppm", at: deps.now(), note });
    }
    return;
  }
  if (e.type === "rules_layer_decided") {
    for (const row of deps.openBy("rules_change", "rulesHash", e.hash)) {
      deps.cards.transition(row.id, "answered", { by: "user", channel: "ppm", at: deps.now(), note: e.action === "approve" ? "Change approved" : "Change reverted" });
    }
    return;
  }
  const base = { projectName: e.projectName, projectPath: null, projectKey: e.projectKey, sessionId: null } as const;
  if (e.type === "rules_layer_changed") {
    const counts = [
      e.added.length ? `added ${plural(e.added.length, "line")}` : "",
      e.removed.length ? `removed ${plural(e.removed.length, "line")}` : "",
    ].filter(Boolean).join(" and ");
    deps.cards.create({
      ...base, kind: "rules_note",
      title: `${cleanCardBody(e.byChat, 80)} ${counts} in ${cleanCardBody(e.layer, 80)}`,
      body: withNote(RESTORE_TEXT, e.note),
      payload: { added: lines(e.added), removed: lines(e.removed), ...(e.projectName ? { openRules: { project: e.projectName } } : {}) },
    });
    return;
  }
  if (deps.openBy("rules_change", "rulesHash", e.hash).length) return;
  const reason = e.reason === "over_org_limit" && e.detail
    ? `${cleanCardBody(e.detail, 400)} The change waits for you.`
    : e.reason === "check_failed" && /no claude/i.test(e.detail ?? "")
    ? "The check could not run (no Claude account could run it), so the change waits for you."
    : (HELD_TEXT[e.reason] ?? "The change waits for you.").replace(/^The manager\b/, byWords(e.by));
  deps.cards.create({
    ...base, kind: "rules_change", title: `${byWords(e.by)} proposed a change to its rules (${cleanCardBody(e.layer, 80)})`, body: withNote(reason, e.note),
    payload: { ...heldChangePayload(e.diff), rulesHash: e.hash, rulesReason: e.reason, rulesScope: { kind: e.scope.kind, id: e.scope.id } },
  });
}

export function rulesEventCard(deps: EventCardsDeps, e: ManagerRulesEvent): void {
  if (e.type === "rules_layer_changed" || e.type === "rules_layer_pending" || e.type === "rules_layer_decided" || e.type === "rules_change_withdrawn") {
    layerEventCard(deps, e);
    return;
  }
  if (e.type === "rules_layer_foreign") {
    deps.cards.create({
      kind: "rules_note", projectName: null, projectPath: null, sessionId: null,
      title: `Something outside the PPM page ${ACTION_TEXT[e.action]} the "${cleanCardBody(e.layer, 80)}" rules`,
      body: `The request did not come from the Rules screen (${e.fetchSite ? `a ${cleanCardBody(e.fetchSite, 40)} page` : "no page at all"}). If you did not do it, a script with PPM's token did.`,
      payload: { added: lines(e.added), removed: lines(e.removed) },
    });
    return;
  }
  const base = { projectName: e.projectName, projectPath: null, projectKey: e.projectKey, sessionId: e.sessionId } as const;
  const create = (input: NewCard) => deps.cards.create(input);
  switch (e.type) {
    case "rules_tightened":
      create({ ...base, kind: "rules_note", title: `The manager added ${e.lines.length} rule line${e.lines.length === 1 ? "" : "s"}`, payload: { added: lines(e.lines) } });
      return;
    case "rules_edited":
      create({
        ...base, kind: "rules_note", title: "The rules were edited in Settings",
        body: e.fetchSite && e.fetchSite !== "same-origin" ? `Sent from a ${cleanCardBody(e.fetchSite, 40)} page.` : "",
        payload: { added: lines(e.added), removed: lines(e.removed) },
      });
      return;
    case "rules_restored":
      create({ ...base, kind: "rules_note", title: "PPM wrote the rules file back", body: "It was missing; the rules in force are unchanged." });
      return;
    case "rules_unreadable":
      create({ ...base, kind: "rules_note", title: "PPM cannot read the rules file", body: cleanCardBody(e.message, 600) });
      return;
    case "rules_loosen_pending": {
      if (deps.openBy("rules_change", "rulesHash", e.hash).length) return;
      const reason = e.reason === "over_org_limit" && e.detail
        ? `${cleanCardBody(e.detail, 400)} The change waits for you.`
        : e.reason === "check_failed" && /no claude/i.test(e.detail ?? "")
        ? "The check could not run (no Claude account could run it), so the change waits for you."
        : HELD_TEXT[e.reason] ?? "The change waits for you.";
      create({
        ...base, kind: "rules_change", title: "The manager changed its rules", body: withNote(reason, e.note),
        payload: { ...heldChangePayload(e.diff), rulesHash: e.hash, rulesReason: e.reason },
      });
      return;
    }
    case "rules_apply_to_team": {
      create({
        ...base, kind: "rules_note",
        title: `Project rules of ${e.projectName} (${plural(e.lines, "line")}) now apply to ${plural(e.agents, "agent")} and ${plural(e.childChats, "child chat")}`,
        body: "Lines meant only for the manager now reach them too. Open the rules to move those lines to the manager's own layer.",
        payload: { openRules: { project: e.projectName } },
      });
      return;
    }
    case "rules_decided":
      for (const row of deps.openBy("rules_change", "rulesHash", e.hash)) {
        deps.cards.transition(row.id, "answered", { by: "user", channel: "ppm", at: deps.now(), note: e.action === "approve" ? "Change approved" : "Change reverted" });
      }
      return;
  }
}

export function budgetEventCard(deps: EventCardsDeps, e: AssistantBudgetEvent): void {
  const open = deps.openBy("budget", "assistantSessionId", e.sessionId);
  if (e.type === "resumed") {
    for (const row of open) deps.cards.transition(row.id, "resolved", { by: "user", channel: "ppm", at: deps.now(), note: "Resumed when you wrote" });
    return;
  }
  if (open.length) return;
  deps.cards.create({
    kind: "budget", projectName: null, projectPath: null, sessionId: null,
    title: "PPM Assistant paused messaging manager chats",
    body: `It stopped because ${BUDGET_TEXT[e.reason] ?? "a limit was reached"}. It will message them again after you next write to it.`,
    payload: { assistantSessionId: e.sessionId },
  });
  log.info(`budget card for ${e.sessionId} (${e.reason})`);
}
