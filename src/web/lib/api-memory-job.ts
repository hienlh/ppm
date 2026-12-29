/** `/api/memory/job` (ppm-rs only): the daily job that keeps facts from finished chats. */
import { api } from "./api-client";

export interface MemoryJobConfig {
  enabled: boolean;
  /** Project names. Empty: nothing is read. */
  includedProjects: string[];
  /** Chat ids, or their first 8 characters or more. */
  excludedSessions: string[];
}

export interface MemoryJobProposal {
  id: number;
  project: string;
  name: string;
  body: string;
  quote: string | null;
  evidence: string | null;
  warnings: string[];
  status: "proposed" | "blocked" | "saving" | "saved" | "dismissed" | "undone";
}

export interface MemoryJobStatus {
  config: MemoryJobConfig;
  /** Why the job cannot run on this machine. */
  blocked: string | null;
  lastRun: { stopped: string | null; calls: number; proposed: number; saved: number; dropped: number; skipped: number } | null;
  lastDay: string | null;
  spentUsd: number;
  capUsd: number;
  capEntries: number;
  proposals: MemoryJobProposal[];
}

export type MemoryJobAction = "save" | "dismiss" | "undo";

export const getMemoryJob = () => api.get<MemoryJobStatus>("/api/memory/job");
export const saveMemoryJob = (config: MemoryJobConfig) => api.put<MemoryJobConfig>("/api/memory/job", config);
export const actOnProposal = (id: number, action: MemoryJobAction) => api.post(`/api/memory/job/proposals/${id}/${action}`);
export const actOnAllProposals = (action: "save" | "dismiss") => api.post(`/api/memory/job/all/${action}`);
