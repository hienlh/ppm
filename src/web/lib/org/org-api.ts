/**
 * The chart's writes, one function per route of `/api/org`. Nothing here updates the screen: the
 * server answers a write and then announces `org:changed`, which the store reads again on — so
 * every device, this one included, sees one source of truth.
 */
import { api } from "@/lib/api-client";
import type { OrgIcon } from "../../../shared/org";

const BASE = "/api/org";
const enc = encodeURIComponent;

export interface AddMemberBody {
  project: string;
  sessionId: string;
  providerId?: string;
  title: string;
  icon?: OrgIcon;
  superiorSessionId?: string | null;
  departmentId?: string | null;
  /** The agent's own starting rules, one per line (at most 4 KB); in force at once as the user's. */
  rules?: string;
}

export interface CreateAgentBody {
  project: string;
  providerId: string;
  title: string;
  icon?: OrgIcon;
  superiorSessionId?: string | null;
  departmentId?: string | null;
  firstMessage?: string;
  rules?: string;
}

/** What `POST /agents` answers: the new chat, and whether its first message went out. */
export interface CreateAgentResult {
  sessionId: string;
  firstMessage: { sent: boolean; error?: string } | null;
}

export interface MemberPatch {
  title?: string;
  icon?: OrgIcon;
  superiorSessionId?: string | null;
  departmentId?: string | null;
}

export const addOrgMember = (body: AddMemberBody) => api.post<unknown>(`${BASE}/members`, body);
export const createOrgAgent = (body: CreateAgentBody) => api.post<CreateAgentResult>(`${BASE}/agents`, body);
export const patchOrgMember = (sessionId: string, patch: MemberPatch) => api.patch<unknown>(`${BASE}/members/${enc(sessionId)}`, patch);
export const archiveOrgMember = (sessionId: string) => api.post<unknown>(`${BASE}/members/${enc(sessionId)}/archive`);
export const restoreOrgMember = (sessionId: string) => api.post<unknown>(`${BASE}/members/${enc(sessionId)}/restore`);
export const removeOrgMember = (sessionId: string) => api.del(`${BASE}/members/${enc(sessionId)}`);

export const addOrgDepartment = (project: string, name: string, headSessionId?: string | null) =>
  api.post<unknown>(`${BASE}/departments`, { project, name, headSessionId });
export const patchOrgDepartment = (id: string, patch: { name?: string; headSessionId?: string | null }) =>
  api.patch<unknown>(`${BASE}/departments/${enc(id)}`, patch);
export const removeOrgDepartment = (id: string) => api.del(`${BASE}/departments/${enc(id)}`);

/** The message of a refused write (an `ApiError` carries the server's text), for a toast or a form. */
export const orgErrorText = (e: unknown): string => (e instanceof Error && e.message ? e.message : "Something went wrong");
