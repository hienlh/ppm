import { VALID_PERMISSION_MODES } from "../../types/config.ts";
import { isValidDesignSlug } from "../design/design-slug.ts";
import type { CreateSessionResult, SessionCollabApprovalInput } from "../../shared/session-collab.ts";
import { textResult, type Json } from "../mcp-http-endpoint.ts";
import { effectivePermissionMode, projectFor, sanitizeTitle, type CollabCaller, type CollabEnv } from "./collab-context.ts";
import { deliverAndWait } from "./collab-deliver.ts";
import { createManagerSessionTool } from "./collab-create-manager.ts";
import { announceAgentCreated, becomeAgent, parseRole, roleStillFits, saveRoleRules, type BecameAgent, type RolePlan } from "./collab-create-role.ts";
import { jsonResult, noteAiTextRead, statusOf } from "./collab-status.ts";
import { collabTextTooLarge, MAX_COLLAB_TITLE_CHARS } from "./session-collab-tool.ts";
import { childPermissionMode, isChatPermissionMode, isModeRaise } from "../../shared/chat-permission-mode.ts";

/**
 * `create_session`: a new ordinary session, given a task by the caller.
 *
 * Refused outright past the depth limit or the running limit. A create holds one of the running
 * limit's slots from its check — taken in the same synchronous step, so creates arriving together
 * cannot all see one free slot — through the card and the creation, after which the created
 * session counts as running until its first turn ends.
 *
 * An ordinary session creates in its own project, at its own depth + 1, under its own permission
 * mode read from what it actually runs under; when PPM cannot tell what that is, nothing is created
 * — a child never falls back to the most permissive mode. A project that sets a mode for its new
 * chats changes that (`childPermissionMode`): the higher of the two. A card shown for such a child
 * says it gets more rights than its creator, and is answered once, never by a remembered rule.
 * Unless the user switched it off, they are asked first, and shown the whole task.
 *
 * The PPM Assistant names the project, and the chat it opens is set up as one the user opens
 * there: depth 0, not recorded as AI-created, the project's mode for new chats (else the
 * provider's default) and model unless a model is given. It always asks, and the card states the project and the mode. With `manager: true` it
 * asks to create the project's manager chat instead (`collab-create-manager.ts`).
 *
 * With `design: "<slug>"` the chat is a Design chat for that existing design, set up as the Design
 * tab sets one up (the stored slug is what gives every later turn the design instructions, the
 * design tool policy, `design_check` and the turn snapshot). It runs in the mode an ordinary child
 * would, never the provider default a Design tab would take. It cannot call the session tools itself; its answer is what a wait hands back.
 *
 * With `role: { title, icon?, department?, rules? }` the chat becomes an agent of the project's team
 * (`collab-create-role.ts`). That never asks, whatever Settings say, the PPM Assistant's create
 * included: the agent is made at once and the user is told after, on a note card that states the
 * whole role and names the chat that made it. (An unattended Assistant turn creates nothing at all:
 * `collab-caller-policy.ts`.)
 */

const isMode = (mode: string | null): mode is string =>
  !!mode && (VALID_PERMISSION_MODES as readonly string[]).includes(mode);

interface CreatePlan {
  title: string;
  task: string;
  providerId: "claude" | "codex";
  model: string | null;
  depth: number;
  permissionMode: string;
  wait: boolean;
  project: { name: string; path: string };
  /** A Design chat for this existing design. */
  design: { slug: string; title: string } | null;
  /** The chat becomes an agent. */
  role: RolePlan | null;
  /** Where the PPM Assistant's chat takes its mode from, as its card states it. */
  assistantModeSource: "project-default" | "provider-default";
  /** Set when the chat gets more rights than its creator (a Bypass project): the card is then always shown. */
  moreRightsThanCreator: { creatorMode: string } | null;
}

/** The design a create names, checked to exist in the project; a message for the AI when it cannot be used. */
async function designFor(
  env: CollabEnv, raw: unknown, providerId: string, project: { name: string; path: string },
): Promise<{ slug: string; title: string } | null | string> {
  if (raw === undefined) return null;
  if (!isValidDesignSlug(raw)) return "`design` must be a design's slug: the name of its folder under designs/.";
  if (!env.designOf || !env.providerRunsDesign) return "Design chats cannot be opened from here.";
  if (!env.providerRunsDesign(providerId)) return `${providerId} cannot run a Design chat; leave \`provider\` out or pick another.`;
  const found = await env.designOf(project.path, raw).catch(() => null);
  return found ?? `Project "${project.name}" has no design "${raw}". Create it first (\`ppm design create\`), then open its Design chat.`;
}

