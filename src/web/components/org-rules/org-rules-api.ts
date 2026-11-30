/**
 * The Rules screen's calls to `/api/org/rules`. The server answers 409 while the agent org chart
 * is off, 400 for text past a size limit (with the reason) and 409 for a held change that is no
 * longer waiting; the screen shows the message as it is.
 */
import { api } from "@/lib/api-client";
import type { OrgRuleScope, OrgRulesLayerDetail, OrgRulesLayerView, OrgRulesMergedView } from "../../../shared/org-rules";

/** Who the screen is about: one chat, or a project when it names no chat. */
export interface OrgRulesSubjectQuery {
  sessionId?: string;
  project?: string;
}

const layerQuery = (scope: OrgRuleScope) => new URLSearchParams({ kind: scope.kind, id: scope.id }).toString();

export async function fetchMergedRules(subject: OrgRulesSubjectQuery, signal?: AbortSignal): Promise<OrgRulesMergedView> {
  const params = new URLSearchParams();
  if (subject.sessionId) params.set("session", subject.sessionId);
  else if (subject.project) params.set("project", subject.project);
  const { view } = await api.get<{ view: OrgRulesMergedView }>(`/api/org/rules/merged?${params}`, { signal });
  return view;
}

export async function fetchRulesLayer(scope: OrgRuleScope, signal?: AbortSignal): Promise<OrgRulesLayerDetail> {
  const { detail } = await api.get<{ detail: OrgRulesLayerDetail }>(`/api/org/rules/layer?${layerQuery(scope)}`, { signal });
  return detail;
}

export async function saveRulesLayer(scope: OrgRuleScope, text: string): Promise<OrgRulesLayerView> {
  const { layer } = await api.put<{ layer: OrgRulesLayerView }>("/api/org/rules/layer", { kind: scope.kind, id: scope.id, text });
  return layer;
}

export async function decideRulesLayer(scope: OrgRuleScope, action: "approve" | "revert", hash: string): Promise<OrgRulesLayerView> {
  const { layer } = await api.post<{ layer: OrgRulesLayerView }>("/api/org/rules/layer/decision", { kind: scope.kind, id: scope.id, action, hash });
  return layer;
}
