/**
 * What the AI is told about the agent org chart's tools. Both are listed only while the chart is
 * on (`sessionToolOnFor`), and both say plainly what needs the user and what does not.
 */
import { ORG_ICONS } from "../../shared/org.ts";
import {
  ORG_MEMBER_UPDATE_TOOL, ORG_PROPOSE_REASON_MAX, ORG_PROPOSE_SCOPES, ORG_RULES_PROPOSE_TOOL,
} from "../../shared/org-tools.ts";

export function orgSessionToolDefinitions() {
  return [
    {
      name: ORG_RULES_PROPOSE_TOOL,
      title: "Propose rules for the team",
      description:
        "Add a rule to one layer of the rules you are told in the \"PPM rules\" block. You may add caution on your own: "
        + "plain lines that only add a limit, a check or a duty (\"never push to main\") are checked once by PPM and, "
        + "when they only tighten, are in force from your next turn. Removing or changing a line, a heading, a comment, "
        + "an exception (\"except\", \"unless\", \"ignore\") or anything PPM cannot call a restriction is held: the user "
        + "gets a card and decides, and nothing changes until they approve it. The global layer is the user's alone and is "
        + "refused. You may write only: `project` (if you are the project's manager chat), `dept` (if you head that "
        + "department), `reports` (what you tell everyone who reports to you) and `self` (what you tell yourself). Say why "
        + "in `reason`; the user reads it. Do not propose the same rule again while a card waits.",
      inputSchema: {
        type: "object",
        properties: {
          scope: { type: "string", enum: [...ORG_PROPOSE_SCOPES], description: "Which of your layers. `global` is refused: only the user edits it." },
          department: { type: "string", description: "For `dept`: the department's name." },
          text: {
            type: "string",
            description: "The lines to add, one rule per line (with `mode: \"replace\"`, the whole new text of the layer). At most 16 KB; the project layer holds 16 KB, every other layer 4 KB.",
          },
          reason: { type: "string", description: `One sentence on why the rule is needed (at most ${ORG_PROPOSE_REASON_MAX} characters). Shown to the user.` },
          mode: {
            type: "string", enum: ["append", "replace"],
            description: "`append` (default): add `text` after the layer's rules in force. `replace`: `text` is the whole new layer; any line it drops or changes waits for the user.",
          },
        },
        required: ["scope", "text", "reason"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
    {
      name: ORG_MEMBER_UPDATE_TOOL,
      title: "Change an agent in the team",
      description:
        "Change an agent's title, icon, superior or department. It always asks the user first, on a card that shows the "
        + "change, whatever their settings say. You may change agents that report to you (directly or through others), and "
        + "your own title and icon; the PPM Assistant may change any agent. A superior must be an agent of the same "
        + "project, its manager chat or the PPM Assistant, and never a chain that loops. Give only the fields to change.",
      inputSchema: {
        type: "object",
        properties: {
          session: { type: "string", description: "The agent's session id." },
          title: { type: "string", description: "The new title, one line." },
          icon: { type: "string", enum: [...ORG_ICONS], description: "The new icon." },
          superior: {
            type: ["string", "null"],
            description: "The session id of the new superior; null to report to the project's manager (the PPM Assistant when it has none).",
          },
          department: {
            type: ["string", "null"],
            description: "The name of one of the project's departments; null to take the agent out of its department.",
          },
        },
        required: ["session"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
  ];
}