/** Sessions counted against the limit, other than `ownSlots` slots this create already holds. */
function runningLimitHit(env: CollabEnv, projectName: string, ownSlots: number): string | null {
  const max = env.settings().maxRunningSpawned;
  const used = env.runningSpawned(projectName).length + env.reservedSpawnSlots(projectName) - ownSlots;
  if (used < max) return null;
  return `${max} AI-created sessions of this project are already running, the most the user allows at once. `
    + "Wait for one to finish (session_status shows which), or do the work yourself.";
}

/** `manager: true`: the project's manager chat, checked here and created in `collab-create-manager.ts`. */
async function createManagerFromArgs(env: CollabEnv, caller: CollabCaller, args: Json, signal: AbortSignal): Promise<Json> {
  const title = args.title === undefined ? null : sanitizeTitle(args.title, MAX_COLLAB_TITLE_CHARS);
  if (args.title !== undefined && !title) return textResult("`title` must be a few words the user will see in the session list.", true);
  if (args.task !== undefined && typeof args.task !== "string") return textResult("`task` must be text.", true);
  const task = typeof args.task === "string" ? args.task : "";
  const tooLarge = collabTextTooLarge("task", task);
  if (tooLarge) return textResult(tooLarge, true);
  const project = projectFor(env, caller, args.project);
  if (typeof project === "string") return textResult(project, true);
  if (args.wait !== undefined && typeof args.wait !== "boolean") return textResult("`wait` must be true or false.", true);
  return createManagerSessionTool(env, caller, { title, task, project, provider: args.provider, model: args.model, wait: args.wait === true }, signal);
}

export async function createSessionTool(env: CollabEnv, caller: CollabCaller, args: Json, signal: AbortSignal): Promise<Json> {
  if (args.manager !== undefined && typeof args.manager !== "boolean") return textResult("`manager` must be true or false.", true);
  if (args.manager === true) {
    if (args.design !== undefined) return textResult("`design` and `manager` cannot go together.", true);
    if (args.role !== undefined) return textResult("`role` and `manager` cannot go together: an agent is an ordinary chat, a manager chat is made with `manager` alone.", true);
    return createManagerFromArgs(env, caller, args, signal);
  }
  const assistant = caller.kind === "assistant";
  const title = sanitizeTitle(args.title, MAX_COLLAB_TITLE_CHARS);
  if (!title) return textResult("`title` is required: a few words the user will see in the session list.", true);
  const task = typeof args.task === "string" ? args.task : "";
  if (!task.trim()) return textResult("`task` is required.", true);
  const tooLarge = collabTextTooLarge("task", task);
  if (tooLarge) return textResult(tooLarge, true);
  const project = projectFor(env, caller, args.project);
  if (typeof project === "string") return textResult(project, true);
  if (args.wait !== undefined && typeof args.wait !== "boolean") return textResult("`wait` must be true or false.", true);
  const providerId = args.provider ?? caller.providerId;
  if ((providerId !== "claude" && providerId !== "codex") || !env.providerExists(providerId)) {
    return textResult("`provider` must be claude or codex, and available in this PPM.", true);
  }
  if (args.model !== undefined && (typeof args.model !== "string" || !args.model.trim() || args.model.length > 100)) {
    return textResult("`model` must be a model name.", true);
  }
  if (args.role !== undefined && args.design !== undefined) return textResult("`role` and `design` cannot go together: an agent is an ordinary chat.", true);
  const design = await designFor(env, args.design, providerId, project);
  if (typeof design === "string") return textResult(design, true);
  const role = args.role === undefined ? null : parseRole(env, caller, project, args.role);
  if (typeof role === "string") return textResult(role, true);
  const callerModel = assistant ? null : env.live(caller.sessionId)?.model ?? env.storedModel(caller.sessionId);
  const model = typeof args.model === "string" ? args.model.trim() : providerId === caller.providerId ? callerModel : null;

  const settings = env.settings();
  const depth = assistant ? 0 : env.links.depthOf(caller.sessionId) + 1;
  if (depth > settings.maxDepth) {
    return textResult(`Sessions created by sessions may go ${settings.maxDepth} levels deep, and yours is already at that depth. Do the work yourself, or report back to the session that created yours.`, true);
  }
  // The Assistant's chat gets the mode a chat the user opens there gets; a session's, its own as the
  // project's mode for new chats allows (`childPermissionMode`). A project whose chats the user
  // allowed into Bypass once counts as a Bypass project for the two creators that may already move
  // any of its chats there without a card, the Assistant and the project's manager chat: their new
  // chats start in Bypass unless the project names a mode for new chats. An ordinary chat's child
  // never gets more from that approval than its creator has.
  const projectDefault = env.projectDefaultPermissionMode?.(project.path) ?? null;
  const configured = assistant ? env.providerDefaultPermissionMode(providerId) : null;
  const creatorMode = assistant ? null : effectivePermissionMode(env, caller.sessionId, caller.providerId);
  if (!assistant && !isChatPermissionMode(creatorMode)) {
    return textResult("PPM cannot tell which permission mode your session runs under, so it will not create a session that might get more rights than yours. The user can pick a mode for this chat and ask again.", true);
  }
  const callerIsManager = !assistant && (env.managers?.() ?? [])
    .some((m) => env.canonical(m.sessionId) === env.canonical(caller.sessionId) && m.projectPath === project.path);
  const bypassProject = (assistant || callerIsManager) && env.projectBypassAllowed?.(project.path) === true;
  const newChatMode = isChatPermissionMode(projectDefault) ? projectDefault : bypassProject ? "bypassPermissions" as const : null;
  const permissionMode: string = assistant
    ? (newChatMode ?? (isMode(configured) ? configured : "bypassPermissions"))
    : childPermissionMode(creatorMode as Parameters<typeof childPermissionMode>[0], newChatMode);
  const assistantModeSource = newChatMode ? "project-default" as const : "provider-default" as const;
  // The project's mode can give the child more than its creator has; a card shown says so.
  const moreRightsThanCreator = !assistant && creatorMode && isModeRaise(creatorMode, permissionMode) ? { creatorMode } : null;
  // Checked and reserved in one synchronous step: nothing may await between the two.
  const busy = runningLimitHit(env, project.name, 0);
  if (busy) return textResult(busy, true);
  const release = env.reserveSpawnSlot(project.name);
  try {
    return await createReserved(env, caller, {
      title, task, providerId: providerId as "claude" | "codex", model, depth, permissionMode, wait: args.wait === true, project, design, role,
      assistantModeSource, moreRightsThanCreator,
    }, release, signal);
  } finally {
    // Refused, failed or done: the slot goes back (a no-op once the created session took it over).
    release();
  }
}

