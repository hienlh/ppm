/**
 * The ledger (ppm/154 phase D5): every change to what PPM learned, with what stood before and after,
 * and an Undo on each lesson's newest change (`ppm-server/src/learn/ledger.rs`). ppm-rs only.
 */
import { lessonTargetLabel, type LessonTarget } from "./learn-items";

export type LedgerAction = "saved" | "removed" | "archived" | "restored";

export interface LedgerEntry {
  id: number;
  itemId: string;
  project: string;
  at: number;
  /** `auto`: PPM's own lane (auto-save, auto-archive); `person` otherwise. */
  by: "person" | "auto";
  action: LedgerAction;
  place: LessonTarget;
  /** Memory: `{memory, text}`; skill: `{file, text}` (a patch) or `{file, line}` (an add); rules: `{layer, line}`;
   * a lesson leaving force: `{lesson, ref, skill, patchOld}`. Null where nothing stood. */
  before: Record<string, unknown> | null;
  after: Record<string, unknown> | null;
  undoneAt: number | null;
  cue: string | null;
  canUndo: boolean;
}

const str = (v: unknown): string | null => (typeof v === "string" && v ? v : null);

function skillOf(e: LedgerEntry): string | null {
  return str(e.before?.skill) ?? str(e.after?.skill) ?? skillFromFile(str(e.after?.file) ?? str(e.before?.file));
}

/** `…/skills/deploy/SKILL.md` or `…/skills/deploy/references/ppm-lessons.md` → `deploy`. */
export function skillFromFile(file: string | null): string | null {
  const m = file?.match(/skills\/([^/]+)\/(?:SKILL\.md|references\/)/);
  return m ? m[1] : null;
}

/** One line saying what happened: "Saved to Skill: deploy", "PPM archived it from Memory (unused 30 days)". */
export function ledgerHeadline(e: LedgerEntry): string {
  const place = lessonTargetLabel(e.place, skillOf(e));
  const who = e.by === "auto" ? "PPM " : "";
  switch (e.action) {
    case "saved":
      if (e.place === "agent_rules" || e.place === "project_rules") return "Rules change approved: " + place;
      return (e.by === "auto" ? "PPM saved it to " : "Saved to ") + place;
    case "removed": return (who ? "PPM removed it from " : "Removed from ") + place;
    case "archived": return (who ? "PPM archived it from " : "Archived from ") + place + " (unused 30 days)";
    case "restored": return "Brought back to " + place;
  }
}

/** The text that stood before and after the change, either side null when there was none. */
export function ledgerDiff(e: LedgerEntry): { before: string | null; after: string | null } {
  const text = (v: Record<string, unknown> | null) => str(v?.text) ?? str(v?.line) ?? str(v?.lesson);
  return { before: text(e.before), after: text(e.after) };
}
