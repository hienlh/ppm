/**
 * How a task tool reads the person a model names in `assignee`, `waiting_on` or `person`.
 *
 * The user who owns PPM is not a project member: they are `me` (`ME_MEMBER_ID`). Models kept
 * writing them some other way — their name, "the user" (which is how `ppm_task_get` shows them),
 * "user" — and members' names without their accents ("Thang" for "Thăng"), and each was refused
 * with a list of members that never says how to name the user. So the usual ways of saying "the
 * user" are read as `me`, a name matches without accents when only one member fits, and a miss
 * says what to write instead.
 */
import { ME_MEMBER_ID } from "../../../shared/ppm-tasks.ts";
import { clean } from "./ppm-task-tool-format.ts";

/** What a model writes for the user. "the user" is how the tools show them when reading a task. */
const USER_ALIASES = new Set([ME_MEMBER_ID, "you", "user", "the user", "owner", "the owner", "myself", "me (the user)"]);

/** A name compared without case, accents or extra spaces: "Thăng" and "thang" are the same. */
export function foldName(s: string): string {
  return s.normalize("NFD").replace(/\p{M}/gu, "").replace(/đ/gi, "d").toLowerCase().replace(/\s+/g, " ").trim();
}

/** Whether `raw` names the user who owns PPM. */
export function namesTheUser(raw: string): boolean {
  return USER_ALIASES.has(raw.trim().toLowerCase().replace(/\s+/g, " "));
}

/**
 * The members `raw` names: by id, else by name ignoring case, else by name ignoring accents
 * when that finds exactly one (two members who differ only by accents stay ambiguous).
 */
export function membersNamed<M extends { id: string; name: string }>(members: readonly M[], raw: string): M[] {
  const want = raw.trim();
  const byId = members.filter((m) => m.id === want);
  if (byId.length) return byId;
  const exact = members.filter((m) => m.name.trim().toLowerCase() === want.toLowerCase());
  if (exact.length) return exact;
  const folded = members.filter((m) => foldName(m.name) === foldName(want));
  return folded.length === 1 ? folded : [];
}

const LOOKS_LIKE_A_CHAT = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$|^(agent|ai|assistant|bot|chat|session|claude|codex|manager)$/i;

/** The refusal for a name that matches nobody: what to write for the user, and the members there are. */
export function noMemberMessage(raw: string, members: readonly { name: string }[], where = "this project"): string {
  const list = members.map((m) => clean(m.name, 100)).join(", ") || "none";
  const chat = LOOKS_LIKE_A_CHAT.test(raw.trim())
    ? " A task's person is a human; the chat doing the work is its `working_session`."
    : "";
  return `No member "${clean(raw, 100)}" in ${where}. The user who owns PPM is never in this list: name them \`me\`.${chat} `
    + `Members: ${list} (add someone else with ppm_task_project_update).`;
}