async function createReserved(env: CollabEnv, caller: CollabCaller, plan: CreatePlan, releaseSlot: () => void, signal: AbortSignal): Promise<Json> {
  const { title, task, providerId, model, depth, permissionMode, project, design, role, moreRightsThanCreator } = plan;
  const assistant = caller.kind === "assistant";
  // An agent is made without asking (the user chose to be told after instead): no card, whatever Settings say.
  const asks = assistant || (env.settings().askBeforeCreate && !env.pairs.canCreateWithoutAsking(caller.sessionId));
  // A child the project's mode puts in Bypass above its creator is the project's first Bypass chat
  // until the user allows it once (the same one approval a chat raised to Bypass needs): it asks
  // whatever the create settings say, an agent included.
  const bypassUnallowed = !!moreRightsThanCreator && permissionMode === "bypassPermissions" && !env.projectBypassAllowed?.(project.path);
  if ((!role && asks) || bypassUnallowed) {
    const card: SessionCollabApprovalInput = {
      kind: "create", title, providerId, model, task, depth,
      ...(assistant ? { askedBy: "assistant" as const, projectName: project.name, permissionMode, modeSource: plan.assistantModeSource } : {}),
      ...(design ? { design: { slug: design.slug, title: design.title }, ...(assistant ? {} : { permissionMode }) } : {}),
      ...(moreRightsThanCreator ? { permissionMode, modeSource: "project-default" as const, moreRightsThanCreator } : {}),
    };
    const answer = await env.approve(caller.sessionId, card, signal);
    if (!answer.allowed) return textResult(`The session was not created. ${answer.message}`, true);
    if (answer.answer === "allow_session" && !assistant) env.pairs.setAllowCreate(caller.sessionId);
    if (bypassUnallowed) env.recordProjectBypassApproval?.(project.path);
    // Time passed while the user read the card; this create's own slot is still held.
    const nowBusy = runningLimitHit(env, project.name, 1);
    if (nowBusy) return textResult(nowBusy, true);
  }
  // The chart may have changed since the role was checked (another create took the last place).
  const unfit = role ? roleStillFits(env, project, role) : null;
  if (unfit) return textResult(unfit, true);
  if (signal.aborted) return textResult("The call was cancelled, so no session was created.", true);

  let childId: string;
  try {
    childId = env.canonical(await env.createSession(providerId, {
      projectName: project.name, projectPath: project.path, title, ...(assistant ? { asUserChat: true } : {}),
      ...(design ? { designSlug: design.slug } : {}),
    }));
  } catch (e) {
    return textResult(`The session could not be created: ${(e as Error).message}`, true);
  }
  // The created session now counts as starting, which takes over the slot this create held.
  env.markStarting(childId, project.name);
  releaseSlot();
  env.persistChild(childId, { title, permissionMode, model, projectName: project.name, projectPath: project.path });
  // An agent from its first moment, so its first turn already carries the team's rules. A chat whose
  // id may still change (a new Codex chat is renamed during its first turn) gets its own rules after.
  const agent: BecameAgent | null = role ? becomeAgent(env, { role, project }, childId, providerId, providerId === "claude") : null;
  // A Claude chat has its rules already (or a problem saving them); a Codex chat's are saved once its
  // id settles, below, and its note waits for that, so it never names rules that were not saved.
  if (role && agent?.ok && providerId === "claude") {
    announceAgentCreated(role, project, { sessionId: childId, providerId, permissionMode }, agent.problem ? "failed" : agent.rulesHeld ? "held" : "saved");
  }
  if (assistant) {
    // A chat the user allowed the Assistant to open is the user's chat, as if opened by hand: not
    // AI-created (so it notifies, and leaves the running limit once its first turn ends) and not
    // linked to the Assistant, whose chats belong to no project. Its first message names the sender.
    env.announceCreated({
      sessionId: childId, providerId, projectName: project.name, title, spawnedBy: null, depth: 0, createdAt: new Date().toISOString(),
    });
  } else {
    const childDepth = env.links.recordSpawn(childId, caller.sessionId);
    env.announceCreated({
      sessionId: childId, providerId, projectName: project.name, title,
      spawnedBy: caller.sessionId, parentTitle: env.title(caller.sessionId) || null, parentProviderId: caller.providerId,
      depth: childDepth, createdAt: new Date().toISOString(),
    });
    env.announceLinks(project.name, [caller.sessionId, childId]);
    env.pairs.record(caller.sessionId, childId);
  }

  // A turn reference points at the creator's turn in its project; the Assistant's chats are in none.
  const turnRef = assistant ? null : await env.currentTurnRef(caller).catch(() => null);
  const target = {
    sessionId: childId, providerId, title, projectName: project.name, projectPath: project.path, ...(design ? { design: true } : {}),
  };
  const out = await deliverAndWait(env, {
    caller, target, body: task, wait: plan.wait, signal, permissionMode, turnRefs: turnRef ? [turnRef] : null,
  });
  const rulesPending = !!role?.rules && !!agent?.ok && providerId !== "claude";
  if (!out.ok) {
    if (role && agent?.ok && providerId !== "claude") announceAgentCreated(role, project, { sessionId: childId, providerId, permissionMode }, "failed");
    const rules = rulesPending ? " Its rules were not saved yet: the user can write them on the Rules screen." : "";
    return textResult(`Session ${childId} ("${title}") was created, but its task was not delivered: ${out.message} Send it again with send_to_session.${rules}`, true);
  }
  env.nameInProvider(childId, providerId, title, project.path, out.clientMessageId);
  // The id the chat keeps, so the one the Assistant is told is the one its later news names.
  const settled = assistant || rulesPending ? env.settledSessionId?.(childId, providerId) : undefined;
  const sessionId = settled ? await settled.catch(() => childId) : childId;
  const rules = rulesPending && role ? saveRoleRules(env, role, sessionId) : null;
  if (role && agent?.ok && providerId !== "claude") {
    announceAgentCreated(role, project, { sessionId, providerId, permissionMode }, !rules || rules.problem ? "failed" : rules.rulesHeld ? "held" : "saved");
  }
  const problems = [agent?.problem, rules?.problem].filter((p): p is string => !!p);
  const result: CreateSessionResult & {
    project?: string; design?: string; agent?: { title: string; icon: string; department: string | null; reportsTo: string }; note?: string;
  } = {
    sessionId, title, providerId, model,
    status: statusOf(env, sessionId, providerId, caller.sessionId, !!out.reply),
    ...(out.reply ? { reply: out.reply } : {}),
    ...(assistant ? { project: project.name } : {}),
    ...(design ? { design: design.slug } : {}),
    ...(role && agent?.ok ? { agent: { title: role.title, icon: role.icon, department: role.departmentName, reportsTo: role.reportsTo } } : {}),
    ...(problems.length > 0 ? { note: problems.join(" ") } : {}),
  };
  noteAiTextRead(env, caller, [result.status], out.reply);
  return jsonResult(result);
}
