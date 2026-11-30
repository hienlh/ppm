/**
 * The layered rules as the Rules screen and `/api/org/rules` use them: read a chat's merged rules
 * layer by layer, read one layer with its history and who receives it, write the user's own text
 * (applied at once), and approve or keep the rules against a change an AI held. Every write goes
 * through `writeOrgRules`; the project layer of a project with a manager goes through the manager
 * rules service instead, which also keeps `.ppm/manager.md` in step and answers with its events.
 *
 * Refused while the agent org chart is off, like every org write.
 */
import { createLogger } from "../logger.ts";
import { managerRulesEvents } from "../assistant-managers/manager-rules-events.ts";
import { getOrgDepartmentRow } from "../org/org-db.ts";
import { OrgError } from "../org/org-checks.ts";
import { ORG_GLOBAL_SCOPE_ID, ORG_RULE_SCOPES } from "../../shared/org.ts";
import {
  ORG_RULES_HISTORY_LIMIT, countRuleLines,
  type OrgRuleScope, type OrgRulesHeldChange, type OrgRulesLayerDetail, type OrgRulesLayerView, type OrgRulesMergedView,
} from "../../shared/org-rules.ts";
import { linesAddedSince, linesRemovedSince } from "./org-rules-diff.ts";
import { chatLabel, layerInput, layerLabel, projectNameOfKey, storedRulesLookup } from "./org-rules-compose.ts";
import { mergeOrgRules, splitLayer } from "./org-rules-merge.ts";
import {
  childOf, isOrgChat, keyOfProjectName, layerScopes, listOrgChats, liveOrgRulesEnv, subjectOf, type OrgRulesEnv, type RulesSubject,
} from "./org-rules-layers.ts";
import { checkOrgRulesLimits, OrgRulesLimitError } from "./org-rules-limits.ts";
import { HELD_BASE_CHANGED_MESSAGE, heldBaseChanged } from "./org-rules-proposal-hash.ts";
import { readOrgRulesHistory, readOrgRulesRow, readProjectRules, scopeKey, writeOrgRules } from "./org-rules-store.ts";

const log = createLogger("org-rules");

export { OrgError as OrgRulesError } from "../org/org-checks.ts";

/** What the manager rules service does for the project layer; injected so tests need no scratch repository. */
export interface ProjectRulesWriter {
  /** The registered project's name for the key, when it has a manager chat to keep in step. */
  managedProject(projectKey: string): string | null;
  save(projectName: string, text: string, fetchSite: string | null): Promise<void>;
  decide(projectName: string, action: "approve" | "revert", hash: string): Promise<void>;
}

const liveProjectWriter = (env: OrgRulesEnv): ProjectRulesWriter => ({
  managedProject: (key) => env.managers().some((m) => m.projectKey === key) ? projectNameOfKey(env, key) : null,
  save: async (name, text, fetchSite) => (await import("../assistant-managers/manager-rules.service.ts")).setManagerRulesText(name, text, fetchSite),
  decide: async (name, action, hash) => (await import("../assistant-managers/manager-rules.service.ts")).decideManagerRules(name, action, hash),
});

const WHO: Record<OrgRuleScope["kind"], { who: (name: string) => string; edit: string }> = {
  global: { who: () => "Every agent, every project", edit: "Only you" },
  project: { who: (name) => `Everyone working in ${name}`, edit: "You; the project's manager may add cautious lines" },
  dept: { who: (name) => `Members of ${name}`, edit: "You; its head may add cautious lines" },
  reports: { who: (name) => `Everyone who reports to ${name}`, edit: "You; that chat may add cautious lines" },
  self: { who: (name) => `Only ${name}`, edit: "You; the chat itself may add cautious lines" },
};

function oneLineName(env: OrgRulesEnv, scope: OrgRuleScope): string {
  switch (scope.kind) {
    case "global": return "everyone";
    case "project": return projectNameOfKey(env, scope.id);
    case "dept": return getOrgDepartmentRow(scope.id)?.name ?? "the department";
    default: return chatLabel(env, scope.id);
  }
}

