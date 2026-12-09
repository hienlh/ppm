/**
 * The agent org chart's layered rules, shared by the server (`services/org-rules/`,
 * `/api/org/rules`) and the Rules screen. A chat is told one merged text built from layers in a
 * fixed order (`ORG_RULE_SCOPES`, outermost first); the types below are what the API answers.
 */
import type { OrgRuleChange, OrgRuleScopeKind } from "./org.ts";

/** A layer holds at most this many bytes of text; a save past it is refused. The project layer is larger (below). */
export const ORG_RULES_LAYER_MAX_BYTES = 4 * 1024;
/**
 * The project layer holds up to 16 KB: it is also the project's `.ppm/manager.md`, which allowed
 * 16 KB before the org chart existed, so a manager's rules are never cut to fit.
 */
export const ORG_RULES_PROJECT_LAYER_MAX_BYTES = 16 * 1024;
/**
 * What one chat receives, merged, is at most this many bytes; a save that would push any chat past
 * it is refused. Room for one full 16 KB layer (the manager's project layer, or the manager's
 * reports layer an agent receives) and the four 4 KB layers around it.
 */
export const ORG_RULES_MERGED_MAX_BYTES = 32 * 1024;

/** The most a layer of this kind may hold. */
export function orgRulesLayerMaxBytes(kind: OrgRuleScopeKind): number {
  return kind === "project" ? ORG_RULES_PROJECT_LAYER_MAX_BYTES : ORG_RULES_LAYER_MAX_BYTES;
}
/** History rows kept per layer; older ones are dropped as new ones are written. */
export const ORG_RULES_HISTORY_KEEP = 200;
/** History rows an answer carries. */
export const ORG_RULES_HISTORY_LIMIT = 100;

/** One layer's address: `global` has the id `*`, `project` the project key, `dept` a department id, `reports`/`self` a session id. */
export interface OrgRuleScope {
  kind: OrgRuleScopeKind;
  id: string;
}

/** What a rules text counts as lines: non-blank lines that are not Markdown headings. */
export function countRuleLines(text: string | null | undefined): number {
  if (!text) return 0;
  return text.split(/\r?\n/).filter((line) => {
    const t = line.trim();
    return t !== "" && !/^#{1,6}(\s|$)/.test(t);
  }).length;
}

/** A change waiting on the user, as the lines it adds and removes against the rules in force. */
export interface OrgRulesHeldChange {
  hash: string;
  proposed: string;
  added: string[];
  removed: string[];
}

/** Who wrote a layer last, as the layer's history says. */
export interface OrgRulesLastChange {
  at: number;
  actor: string;
  change: OrgRuleChange;
}

/** One layer of a chat's rules, as the screen shows it. */
export interface OrgRulesLayerView {
  scope: OrgRuleScope;
  /** Short name of the layer ("Global", "Project ppm", "Department Review", …). */
  label: string;
  /** Whom it applies to and where it comes from, one line. */
  who: string;
  /** Who may change it, one line. */
  edit: string;
  /** What the user approved: authoritative. */
  approved: string;
  /** Lines in force that the user has not approved yet, in order. */
  added: string[];
  /** The rules in force whole (approved text with those lines in place): what the editor starts from. */
  accepted: string;
  lines: number;
  bytes: number;
  /** The most this layer may hold (16 KB for the project layer and the manager's reports layer, else 4 KB). */
  maxBytes: number;
  held: OrgRulesHeldChange | null;
  lastChange: OrgRulesLastChange | null;
}

export type OrgRulesSubjectKind = "manager" | "agent" | "child" | "project";

/** What one chat receives: its layers in merge order and the text they make. */
export interface OrgRulesMergedView {
  subject: {
    kind: OrgRulesSubjectKind;
    /** The chat; null for a project-only view (no manager yet). */
    sessionId: string | null;
    /** The chat's agent title, else its chat title; the project name for a project-only view. */
    name: string;
    projectName: string | null;
  };
  layers: OrgRulesLayerView[];
  /** The text the chat is sent (what the model reads); empty when no layer holds a line. */
  text: string;
  lines: number;
  bytes: number;
}

export interface OrgRulesHistoryEntry {
  id: number;
  scope: OrgRuleScope;
  text: string;
  change: OrgRuleChange;
  actor: string;
  at: number;
}

/** A layer with its history, for the screen's editor and History tab. */
export interface OrgRulesLayerDetail {
  layer: OrgRulesLayerView;
  history: OrgRulesHistoryEntry[];
  /** Chats that receive this layer, by name, for "who will get this change". */
  receivers: { agents: number; childChats: number; names: string[] };
}
