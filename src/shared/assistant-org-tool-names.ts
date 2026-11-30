/**
 * The PPM Assistant's read tool for the agent org chart, in the order `tools/list` gives it. Spread
 * into `ASSISTANT_TOOLS` (`assistant-tool-names.ts`); the definition and handler live in
 * `src/services/assistant-mcp/assistant-org-tools.ts`. It is offered only while the chart is on.
 * Changing an agent is `org_member_update` on PPM's session tools, which asks the user on a card.
 */
export const ORG_OVERVIEW_TOOL = "org_overview";

export const ORG_ASSISTANT_TOOLS = [ORG_OVERVIEW_TOOL] as const;
