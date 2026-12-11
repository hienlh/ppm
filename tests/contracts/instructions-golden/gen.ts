// Prints the byte length and sha256 of every Assistant instruction block TS builds, for `variants.json`.
// Run it inside a checkout of the reference (src/ of TS bf4c50172), with a scratch PPM_HOME:
//   git -C ~/Projects/ppm archive bf4c50172 src/services/assistant src/shared | tar -x -C <dir>
//   cp gen.ts <dir>/ && cd <dir> && PPM_HOME=$(mktemp -d) bun gen.ts > variants.json
// Then, until batch G (Console Host) is ported, delete from <dir>/src/services/assistant/assistant-instructions-ops.ts
// the bullet f04c72f11 added ("- Asked for the Remote Desktop link …", up to "- PPM's own settings and data"), and
// run gen.ts on that: ppm-rs has no `ppm_status` → `remoteDesktop` yet, so it does not tell the Assistant about it.
// The Rust test (`persona::tests::every_instruction_block_is_the_one_ts_builds`) builds the same variants from the
// same settings and compares length and hash.
import { createHash } from "node:crypto";
import {
  ASSISTANT_READ_TOOLS_SECTION,
  ASSISTANT_UI_SECTION,
  ASSISTANT_APPROVAL_SECTION,
  assistantUserMcpSection,
  buildAssistantInstructions,
} from "./src/services/assistant/assistant-instructions.ts";
import { ASSISTANT_OPS_SECTION } from "./src/services/assistant/assistant-instructions-ops.ts";
import { ASSISTANT_NOTEBOOK_SECTION } from "./src/services/assistant/assistant-instructions-notebook.ts";

const tools = [ASSISTANT_READ_TOOLS_SECTION, ASSISTANT_UI_SECTION, ASSISTANT_APPROVAL_SECTION, ASSISTANT_OPS_SECTION, ASSISTANT_NOTEBOOK_SECTION];
const persona = {
  name: "Mi",
  address_forms: [
    { user: "sếp", self: "em", when: "urgent" },
    { user: "anh", self: "", when: "" },
  ],
  soul: "Warm and sharp.\r\n\nDirect on risks. Final line.",
};
const userInstructions = "  Prefer concise answers.  ";
const mcp = assistantUserMcpSection(["slack"]);
const variants: Record<string, string> = {
  // The tool server absent: no tool sections at all.
  "no-tools-default": buildAssistantInstructions({}),
  "no-tools-act-on-own": buildAssistantInstructions({ actOnOwn: true }),
  "no-tools-full-persona-user-mcp": buildAssistantInstructions({ sections: [mcp], persona, userInstructions, fullMode: true }),
  // The tool server attached.
  "tools-default": buildAssistantInstructions({ sections: tools }),
  "tools-act-on-own": buildAssistantInstructions({ sections: tools, actOnOwn: true }),
  "tools-full": buildAssistantInstructions({ sections: tools, fullMode: true }),
  "tools-full-and-act-on-own": buildAssistantInstructions({ sections: tools, fullMode: true, actOnOwn: true }),
  "tools-act-on-own-persona-user-mcp": buildAssistantInstructions({ sections: [...tools, mcp], persona, userInstructions, actOnOwn: true }),
  "tools-full-persona-user-mcp": buildAssistantInstructions({ sections: [...tools, mcp], persona, userInstructions, fullMode: true }),
};
const out: Record<string, { bytes: number; sha256: string }> = {};
for (const [name, text] of Object.entries(variants)) {
  out[name] = { bytes: Buffer.byteLength(text), sha256: createHash("sha256").update(text).digest("hex") };
}
console.log(JSON.stringify(out, null, 2));
