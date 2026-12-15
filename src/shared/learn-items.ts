/**
 * What PPM learned (ppm/154 phase B): a lesson the reviewer proposed after a rough run, kept
 * only when a person presses Save (`ppm-server/src/learn/`). ppm-rs only.
 */

export type LessonTarget = "skill" | "memory" | "agent_rules" | "project_rules";
export type LearnItemStatus = "proposed" | "blocked" | "adopted" | "rejected" | "retired" | "superseded";

export interface LintHit {
  code: "hidden" | "secret" | "override" | "loosen_checks" | "send_out" | "hard_limit";
  reason: string;
}

export interface LearnItem {
  id: string;
  project: string;
  scopeKind: "agent" | "project";
  scopeId: string;
  target: LessonTarget;
  /** `self:<chat>` or `project:<folder>` once saved to rules; the memory's id once saved there. */
  targetRef: string | null;
  cue: string | null;
  lesson: string | null;
  evidence: string | null;
  confidence: string | null;
  status: LearnItemStatus;
  lint: LintHit[] | null;
  cardId: string | null;
  /** Saved to rules and waiting for that change's card: the held change's hash. */
  baseRevision: string | null;
  adoptedRef: string | null;
  locked: boolean;
  sourceSession: string | null;
  sourceTurns: string[] | null;
  createdAt: number;
  decidedAt: number | null;
  retiredAt: number | null;
  retireReason: string | null;
  costUsd: number | null;
  /** A fix (phase D): the lesson in force it corrects, and that lesson's text. Saved, it takes that one's place. */
  replaces?: string | null;
  replacesLesson?: string | null;
  /** A lesson for a project skill (phase D): its name and SKILL.md. `patchOld`: the sentence a patch replaces there;
   * none for a lesson added to the skill's `references/ppm-lessons.md`. */
  skill?: string | null;
  skillPath?: string | null;
  patchOld?: string | null;
  /** The newest measured effect (phase C), absent before the first daily run. */
  effect?: LearnEffect;
}

export type EffectVerdict = "too_early" | "unused" | "confounded" | "helped" | "hurt" | "no_effect";

/** What PPM measured for a lesson in force: its runs before and since, SQL only (phase C). */
export interface LearnEffect {
  verdict: EffectVerdict;
  /** "Since Dec 15 · 23 runs · rough 31% → 12% · corrections 6 → 1 · probably helped". */
  line: string;
  computedAt: number;
  runsBefore: number;
  runsAfter: number;
  rateBefore: number | null;
  rateAfter: number | null;
  correctionsBefore: number;
  correctionsAfter: number;
  inPlay: number;
  runsSince: number;
}

/** The `retire` block of a retire card's payload: a lesson PPM thinks is not helping. */
export interface RetireCardData {
  verdict: EffectVerdict;
  line: string;
  lesson: string | null;
  target: LessonTarget;
}

/** How full the place a lesson would be kept is (`GET /api/learn/room`). */
export interface LessonRoom {
  cap: number;
  what: string;
  used: number;
  full: boolean;
  inForce: LearnItem[];
}

/** The `learn` block of a `lesson` card's payload. */
export interface LessonCardData {
  cue: string;
  lesson: string;
  evidence: string;
  confidence: string;
  /** The reviewer's pick, already narrowed to `targets`. */
  target: LessonTarget;
  /** Where this chat can keep it: memory always; its own rules only for an org agent; the skill it was learned for. */
  targets: LessonTarget[];
  status: "proposed" | "blocked";
  lint: LintHit[] | null;
  /** A fix: the lesson in force it corrects (phase D). */
  replaces?: string | null;
  replacesLesson?: string | null;
  /** A skill lesson (phase D): the skill, and for a patch the sentence it replaces. */
  skill?: string | null;
  patchOld?: string | null;
}

export interface LearnItemsView {
  items: LearnItem[];
  spend: { usd: number; calls: number; capUsd: number; maxCalls: number };
  settings: {
    scorecard: boolean; reflector: boolean; daily_usd: number; model: string; effects: boolean;
    /** Phase D5: offer lessons unused for 30 days for archive (on), and archive them without asking (off). */
    archive_offers?: boolean; auto_archive?: boolean;
  };
}

export const LESSON_TARGET_LABEL: Record<LessonTarget, string> = {
  skill: "The skill",
  memory: "Memory",
  agent_rules: "This agent's rules",
  project_rules: "Project rules",
};

/** A place's name, with the skill's own name for a skill lesson. */
export function lessonTargetLabel(target: LessonTarget, skill?: string | null): string {
  return target === "skill" && skill ? "Skill: " + skill : LESSON_TARGET_LABEL[target];
}

/** Where a proposal can be saved from the Learning list: a fix only where the lesson it corrects is, a patch only in
 * its skill, a skill lesson in its skill or memory (phase D); otherwise memory or the reviewer's pick. */
export function proposalTargets(item: Pick<LearnItem, "target" | "replaces" | "patchOld" | "skillPath">): LessonTarget[] {
  if (item.replaces) return [item.target];
  if (item.patchOld) return ["skill"];
  const out: LessonTarget[] = item.skillPath ? ["skill", "memory"] : ["memory"];
  if (!out.includes(item.target)) out.push(item.target);
  return out;
}

/** Saved to rules and still waiting for the person to approve that change. */
export function isHeld(item: Pick<LearnItem, "status" | "baseRevision" | "target">): boolean {
  return item.status === "proposed" && !!item.baseRevision && (item.target === "agent_rules" || item.target === "project_rules");
}

/** The Learning window's two lists: what waits on the person, and what is in force. */
export function splitItems(items: LearnItem[]): { proposals: LearnItem[]; learned: LearnItem[] } {
  return {
    proposals: items.filter((i) => i.status === "proposed" || i.status === "blocked"),
    learned: items.filter((i) => i.status === "adopted"),
  };
}
