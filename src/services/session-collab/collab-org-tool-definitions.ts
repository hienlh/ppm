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
        "Change one layer of the rules you are told in the \"PPM rules\" block: add lines, or with `mode: \"replace\"` "
        + "rewrite the layer or delete lines. By default the whole change waits for the user's approval on a card (in PPM "
        + "and on Telegram) and nothing of it is in force until they approve it; the answer says so (`reason: "
        + "approval_required`), and you carry on under the rules you have. Only if the user turned that off in Settings is "
        + "the change in force from your next turn without asking, the user told on a card afterwards; then one part still "
        + "waits: in a layer other chats read (`project`, `dept`, `reports`), a NEW line that orders an action (\"before each "
        + "commit run X\", \"post a summary every day\"). The global layer is the user's alone and is "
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
            description: "`append` (default): add `text` after the layer's rules in force. `replace`: `text` is the whole new layer; lines it drops are deleted, so copy every line you mean to keep.",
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
        "Change an agent's title, icon, superior or department, or archive it (`archive: true`, alone). The change applies "
        + "at once, without asking; the user is told afterwards on a card that names your chat and shows each field as it "
        + "was and as it is, and they can change it back on the chart. You may change agents that report to you (directly "
        + "or through others), and your own title and icon; the PPM Assistant may change any agent. An agent cannot move or "
        + "archive itself. A superior must be an agent of the same project, its manager chat or the PPM Assistant, and "
        + "never a chain that loops. Give only the fields to change.",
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
          archive: {
            type: "boolean", enum: [true],
            description: "true to archive the agent: off the active team, its chat kept, those under it moved up to its superior. Give no other field with it.",
          },
        },
        required: ["session"],
        additionalProperties: false,
      },
      annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
    },
  ];
}