export function createOrgRulesService(env: OrgRulesEnv = liveOrgRulesEnv, writer: ProjectRulesWriter = liveProjectWriter(env)) {
  function requireEnabled(): void {
    if (!env.enabled()) throw new OrgError("The agent org chart is turned off", 409);
  }

  /** The scope as stored (ids made canonical), or why it is not a layer that can hold rules. */
  function checkScope(raw: { kind: unknown; id: unknown }): OrgRuleScope {
    const kind = raw.kind;
    if (typeof kind !== "string" || !(ORG_RULE_SCOPES as readonly string[]).includes(kind)) throw new OrgError("Unknown rules layer");
    if (typeof raw.id !== "string" || raw.id === "") throw new OrgError("A layer id is required");
    const id = raw.id;
    switch (kind as OrgRuleScope["kind"]) {
      case "global":
        if (id !== ORG_GLOBAL_SCOPE_ID) throw new OrgError("The global layer has the id *");
        return { kind: "global", id };
      case "project": {
        const known = env.projects().some((p) => keyOfProjectName(env, p.name) === id) || env.managers().some((m) => m.projectKey === id);
        if (!known) throw new OrgError("No such project", 404);
        return { kind: "project", id };
      }
      case "dept": {
        const dept = getOrgDepartmentRow(id);
        if (!dept || dept.archivedAt !== null) throw new OrgError("No such department", 404);
        return { kind: "dept", id };
      }
      case "reports": {
        const chat = env.resolve(id);
        if (env.isAssistantSession(chat) || isOrgChat(env, chat)) return { kind: "reports", id: chat };
        throw new OrgError("Only an agent, a manager or the PPM Assistant holds rules for those who report to it", 404);
      }
      default: {
        const chat = env.resolve(id);
        if (!isOrgChat(env, chat)) throw new OrgError("Only an agent or a manager chat has rules of its own", 404);
        return { kind: "self", id: chat };
      }
    }
  }

  /** The layer as the screen shows it, built from the same text the merge uses. */
  function layerView(scope: OrgRuleScope): OrgRulesLayerView {
    const input = layerInput(env, scope);
    const split = splitLayer(input);
    const name = oneLineName(env, scope);
    const row = scope.kind === "project" ? readProjectRules(scope.id) : readOrgRulesRow(scope);
    const base = input.accepted;
    const held: OrgRulesHeldChange | null = row && row.proposed !== null && row.pendingHash
      ? { hash: row.pendingHash, proposed: row.proposed, added: linesAddedSince(base, row.proposed), removed: linesRemovedSince(base, row.proposed) }
      : null;
    const last = readOrgRulesHistory(scope, 1)[0] ?? null;
    return {
      scope,
      label: layerLabel(env, scope).label,
      who: WHO[scope.kind].who(name),
      edit: WHO[scope.kind].edit,
      approved: split.approved,
      added: split.added,
      accepted: input.accepted,
      lines: split.lines,
      bytes: split.bytes,
      held,
      lastChange: last ? { at: last.at, actor: last.actor, change: last.change } : null,
    };
  }

  function mergedFor(subject: RulesSubject, name: string, projectName: string | null): OrgRulesMergedView {
    const scopes = layerScopes(subject);
    const merged = mergeOrgRules(scopes.map((s) => layerInput(env, s)));
    return {
      subject: { kind: subject.kind, sessionId: subject.sessionId, name, projectName },
      layers: scopes.map(layerView),
      text: merged.text,
      lines: merged.lines,
      bytes: merged.bytes,
    };
  }

  return {
    checkScope,

    /** What a chat is told, layer by layer, or what every agent of a project is told when only the project is named. */
    mergedView(query: { session?: string; project?: string }): OrgRulesMergedView {
      requireEnabled();
      if (query.session) {
        const id = env.resolve(query.session);
        const subject = subjectOf(env, id);
        if (!subject) throw new OrgError("No rules apply to that chat: it is not an agent, a manager or a chat one of them started", 404);
        return mergedFor(subject, chatLabel(env, id), projectNameOfKey(env, subject.projectKey));
      }
      if (query.project) {
        const key = keyOfProjectName(env, query.project);
        if (!key) throw new OrgError(`No project named "${query.project}"`, 404);
        const manager = env.managers().find((m) => m.projectKey === key);
        if (manager) {
          const subject = subjectOf(env, manager.sessionId);
          if (subject) return mergedFor(subject, chatLabel(env, manager.sessionId), query.project);
        }
        const scopes: OrgRuleScope[] = [{ kind: "global", id: ORG_GLOBAL_SCOPE_ID }, { kind: "project", id: key }];
        const merged = mergeOrgRules(scopes.map((s) => layerInput(env, s)));
        return {
          subject: { kind: "project", sessionId: null, name: query.project, projectName: query.project },
          layers: scopes.map(layerView), text: merged.text, lines: merged.lines, bytes: merged.bytes,
        };
      }
      throw new OrgError("session or project is required");
    },

    /** One layer with its history and the chats that receive it. */
    layerDetail(raw: { kind: unknown; id: unknown }): OrgRulesLayerDetail {
      requireEnabled();
      const scope = checkScope(raw);
      const key = scopeKey(scope);
      const names: string[] = [];
      let agents = 0;
      let childChats = 0;
      const orgChats = new Set(listOrgChats(env).map((c) => c.sessionId));
      for (const chat of listOrgChats(env)) {
        const subject = subjectOf(env, chat.sessionId);
        if (!subject) continue;
        if (layerScopes(subject).some((s) => scopeKey(s) === key)) {
          agents++;
          names.push(chatLabel(env, chat.sessionId));
        }
        if (layerScopes(childOf(subject)).some((s) => scopeKey(s) === key)) {
          childChats += env.childrenOf(chat.sessionId).filter((id) => !orgChats.has(id)).length;
        }
      }
      return { layer: layerView(scope), history: readOrgRulesHistory(scope, ORG_RULES_HISTORY_LIMIT), receivers: { agents, childChats, names } };
    },

    /** The user's own text for a layer: in force at once, a held change dropped with it. */
    async saveLayer(raw: { kind: unknown; id: unknown }, text: unknown, fetchSite: string | null = null): Promise<OrgRulesLayerView> {
      requireEnabled();
      const scope = checkScope(raw);
      if (typeof text !== "string") throw new OrgError("text is required");
      const beforeView = layerView(scope);
      const before = beforeView.accepted;
      const heldBefore = beforeView.held?.hash ?? null;
      let managed: string | null = null;
      try {
        checkOrgRulesLimits(env, scope, text);
        managed = scope.kind === "project" ? writer.managedProject(scope.id) : null;
        if (managed) await writer.save(managed, text, fetchSite);
        else {
          const now = Date.now();
          writeOrgRules({
            scope, change: "user_edit", actor: "user", now,
            next: () => ({ approved: text, accepted: text, proposed: null, pendingHash: null, approvedAt: now }),
          });
        }
      } catch (e) {
        throw asOrgError(e);
      }
      // Writing the layer drops what was held against it: that card has nothing left to decide.
      if (heldBefore) managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: layerLabel(env, scope).label, hash: heldBefore, why: "edited" });
      log.info(`rules of ${scope.kind}/${scopeLogId(scope)} set by the user (${countRuleLines(text)} lines, fetch-site=${fetchSite ?? "none"})`);
      // A managed project's own path already files a note for every edit; any other layer is said only when the request was not the page's.
      if (!managed) announceForeign(scope, "edit", fetchSite, linesAddedSince(before, text), linesRemovedSince(before, text));
      return layerView(scope);
    },

    /** Approve (the held text becomes the rules) or keep the rules (the held change is dropped). */
    async decideLayer(raw: { kind: unknown; id: unknown }, action: unknown, hash: unknown, fetchSite: string | null = null): Promise<OrgRulesLayerView> {
      requireEnabled();
      const scope = checkScope(raw);
      if (action !== "approve" && action !== "revert") throw new OrgError("action must be approve or revert");
      if (typeof hash !== "string" || hash === "") throw new OrgError("hash is required");
      try {
        const managed = scope.kind === "project" ? writer.managedProject(scope.id) : null;
        if (managed) await writer.decide(managed, action, hash);
        else decideDirect(scope, action, hash);
      } catch (e) {
        throw asOrgError(e);
      }
      log.info(`held change of ${scope.kind}/${scopeLogId(scope)} ${action === "approve" ? "approved" : "kept out"} by the user (fetch-site=${fetchSite ?? "none"})`);
      announceForeign(scope, action === "approve" ? "approve" : "keep", fetchSite, [], []);
      return layerView(scope);
    },
  };

  /** Files the note for a write whose request was not PPM's own page; same-origin writes are the Rules screen. */
  function announceForeign(scope: OrgRuleScope, action: "edit" | "approve" | "keep", fetchSite: string | null, added: string[], removed: string[]): void {
    if (fetchSite === "same-origin") return;
    managerRulesEvents.emit({ type: "rules_layer_foreign", layer: layerLabel(env, scope).label, action, fetchSite, added, removed });
  }

  function decideDirect(scope: OrgRuleScope, action: "approve" | "revert", hash: string): void {
    // A card whose change is not held any more has nothing left to decide: it goes, wherever it shows.
    const gone = () => {
      managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: layerLabel(env, scope).label, hash, why: "gone" });
      return new OrgError("That rules change is no longer waiting", 409);
    };
    if (action === "approve") {
      const held = (scope.kind === "project" ? readProjectRules(scope.id) : readOrgRulesRow(scope))?.proposed;
      if (held == null) throw gone();
      checkOrgRulesLimits(env, scope, held, storedRulesLookup);
      const now = Date.now();
      const done = writeOrgRules({
        scope, change: "approved", actor: "user", now,
        next: (cur) => {
          if (cur.pendingHash !== hash || cur.proposed === null) return null;
          // The card's diff was drawn against rules that have since changed: approving would undo that change unseen.
          if (heldBaseChanged(scopeKey(scope), cur)) throw new OrgError(HELD_BASE_CHANGED_MESSAGE, 409);
          return { approved: cur.proposed, accepted: cur.proposed, proposed: null, pendingHash: null, approvedAt: now };
        },
      });
      if (!done) throw gone();
      layerDecided(scope, "approve", hash);
      return;
    }
    const done = writeOrgRules({
      scope, change: "declined", actor: "user",
      next: (cur) => cur.pendingHash === hash && cur.proposed !== null ? { ...cur, proposed: null, pendingHash: null } : null,
    });
    if (!done) throw gone();
    layerDecided(scope, "revert", hash);
  }

  /** Closes the card an agent's held change raised, whichever surface decided it (the managed project's own path emits its own event). */
  function layerDecided(scope: OrgRuleScope, action: "approve" | "revert", hash: string): void {
    managerRulesEvents.emit({ type: "rules_layer_decided", layer: layerLabel(env, scope).label, action, hash });
  }
}

const scopeLogId = (scope: OrgRuleScope): string => scope.kind === "project" ? scope.id.slice(-40) : scope.id;

/** Limit refusals and the manager rules service's own errors answer as the route's 400/404/409. */
function asOrgError(e: unknown): unknown {
  if (e instanceof OrgError) return e;
  if (e instanceof OrgRulesLimitError) return new OrgError(e.message, 400);
  const status = (e as { status?: number }).status;
  if (e instanceof Error && (status === 400 || status === 404)) return new OrgError(e.message, status);
  return e;
}

export type OrgRulesService = ReturnType<typeof createOrgRulesService>;
