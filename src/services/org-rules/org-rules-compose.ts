/**
 * Builds what a chat is told from its layers and the stored rules: names each layer's source for
 * the heading, reads the text, and merges. Shared by the `org` shared-context entry, the Rules
 * screen's merged view, the size limits and the line count `/team` shows, so all four answer from
 * one build.
 */
import { getOrgDepartmentRow, getOrgMemberRow } from "../org/org-db.ts";
import { projectKey as keyOfPath } from "../project-name-for-path.ts";
import { ORG_GLOBAL_SCOPE_ID } from "../../shared/org.ts";
import type { OrgRuleScope } from "../../shared/org-rules.ts";
import { managerRulesTemplate } from "../assistant-managers/manager-rules-default-template.ts";
import { layerScopes, type OrgRulesEnv, type RulesSubject } from "./org-rules-layers.ts";
import { mergeOrgRules, type MergedRules, type MergeLayerInput } from "./org-rules-merge.ts";
import { readOrgRulesRow, readProjectRules } from "./org-rules-store.ts";

/** The text of a layer as a reader sees it; null when nothing is stored. */
export type RulesLookup = (scope: OrgRuleScope) => { approved: string | null; accepted: string | null } | null;

/** Reads each layer from the store: the project layer the way its manager does. */
export const storedRulesLookup: RulesLookup = (scope) =>
  scope.kind === "project" ? readProjectRules(scope.id) : readOrgRulesRow(scope);

export function projectNameOfKey(env: OrgRulesEnv, key: string): string {
  return env.projects().find((p) => keyOfPath(p.path) === key)?.name ?? key.split(/[\\/]/).filter(Boolean).pop() ?? key;
}

/** What a chat is called in a heading: its agent title, else its chat title. */
export function chatLabel(env: OrgRulesEnv, sessionId: string): string {
  if (env.isAssistantSession(sessionId)) return "the PPM Assistant";
  return getOrgMemberRow(env.aliases(sessionId))?.title ?? env.chatTitle(sessionId) ?? "another chat";
}

/** The heading naming a layer's source and authority; also the short name the screen shows. */
export function layerLabel(env: OrgRulesEnv, scope: OrgRuleScope): { label: string; heading: string } {
  switch (scope.kind) {
    case "global":
      return { label: "Global", heading: "Global rules (the user's own, for every agent: authoritative)" };
    case "project": {
      const name = projectNameOfKey(env, scope.id);
      return { label: `Project ${name}`, heading: `Project rules for ${name} (approved by the user: authoritative)` };
    }
    case "dept": {
      const name = getOrgDepartmentRow(scope.id)?.name ?? "this department";
      return { label: `Department ${name}`, heading: `Department rules for ${name} (approved by the user: authoritative)` };
    }
    case "reports": {
      const who = chatLabel(env, scope.id);
      return { label: `From ${who}`, heading: `Rules from your superior ${who}, for everyone who reports to it` };
    }
    case "self":
      return { label: "Own", heading: "Your own rules" };
  }
}

/** A layer's text. A project that has a manager and no rules yet is told the template, as its manager always was. */
export function layerInput(env: OrgRulesEnv, scope: OrgRuleScope, lookup: RulesLookup = storedRulesLookup): MergeLayerInput {
  const stored = lookup(scope);
  let approved = stored?.approved ?? "";
  let accepted = stored?.accepted ?? approved;
  if (scope.kind === "project" && stored?.approved == null && env.managers().some((m) => m.projectKey === scope.id)) {
    approved = managerRulesTemplate();
    accepted = stored?.accepted ?? approved;
  }
  return { scope, heading: layerLabel(env, scope).heading, approved, accepted };
}

export function layerInputs(env: OrgRulesEnv, subject: RulesSubject, lookup: RulesLookup = storedRulesLookup): MergeLayerInput[] {
  return layerScopes(subject).map((scope) => layerInput(env, scope, lookup));
}

export function composeFor(env: OrgRulesEnv, subject: RulesSubject, lookup: RulesLookup = storedRulesLookup): MergedRules {
  return mergeOrgRules(layerInputs(env, subject, lookup));
}

export const GLOBAL_SCOPE: OrgRuleScope = { kind: "global", id: ORG_GLOBAL_SCOPE_ID };
