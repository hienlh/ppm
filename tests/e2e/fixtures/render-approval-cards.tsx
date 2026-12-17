// Renders the approval cards to static HTML (real components, real classes) for approval-card-layout-e2e.mjs, which lays them out in
// a browser with the app's own stylesheet. Usage: bun render-approval-cards.tsx <out dir> <web dist dir>
import { mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { renderToStaticMarkup } from "react-dom/server";
import { ApprovalCard } from "../../../src/web/components/chat/approval-card";
import { ApprovalMirrorCard } from "../../../src/web/components/assistant/cards/approval-mirror-card";

const [out, dist] = [process.argv[2], process.argv[3]];
if (!out || !dist) throw new Error("usage: bun render-approval-cards.tsx <out dir> <web dist dir>");
mkdirSync(out, { recursive: true });

const KEY = "ai.codex_credits.account_pool.max_share_percent_per_account";
const WHY = "Spending limits decide who may spend what, so a change here always asks, even in Full mode, and PPM shows exactly what it will change before it does.";
const SETTINGS_FACTS = [
  { label: KEY, value: "30% → 0%" },
  { label: "Note", value: "Moves every account out of the shared pool and keeps the old split until the next reset on Monday." },
  { label: "Asks because", value: WHY, tone: "warning" as const },
  { label: "Details", value: `${WHY}\nSecond line of the same fact.\nThird line, to make the block taller than its cap.\n${"More words to read before the end. ".repeat(8)}` },
];
const noop = () => {};

const cases: Record<string, () => string> = {
  // The card in the report: a settings change, in the Assistant's chat.
  settings: () => renderToStaticMarkup(<ApprovalCard approval={{ requestId: "r1", tool: "mcp__ppm-assistant__settings_set", input: {}, summary: { headline: "Change a setting", facts: SETTINGS_FACTS } }} onRespond={noop} />),
  // Plain short labels: nothing to squeeze, nothing may change for the worse.
  short: () => renderToStaticMarkup(<ApprovalCard approval={{ requestId: "r2", tool: "x", input: {}, summary: { headline: "Run a query", facts: [{ label: "Connection", value: "nxsys-prod (read only)" }, { label: "Project", value: "ppm" }] } }} onRespond={noop} />),
  // An ordinary chat's shell call: the command and its facts.
  shell: () => renderToStaticMarkup(<ApprovalCard approval={{ requestId: "r3", tool: "Bash", input: { command: "bun test tests/unit", cwd: "C:\\Users\\someone\\Projects\\a-very-long-folder-name\\with-another-long-name\\and-one-more\\src", description: "Runs the unit tests of the whole project, which takes a few minutes" }, rule: { label: "bun test", project: true } }} onRespond={noop} />),
  // A card with a remember offer and hard limits in a narrow slot.
  limits: () => renderToStaticMarkup(<ApprovalCard approval={{ requestId: "r4", tool: "x", input: {}, hardLimits: [{ category: "message", reason: "It sends a message to a person" }] as never, summary: { headline: "Send a message", facts: [{ label: "Sends to chat", value: "A long chat title that goes on and on and does not fit anywhere" }, { label: "In mode", value: "Full" }] } }} onRespond={noop} />),
  // The Assistant's own mirror of a chat's approval, in the Waiting window.
  mirror: () => renderToStaticMarkup(<ApprovalMirrorCard card={{
    id: "c1", kind: "approval", title: "Change a setting", body: "", projectName: "alpha", projectKey: null, sessionId: "s1", status: "open", createdAt: 1, updatedAt: 1, answer: null, okOffered: true,
    payload: { requestId: "r5", deciding: { complete: true, title: "Change a setting", facts: SETTINGS_FACTS.slice(0, 3), text: "settings_set ai.codex_credits.account_pool.max_share_percent_per_account 0" } },
  } as never} />),
  // The old markup, as a control: this is what the report showed, and the e2e asserts the harness reproduces it.
  legacy: () => `<div class="rounded-lg border-2 border-warning/40 bg-warning/10 p-3 space-y-2" data-approval-request="legacy"><dl class="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-xs">${SETTINGS_FACTS.map((f) => `<div class="contents"><dt class="text-text-secondary">${f.label}</dt><dd class="text-text-primary break-words" data-fact-value>${f.value.replaceAll("\n", "<br>")}</dd></div>`).join("")}</dl><div class="flex flex-wrap gap-2"><button class="rounded px-2 py-1">Allow</button><button class="rounded px-2 py-1">Deny</button></div></div>`,
};

const css = readdirSync(join(dist, "assets")).filter((f) => f.endsWith(".css") && !f.startsWith("share") && !f.startsWith("file-icons")).map((f) => join(dist, "assets", f));
if (css.length === 0) throw new Error("no stylesheet in " + dist);
const index: string[] = [];
for (const [name, render] of Object.entries(cases)) {
  let body: string;
  try { body = render(); } catch (e) { console.log(`SKIP ${name}: ${(e as Error).message}`); continue; }
  const page = `<!doctype html><html><head><meta charset="utf-8">${css.map((c) => `<link rel="stylesheet" href="file:///${c.replaceAll("\\", "/")}">`).join("")}<style>body{margin:0;padding:12px;background:var(--color-background,#fff)}</style></head><body><div id="slot" style="width:__W__px">${body}</div></body></html>`;
  writeFileSync(join(out, `${name}.html`), page);
  index.push(name);
}
writeFileSync(join(out, "index.json"), JSON.stringify(index));
console.log("rendered " + index.join(", "));
