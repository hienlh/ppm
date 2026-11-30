/**
 * What happened to a project's manager rules, for whoever turns it into something the user sees
 * (the Assistant's cards). Emitted in-process, after the change is stored; a listener that throws
 * is logged and never fails the guard.
 */
import { createLogger } from "../logger.ts";

const log = createLogger("manager-rules");

interface Base {
  projectKey: string;
  projectName: string;
  /** The project's manager chat. */
  sessionId: string;
}

/** One changed line of a held change: added or removed, as written. */
export interface RulesChangeLine {
  op: "add" | "remove";
  line: string;
}

export type RulesHeldReason =
  | "existing_file" | "removed" | "structural" | "keyword" | "too_complex" | "too_large"
  | "relaxes_or_unclear" | "duty" | "check_failed" | "over_org_limit" | "hidden_characters" | "approval_required";

export type ManagerRulesEvent =
  /** The manager added lines PPM let through, quoted verbatim. */
  | (Base & { type: "rules_tightened"; lines: string[] })
  /** The user's own edit (Settings): never a decision, always said, so a write they did not make shows. */
  | (Base & { type: "rules_edited"; added: string[]; removed: string[]; fetchSite: string | null })
  /**
   * A change held for the user; once per distinct change. `lines` are the ones that held it;
   * `diff` is the whole change against the rules in force, in file order (what Settings shows),
   * or null when it cannot be shown line by line (too large to compare, or an empty file).
   * `note` is the reason an agent gave when it proposed the change itself (`org_rules_propose`).
   */
  | (Base & { type: "rules_loosen_pending"; hash: string; reason: RulesHeldReason; lines: string[]; diff: RulesChangeLine[] | null; detail?: string; note?: string })
  /** The file was missing and PPM wrote the rules in force back. */
  | (Base & { type: "rules_restored" })
  /** The file cannot be read as rules (a link, not a file, tracked by git…); the stored rules stay in force. */
  | (Base & { type: "rules_unreadable"; reason: string; message: string })
  /** A held change was approved or reverted. */
  | (Base & { type: "rules_decided"; action: "approve" | "revert"; hash: string })
  /**
   * The agent org chart was turned on: the project's rules are now one layer of every agent's rules
   * too. Said once per project, with how many lines and who they now reach.
   */
  | (Base & { type: "rules_apply_to_team"; lines: number; agents: number; childChats: number })
  /**
   * A layer of the org rules other than a managed project's was edited or decided by a request that
   * did not come from PPM's own page (no `sec-fetch-site: same-origin`: a script holding the token).
   * Said whatever the layer, so a write the user did not make is seen.
   */
  | { type: "rules_layer_foreign"; layer: string; action: "edit" | "approve" | "keep"; fetchSite: string | null; added: string[]; removed: string[] }
  /**
   * An AI changed a layer of rules through `org_rules_propose` (a managed project's layer too):
   * lines added, rewritten or deleted are in force already, said so the user sees it and can restore
   * an earlier version from the layer's history. `byChat` names the chat that wrote it; `note` is
   * its reason.
   */
  | {
    type: "rules_layer_changed"; layer: string; by: string; byChat: string; projectName: string | null; projectKey: string | null;
    added: string[]; removed: string[]; note?: string;
  }
  /**
   * A change to a layer other than a managed project's, held for the user (the project layer is
   * `rules_loosen_pending`). `scope` is what the card's buttons decide; `diff` and `reason` are as
   * in `rules_loosen_pending`.
   */
  | {
    type: "rules_layer_pending"; layer: string; by: string; projectName: string | null; projectKey: string | null;
    scope: { kind: string; id: string }; hash: string; reason: RulesHeldReason; lines: string[]; diff: RulesChangeLine[] | null; detail?: string; note?: string;
  }
  /**
   * A held change's card no longer has anything to decide: a newer proposal took its place, the
   * user wrote the layer themselves, or (`gone`) a decision named a change the layer no longer
   * holds. Closes the layer's open card for that hash.
   */
  | { type: "rules_change_withdrawn"; layer: string; hash: string; why: "replaced" | "edited" | "gone" }
  /** A held change of such a layer was approved or kept out, from any surface: its card is closed. */
  | { type: "rules_layer_decided"; layer: string; action: "approve" | "revert"; hash: string };

type Listener = (event: ManagerRulesEvent) => void;
const listeners = new Set<Listener>();

export const managerRulesEvents = {
  on(listener: Listener): () => void {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
  },
  emit(event: ManagerRulesEvent): void {
    log.info(`${event.type}${"sessionId" in event ? ` project=${event.projectName} session=${event.sessionId}` : ` layer=${event.layer}`}`
      + ("reason" in event ? ` reason=${event.reason}` : "")
      + ("hash" in event ? ` hash=${event.hash.slice(0, 12)}` : ""));
    for (const listener of listeners) {
      try {
        listener(event);
      } catch (e) {
        log.warn(`a ${event.type} listener failed: ${(e as Error).message}`);
      }
    }
  },
};
