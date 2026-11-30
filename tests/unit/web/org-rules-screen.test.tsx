/**
 * The Rules screen against a stub server: the merged rules layer by layer with one running line
 * number and a badge on lines an AI added, a held change decided with the layer's address and hash,
 * the editor (it starts from the rules in force, shows what a save adds and removes, refuses past
 * the size limit, shows the server's refusal), the History page, and a request that opens straight
 * on a layer.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installGlobal, mount, uninstallDom, click, type Mounted } from "../../helpers/react-dom.tsx";
import type { OrgRulesLayerDetail, OrgRulesLayerView, OrgRulesMergedView } from "../../../src/shared/org-rules.ts";

installGlobal("MutationObserver", window.MutationObserver);
installGlobal("DocumentFragment", window.DocumentFragment);
installGlobal("CSS", { escape: (s: string) => s.replace(/[^\w-]/g, (c) => `\\${c}`) });
afterAll(uninstallDom);

const { act } = await import("react");
const { OrgRulesScreen } = await import("../../../src/web/components/org-rules/org-rules-screen");
const { orgRulesRequestOf } = await import("../../../src/web/components/org-rules/open-org-rules");

type Req = { method: string; url: string; body: unknown };
const realFetch = globalThis.fetch;
let requests: Req[] = [];
let routes: Array<(req: Req) => { status?: number; body: unknown } | undefined> = [];
const ok = (data: unknown) => ({ body: { ok: true, data } });
const fails = (status: number, error: string) => ({ status, body: { ok: false, error } });
const on = (method: string, prefix: string, answer: (req: Req) => { status?: number; body: unknown }) =>
  (req: Req) => (req.method === method && req.url.startsWith(prefix) ? answer(req) : undefined);
const sent = (method: string, prefix: string) => requests.filter((r) => r.method === method && r.url.startsWith(prefix)).map((r) => r.body);

const layer = (kind: OrgRulesLayerView["scope"]["kind"], id: string, over: Partial<OrgRulesLayerView> = {}): OrgRulesLayerView => ({
  scope: { kind, id }, label: kind === "reports" ? "From QL PPM" : kind[0]!.toUpperCase() + kind.slice(1), who: `who ${kind}`, edit: "You",
  approved: "", added: [], accepted: "", lines: 0, bytes: 0, held: null, lastChange: null, ...over,
});
const withText = (kind: OrgRulesLayerView["scope"]["kind"], id: string, approved: string, added: string[] = [], over: Partial<OrgRulesLayerView> = {}) =>
  layer(kind, id, { approved, added, accepted: [approved, ...added].join("\n"), lines: approved.split("\n").length + added.length, ...over });

function mergedView(layers: OrgRulesLayerView[]): OrgRulesMergedView {
  return {
    subject: { kind: "agent", sessionId: "chat-1", name: "QL Review", projectName: "ppm" },
    layers, text: "merged text", lines: layers.reduce((n, l) => n + l.lines, 0), bytes: 11,
  };
}
const HELD = { hash: "h".repeat(64), proposed: "- keep", added: ["- brand new"], removed: ["- dropped"] };
const LAYERS = [
  withText("global", "*", "- G1\n- G2"),
  withText("project", "/work/ppm", "- P1", ["- P-added"]),
  withText("reports", "mgr-1", "- keep\n- dropped", [], { held: HELD, lastChange: { at: 1, actor: "manager", change: "ai_proposed" } }),
  withText("self", "chat-1", "- S1"),
];
const detailOf = (l: OrgRulesLayerView, history: OrgRulesLayerDetail["history"] = []): OrgRulesLayerDetail => ({
  layer: l, history, receivers: { agents: 2, childChats: 1, names: ["QL Review", "Worker"] },
});

beforeEach(() => {
  requests = [];
  routes = [on("GET", "/api/org/rules/merged", () => ok({ view: mergedView(LAYERS) }))];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const req = { method: (init?.method ?? "GET").toUpperCase(), url: String(input), body: typeof init?.body === "string" ? JSON.parse(init.body) : undefined };
    requests.push(req);
    for (const route of routes) {
      const a = route(req);
      if (a) return new Response(JSON.stringify(a.body), { status: a.status ?? 200, headers: { "Content-Type": "application/json" } });
    }
    return new Response(JSON.stringify({ ok: false, error: `no stub for ${req.method} ${req.url}` }), { status: 599 });
  }) as typeof fetch;
});

let screen: Mounted | null = null;
afterEach(async () => {
  await screen?.unmount();
  screen = null;
  globalThis.fetch = realFetch;
});

async function settle(): Promise<void> {
  for (let i = 0; i < 8; i++) await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
}
const q = <T extends Element = HTMLElement>(sel: string) => document.body.querySelector(sel) as T | null;
const all = (sel: string) => [...document.body.querySelectorAll(sel)];
async function type(area: HTMLTextAreaElement, value: string): Promise<void> {
  await act(async () => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(area), "value")!.set!.call(area, value);
    area.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
const open = async (request: Parameters<typeof orgRulesRequestOf>[0] = { sessionId: "chat-1" }) => {
  screen = await mount(<OrgRulesScreen request={orgRulesRequestOf(request)} />);
  await settle();
};

describe("the merged rules", () => {
  it("shows the chat's layers in order with one running line number, and says how many lines it reads", async () => {
    await open();
    expect(q("[data-testid=org-rules-title]")?.textContent).toBe("Rules for QL Review");
    expect(q("[data-testid=org-rules-summary]")?.textContent).toContain("7 lines");
    expect(all("[data-testid=org-rules-section]").map((s) => s.getAttribute("data-layer"))).toEqual(["global", "project", "reports", "self"]);
    const numbers = all("[data-testid=org-rules-line]").map((l) => l.querySelector("span:nth-child(2)")?.textContent);
    expect(numbers).toEqual(["1", "2", "3", "4", "5", "6", "7"]);
    expect(requests[0]!.url).toBe("/api/org/rules/merged?session=chat-1");
  });

  it("badges a line an AI added until the user approves it, and only that line", async () => {
    await open();
    const added = all("[data-testid=org-rules-line][data-added]");
    expect(added).toHaveLength(1);
    expect(added[0]!.textContent).toContain("- P-added");
    expect(added[0]!.textContent).toContain("AI added · not approved");
  });

  it("asks for a project by name when no chat is named, and titles the page for the project", async () => {
    routes.unshift(on("GET", "/api/org/rules/merged", () => ok({ view: { ...mergedView(LAYERS.slice(0, 2)), subject: { kind: "project", sessionId: null, name: "ppm", projectName: "ppm" } } })));
    await open({ project: "ppm" });
    expect(requests[0]!.url).toBe("/api/org/rules/merged?project=ppm");
    expect(q("[data-testid=org-rules-title]")?.textContent).toBe("Rules of ppm");
    expect(q("[data-testid=org-rules-summary]")?.textContent).toContain("this project's agents read");
  });

  it("says why when the rules cannot be read, instead of an empty page", async () => {
    routes.unshift(on("GET", "/api/org/rules/merged", () => fails(409, "The agent org chart is turned off")));
    await open();
    expect(q("[data-testid=org-rules-state]")?.textContent).toContain("The agent org chart is turned off");
  });

  it("says so when no layer holds a rule", async () => {
    routes.unshift(on("GET", "/api/org/rules/merged", () => ok({ view: mergedView([layer("global", "*"), layer("self", "chat-1")]) })));
    await open();
    expect(q("[data-testid=org-rules-none]")).not.toBeNull();
  });
});

describe("a held change", () => {
  it("shows the lines it removes and adds, and Approve posts the layer's address and the held hash", async () => {
    routes.unshift(on("POST", "/api/org/rules/layer/decision", () => ok({ layer: LAYERS[2] })));
    await open();
    const held = q("[data-testid=org-rules-held]")!;
    expect(held.getAttribute("data-layer")).toBe("reports");
    expect(held.textContent).toContain("− - dropped");
    expect(held.textContent).toContain("+ - brand new");
    await click(q("[data-testid=org-rules-approve]"));
    await settle();
    expect(sent("POST", "/api/org/rules/layer/decision")).toEqual([{ kind: "reports", id: "mgr-1", action: "approve", hash: HELD.hash }]);
  });

  it("Keep rules posts a revert for the same change", async () => {
    routes.unshift(on("POST", "/api/org/rules/layer/decision", () => ok({ layer: LAYERS[2] })));
    await open();
    await click(q("[data-testid=org-rules-keep]"));
    await settle();
    expect(sent("POST", "/api/org/rules/layer/decision")).toEqual([{ kind: "reports", id: "mgr-1", action: "revert", hash: HELD.hash }]);
  });

  it("shows the server's refusal on the card when the change is no longer waiting", async () => {
    routes.unshift(on("POST", "/api/org/rules/layer/decision", () => fails(409, "That rules change is no longer waiting")));
    await open();
    await click(q("[data-testid=org-rules-approve]"));
    await settle();
    expect(q("[data-testid=org-rules-held]")?.textContent).toContain("That rules change is no longer waiting");
  });

  it("is absent when nothing waits", async () => {
    routes.unshift(on("GET", "/api/org/rules/merged", () => ok({ view: mergedView([LAYERS[0]!]) })));
    await open();
    expect(q("[data-testid=org-rules-held]")).toBeNull();
  });
});

describe("the editor", () => {
  const project = LAYERS[1]!;
  beforeEach(() => {
    routes.unshift(on("GET", "/api/org/rules/layer", () => ok({ detail: detailOf(project) })));
  });

  it("opens on a layer from its Edit button, starting from the rules in force with the added line in place", async () => {
    await open();
    await click(q("[data-testid=org-rules-section][data-layer=project] button"));
    await settle();
    const area = q<HTMLTextAreaElement>("[data-testid=org-rules-textarea]")!;
    expect(area.value).toBe("- P1\n- P-added");
    expect(requests.some((r) => r.url === `/api/org/rules/layer?kind=project&id=${encodeURIComponent("/work/ppm")}`)).toBe(true);
    expect(q("[data-testid=org-rules-editor]")?.textContent).toContain("2 agents and 1 child chat receive this layer");
    // Nothing to save before an edit.
    expect(q<HTMLButtonElement>("[data-testid=org-rules-save]")!.disabled).toBe(true);
  });

  it("shows what saving adds and removes, then saves with PUT and closes", async () => {
    routes.unshift(on("PUT", "/api/org/rules/layer", () => ok({ layer: project })));
    await open({ sessionId: "chat-1", layer: { kind: "project", id: "/work/ppm" } });
    await type(q<HTMLTextAreaElement>("[data-testid=org-rules-textarea]")!, "- P1\n- brand new line");
    const diff = q("[data-testid=org-rules-diff]")!.textContent!;
    expect(diff).toContain("+ - brand new line");
    expect(diff).toContain("− - P-added");
    await click(q("[data-testid=org-rules-save]"));
    await settle();
    expect(sent("PUT", "/api/org/rules/layer")).toEqual([{ kind: "project", id: "/work/ppm", text: "- P1\n- brand new line" }]);
    expect(q("[data-testid=org-rules-editor]")).toBeNull();
  });

  it("lets the project layer hold 16 KB but not more, and says so", async () => {
    await open({ sessionId: "chat-1", layer: { kind: "project", id: "/work/ppm" } });
    const area = q<HTMLTextAreaElement>("[data-testid=org-rules-textarea]")!;
    await type(area, "- x\n".repeat(2000));
    expect(q("[data-testid=org-rules-size]")?.textContent).toContain("of 16.0 KB");
    expect(q<HTMLButtonElement>("[data-testid=org-rules-save]")!.disabled).toBe(false);
    await type(area, "- x\n".repeat(5000));
    expect(q("[data-testid=org-rules-size]")?.textContent).toContain("too long");
    expect(q<HTMLButtonElement>("[data-testid=org-rules-save]")!.disabled).toBe(true);
  });

  it("lets a project layer that is already over 16 KB be shortened, but not grown", async () => {
    const big = withText("project", "/work/ppm", "- x\n".repeat(5000));
    routes.unshift(on("GET", "/api/org/rules/layer", () => ok({ detail: detailOf(big) })));
    await open({ sessionId: "chat-1", layer: { kind: "project", id: "/work/ppm" } });
    const area = q<HTMLTextAreaElement>("[data-testid=org-rules-textarea]")!;
    await type(area, "- x\n".repeat(4500));
    expect(q<HTMLButtonElement>("[data-testid=org-rules-save]")!.disabled).toBe(false);
    await type(area, "- x\n".repeat(5500));
    expect(q<HTMLButtonElement>("[data-testid=org-rules-save]")!.disabled).toBe(true);
  });

  it("keeps the editor open with the server's reason when the save is refused", async () => {
    routes.unshift(on("PUT", "/api/org/rules/layer", () => fails(400, "QL Review would be sent 32.4 KB of rules, over the 32.0 KB one chat receives.")));
    await open({ sessionId: "chat-1", layer: { kind: "project", id: "/work/ppm" } });
    await type(q<HTMLTextAreaElement>("[data-testid=org-rules-textarea]")!, "- changed");
    await click(q("[data-testid=org-rules-save]"));
    await settle();
    expect(q("[data-testid=org-rules-error]")?.textContent).toContain("over the 32.0 KB one chat receives");
    expect(q("[data-testid=org-rules-editor]")).not.toBeNull();
  });
});

describe("history", () => {
  it("lists the focused layer's changes newest first with who made them", async () => {
    const entries = [
      { id: 2, scope: project().scope, text: "- P1\n- P-added", change: "ai_added" as const, actor: "manager", at: 2_000 },
      { id: 1, scope: project().scope, text: "- P1", change: "user_edit" as const, actor: "user", at: 1_000 },
    ];
    routes.unshift(on("GET", "/api/org/rules/layer", () => ok({ detail: detailOf(project(), entries) })));
    await open();
    await click(q("[data-testid=org-rules-page-history]"));
    await settle();
    const rows = all("[data-testid=org-rules-history] li");
    expect(rows.map((r) => r.getAttribute("data-change"))).toEqual(["ai_added", "user_edit"]);
    expect(rows[1]!.textContent).toContain("Edited by you");
    expect(rows[1]!.textContent).toContain("by you");
    // The page follows the project layer by default.
    expect(requests.some((r) => r.url.startsWith("/api/org/rules/layer?kind=project"))).toBe(true);
  });

  function project() { return LAYERS[1]!; }
});

describe("the History page and a repeated request", () => {
  const project = () => LAYERS[1]!;
  const detailAnswer = (layerView: OrgRulesLayerView, text: string) =>
    on("GET", `/api/org/rules/layer?kind=${layerView.scope.kind}`, () => ok({
      detail: detailOf(layerView, [{ id: 1, scope: layerView.scope, text, change: "user_edit" as const, actor: "user", at: 1_000 }]),
    }));

  it("has no All chip, since it always shows one layer, and never shows the previous layer's entries under the next chip", async () => {
    routes.unshift(detailAnswer(project(), "- the project's text"));
    await open();
    await click(q("[data-testid=org-rules-page-history]"));
    await settle();
    const chips = all("[data-testid=org-rules-chips] button").map((b) => b.textContent ?? "");
    expect(chips.some((c) => c.startsWith("All"))).toBe(false);
    expect(q("[data-testid=org-rules-history]")?.textContent).toContain("1 lines");
    // A slow answer for the next layer: until it arrives the list is not the project's.
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const realFetch2 = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).startsWith("/api/org/rules/layer?kind=global")) await gate;
      return realFetch2(input, init);
    }) as typeof fetch;
    routes.unshift(detailAnswer(LAYERS[0]!, "- the global text"));
    await click(all("[data-testid=org-rules-chips] button").find((b) => b.textContent?.startsWith("Global")) as Element);
    await settle();
    expect(q("[data-testid=org-rules-history] pre, [data-testid=org-rules-history]")?.textContent ?? "").not.toContain("the project's text");
    release?.();
    await settle();
    expect(q("[data-testid=org-rules-history]")?.textContent).toContain("the global text");
    globalThis.fetch = realFetch2;
  });

  it("shows a refresh that fails while the rules are already on screen", async () => {
    await open();
    routes.unshift(on("GET", "/api/org/rules/merged", () => fails(409, "The agent org chart is turned off")));
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    await settle();
    expect(q("[data-testid=org-rules-refresh-error]")?.textContent).toContain("turned off");
    // What was on screen stays, so the reader still sees the rules they were looking at.
    expect(all("[data-testid=org-rules-section]").length).toBeGreaterThan(0);
  });

  it("starts over when it is asked again for the same thing: an open editor closes", async () => {
    routes.unshift(on("GET", "/api/org/rules/layer", () => ok({ detail: detailOf(project()) })));
    const request = orgRulesRequestOf({ sessionId: "chat-1", layer: { kind: "project", id: "/work/ppm" }, orgRulesRequest: 1 });
    screen = await mount(<OrgRulesScreen request={request} />);
    await settle();
    expect(q("[data-testid=org-rules-editor]")).not.toBeNull();
    // The user cancels nothing: they close the editor by choosing another page, then something asks again.
    await click(q("[data-testid=org-rules-page-history]"));
    await settle();
    expect(q("[data-testid=org-rules-editor]")).toBeNull();
    await screen.rerender(<OrgRulesScreen request={orgRulesRequestOf({ sessionId: "chat-1", layer: { kind: "project", id: "/work/ppm" }, orgRulesRequest: 2 })} />);
    await settle();
    expect(q("[data-testid=org-rules-editor]")).not.toBeNull();
    expect(q("[data-testid=org-rules-history]")).toBeNull();
  });
});
