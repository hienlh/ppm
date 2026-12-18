/**
 * `design_share_create`, `design_share_list` and `design_share_revoke` get a card like every PPM tool: a readable name,
 * one line read from the call and its answer (never the link's url, which is the secret), the running, done, failed and
 * stopped states, under Claude's name and Codex's. The answers below are what `ppm-server/src/design_share/tools.rs`
 * writes. The approval card the create tool waits on (`kind: "design_share"`) is checked too: it says what is given
 * out and where, and offers one answer at a time. It is also the coverage check for the tools: the server lists them,
 * the Settings → Tools switches exist, and each has a line of its own.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { CollabApprovalCard } = await import("../../src/web/components/chat/collab-approval-card");
const { ppmToolHasOwnLine, ppmToolIcon, ppmToolSummary } = await import("../../src/web/lib/ppm-tool-call");
const { PPM_TOOLS } = await import("../../src/shared/ppm-tools");
const { SESSION_SERVER_TOOLS, sessionCollabAnswersFor, sessionCollabApprovalInput } = await import("../../src/shared/session-collab");

const TOOLS = ["design_share_create", "design_share_list", "design_share_revoke"] as const;
const blocks = (text: string) => JSON.stringify([{ type: "text", text }]);
const link = (over: Record<string, unknown> = {}) => ({
  id: "ab12cd34ef56", design: "home", label: "Client review", snapshotId: "20261218-101500-a1b2", createdAt: 1, updatedAt: 1,
  expiresAt: 1_798_000_000_000, revokedAt: null, status: "active", path: "/s/SECRETCODE", url: "https://review.example.com/s/SECRETCODE", ...over,
});
const created = () => JSON.stringify({ ok: true, link: link(), message: "The user approved it." }, null, 2);
const listed = (n: number) => JSON.stringify({ ok: true, project: "demo", links: Array.from({ length: n }, () => link()) }, null, 2);
const revoked = () => JSON.stringify({ ok: true, design: "home", link: link({ status: "revoked", path: null, url: null }), message: "The link no longer opens." }, null, 2);

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

async function header(tool: string, input: unknown, result?: { output: string; isError?: boolean }, completed = false) {
  view = await mount(
    <ToolCard
      tool={{ type: "tool_use", tool, input, toolUseId: "t1" } as never}
      result={result ? ({ type: "tool_result", output: result.output, isError: result.isError ?? false, toolUseId: "t1" } as never) : undefined}
      completed={completed}
    />,
  );
  const c = view.container;
  return {
    summary: c.querySelector("[data-ppm-tool-summary]")?.textContent ?? null,
    stopped: !!c.querySelector("[data-ppm-tool-stopped]"),
    text: c.textContent ?? "",
  };
}

it("are tools the server lists, the Settings switches know and the session tool names carry, each with a line of its own", () => {
  const served = (JSON.parse(readFileSync("ppm-server/src/collab/tools.json", "utf8")) as Array<{ name: string }>).map((t) => t.name);
  const settings = readFileSync("src/web/components/settings/tools-settings-section.tsx", "utf8");
  for (const tool of TOOLS) {
    expect(served).toContain(tool);
    expect(PPM_TOOLS as readonly string[]).toContain(tool);
    expect(SESSION_SERVER_TOOLS as readonly string[]).toContain(tool);
    expect(settings).toContain(`${tool}: {`);
    expect(ppmToolHasOwnLine(tool)).toBe(true);
    expect(ppmToolIcon(`mcp__ppm-sessions__${tool}`)).toBe("design");
  }
});

it("a created link reads the design, its label and its expiry under Claude's name, and never shows the url", async () => {
  const h = await header("mcp__ppm-sessions__design_share_create", { design: "home", days: 30 }, { output: blocks(created()) });
  expect(h.summary).toContain("Shared design");
  expect(h.summary).toContain("home");
  expect(h.summary).toContain("Client review");
  expect(h.summary).toContain("until");
  expect(h.summary).not.toContain("SECRETCODE");
  expect(h.text).not.toContain("undefined");
});

it("a link made through Codex says the same, from the wrapped arguments", async () => {
  const h = await header(
    "ppm_sessions:design_share_create",
    { server: "ppm_sessions", tool: "design_share_create", arguments: { design: "home", days: 7 } },
    { output: created() },
  );
  expect(h.summary).toContain("Shared design");
  expect(h.summary).toContain("home");
});

it("lists count the links and revoking names the design and the link", () => {
  const list = ppmToolSummary("mcp__ppm-sessions__design_share_list", { design: "home" }, { output: blocks(listed(2)), isError: false });
  expect(list?.label).toBe("Listed share links");
  expect(list?.badge).toBe("2 links");
  const none = ppmToolSummary("mcp__ppm-sessions__design_share_list", {}, { output: blocks(listed(0)), isError: false });
  expect(none?.badge).toBe("0 links");
  const gone = ppmToolSummary("mcp__ppm-sessions__design_share_revoke", { id: "ab12cd34ef56" }, { output: blocks(revoked()), isError: false });
  expect(gone?.label).toBe("Revoked share link");
  expect(gone?.detail).toContain("home");
  expect(gone?.detail).toContain("ab12cd34ef56");
});

it("running, refused and stopped calls fall back to a line from the input, never 'undefined'", async () => {
  let h = await header("mcp__ppm-sessions__design_share_create", { design: "home", days: 30 });
  expect(h.summary).toContain("Share design");
  expect(h.summary).toContain("30 days");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__design_share_create", { design: "home", days: 30 }, {
    output: "The user said no, so nothing was done. Do not ask again in this turn.", isError: true,
  });
  expect(h.summary).toContain("Share design");
  expect(h.text).toContain("The user said no");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__design_share_revoke", { id: "ab12cd34ef56" }, undefined, true);
  expect(h.stopped).toBe(true);
  expect(h.text).not.toContain("undefined");
  await view!.unmount();
  h = await header("mcp__ppm-sessions__design_share_list", {}, { output: "something odd" });
  expect(h.summary).toContain("Listed share links");
  expect(h.text).not.toContain("undefined");
});

const card = {
  kind: "design_share", projectName: "demo", design: "home", days: 30, expiresAt: 1_798_000_000_000, snapshot: "current",
  label: "Client review", opensAt: "https://review.example.com", reviewOnly: true,
};

it("the approval card is recognised and answered once or not at all", () => {
  expect(sessionCollabApprovalInput("ppm:session_collab", card)).not.toBeNull();
  expect(sessionCollabApprovalInput("ppm:session_collab", { ...card, design: 3 })).toBeNull();
  expect(sessionCollabAnswersFor(card as never)).toEqual(["allow_once", "deny"]);
  expect(sessionCollabAnswersFor("design_share")).toEqual(["allow_once", "deny"]);
});

it("the approval card says what is given out, for how long and where it opens", async () => {
  view = await mount(<CollabApprovalCard requestId="r1" input={card as never} />);
  const text = view.container.textContent ?? "";
  expect(text).toContain("share the design home");
  expect(text).toContain("30 days");
  expect(text).toContain("https://review.example.com");
  expect(text).toContain("review-only address");
  expect(text).toContain("Client review");
  expect(text).not.toContain("undefined");
  expect(text).not.toContain("Allow for this session");
});

it("a card that opens at PPM's own address says so", async () => {
  view = await mount(<CollabApprovalCard requestId="r2" input={{ ...card, reviewOnly: false, days: 1, snapshot: "20261218-101500-a1b2", label: null } as never} />);
  const text = view.container.textContent ?? "";
  expect(text).toContain("1 day");
  expect(text).toContain("PPM's own public address");
  expect(text).toContain("20261218-101500-a1b2");
});
