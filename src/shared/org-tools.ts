/**
 * The AI's tools for the agent org chart, served on the session tools' server (`ppm-sessions`)
 * beside `create_session`, which also takes a `role` that makes the new chat an agent. They have no
 * Settings → Tools switch: the chart's own switch (`agent_org`, the tour's new-features step)
 * governs them, and while it is off they are left out of `tools/list` and a call is refused.
 *
 * `org_overview` is the PPM Assistant's own read tool (`/api/assistant-mcp`); its name is in
 * `assistant-org-tool-names.ts`.
 */

/** Proposes lines for one layer of the caller's rules. Never the global layer. */
export const ORG_RULES_PROPOSE_TOOL = "org_rules_propose";
/** Changes an agent's title, icon, superior or department; the user is told on a card afterwards. */
export const ORG_MEMBER_UPDATE_TOOL = "org_member_update";
/** Makes an existing chat an agent (title, icon, superior, department, starting rules); the user is told on a card. */
export const ORG_MEMBER_ADD_TOOL = "org_member_add";

export const ORG_SESSION_TOOLS = [ORG_RULES_PROPOSE_TOOL, ORG_MEMBER_UPDATE_TOOL, ORG_MEMBER_ADD_TOOL] as const;
export type OrgSessionTool = (typeof ORG_SESSION_TOOLS)[number];

export const isOrgSessionTool = (name: unknown): name is OrgSessionTool =>
  (ORG_SESSION_TOOLS as readonly unknown[]).includes(name);

/** What the AI is told when a chart tool is called while the chart is off. */
export const ORG_OFF_MESSAGE = "The agent org chart is turned off in PPM, so this did nothing. The user turns it on in the tour's new-features step.";

/** The layers an AI may propose lines for. `global` is the user's alone and is refused by name. */
export const ORG_PROPOSE_SCOPES = ["project", "dept", "reports", "self"] as const;
export type OrgProposeScope = (typeof ORG_PROPOSE_SCOPES)[number];

/** The longest reason an AI gives with a rules proposal; it is shown on the user's card. */
export const ORG_PROPOSE_REASON_MAX = 400;
/** The longest rules text one proposal carries, in UTF-8 bytes: the project layer holds at most 16 KB, any other 4 KB. */
export const ORG_PROPOSE_TEXT_MAX_BYTES = 16 * 1024;
/** The longest first rules text a new agent may be created with. */
export const ORG_ROLE_RULES_MAX_BYTES = 4 * 1024;
