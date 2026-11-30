/**
 * What `/team` shows: the list and the detail card as Telegram HTML, what a "title" project keeps
 * off the phone, that nothing a person wrote reaches Telegram unescaped, and the buttons.
 */
import { describe, expect, it } from "bun:test";
import type { InlineKeyboardButton } from "../../../../src/services/telegram/telegram-types.ts";
import type { OrgChatState, OrgMemberView, OrgProjectView, OrgView } from "../../../../src/shared/org.ts";
import { drawTeam, type TeamDeckView } from "../../../../src/services/assistant-telegram/assistant-telegram-team-draw.ts";
import { orgRuleLineCount } from "../../../../src/services/assistant-telegram/assistant-telegram-team-facts.ts";

function member(project: string, title: string, over: Partial<OrgMemberView> = {}): OrgMemberView {
  return {
    sessionId: `s-${title}`, providerId: "claude", projectName: project, title, icon: "bot", superiorSessionId: null, departmentId: null,
    createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
    chatTitle: `chat of ${title}`, state: "idle" as OrgChatState, schedules: 2,
    currentTask: { id: "t1", ref: `${project}/12`, title: "Fix the payroll bug" },
    reportsTo: { kind: "manager", sessionId: `mgr-${project}` },
    ...over,
  };
}
function project(name: string, members: OrgMemberView[], over: Partial<OrgProjectView> = {}): OrgProjectView {
  return {
    name, path: `/p/${name}`,
    manager: { sessionId: `mgr-${name}`, providerId: "claude", chatTitle: "manager chat", state: "working", schedules: 0, currentTask: null },
    departments: [], members, children: [], childCounts: {}, ...over,
  };
}
const view = (...projects: OrgProjectView[]): OrgView => ({ enabled: true, assistant: { sessionId: "asst" }, projects });
const key = (text: string, press: object): InlineKeyboardButton => ({ text, callback_data: JSON.stringify(press) });
const texts = (rows: InlineKeyboardButton[][]) => rows.map((r) => r.map((b) => b.text));
const list = (): TeamDeckView => ({ projectName: null, page: 0, detail: null });
const full = () => "full" as const;

describe("the list", () => {
  it("shows state icon, name, chat title and state per row, indented under who they report to", () => {
    const lead = member("alpha", "Lead", { state: "working" });
    const mail = member("alpha", "Mail", { state: "needs", reportsTo: { kind: "member", sessionId: lead.sessionId } });
    const { html } = drawTeam(list(), { view: view(project("alpha", [lead, mail], { childCounts: { [lead.sessionId]: 1 } })), detailOf: full, link: null }, key);
    const lines = html.split("\n");
    expect(lines[0]).toBe("👥 <b>Team</b>");
    expect(lines).toContain("<b>alpha</b>");
    expect(lines).toContain("1. 🟢 <b>Manager</b> · manager chat · working");
    expect(lines).toContain("└ 2. 🟢 <b>Lead</b> · chat of Lead · working · +1 chat");
    expect(lines).toContain("  └ 3. 🔴 <b>Mail</b> · chat of Mail · needs you");
    expect(lines.at(-1)).toBe("🟢 working · 🔴 needs you · ⚪ idle");
  });

  it("links each member's name to its chat in PPM, but only over a public https address", () => {
    const lead = member("alpha", "Lead", { state: "working" });
    const mail = member("alpha", "Mail");
    const rowLinks = new Map([
      [lead.sessionId, "https://ppm.example.com/project/alpha/chat/claude/s-Lead?x=1&y=2"],
      [mail.sessionId, "http://localhost:8080/project/alpha/chat/claude/s-Mail"],
    ]);
    const { html } = drawTeam(list(), { view: view(project("alpha", [lead, mail])), detailOf: full, link: null, rowLinks }, key);
    const lines = html.split("\n");
    expect(lines).toContain(`└ 2. 🟢 <a href="https://ppm.example.com/project/alpha/chat/claude/s-Lead?x=1&amp;y=2"><b>Lead</b></a> · chat of Lead · working`);
    // Telegram would refuse the whole message over a localhost link: the name stays plain.
    expect(lines).toContain("└ 3. ⚪ <b>Mail</b> · chat of Mail · idle");
    expect(html).not.toContain("localhost");
  });

  it("has a button per member, paging, filter chips and Refresh", () => {
    const members = Array.from({ length: 12 }, (_, i) => member("alpha", `Agent ${i + 1}`));
    const v = view(project("alpha", members), project("beta", [member("beta", "B1")]));
    const { html, rows } = drawTeam(list(), { view: v, detailOf: full, link: null }, key);
    expect(html.split("\n")[0]).toBe("👥 <b>Team</b> · 1 / 2");
    const t = texts(rows);
    expect(t[0]).toEqual(["🟢 Manager", "⚪ Agent 1"]);
    expect(t.flat().filter((x) => x.startsWith("⚪ Agent"))).toHaveLength(9);
    expect(t.slice(-3)).toEqual([["‹", "1 / 2", "›"], ["● All", "alpha", "beta"], ["↻ Refresh"]]);
  });

  it("shows the second page's numbering and clamps a page past the end", () => {
    const members = Array.from({ length: 12 }, (_, i) => member("alpha", `Agent ${i + 1}`));
    const deck: TeamDeckView = { projectName: "alpha", page: 7, detail: null };
    const drawn = drawTeam(deck, { view: view(project("alpha", members)), detailOf: full, link: null }, key);
    expect(drawn.view.page).toBe(1);
    expect(drawn.html).toContain("11. ⚪ <b>Agent 10</b>");
    expect(drawn.html).toContain("13. ⚪ <b>Agent 12</b>");
    expect(drawn.html).not.toContain("<b>Manager</b>");
  });

  it("says so when a filtered project has no one any more, and marks the filter", () => {
    const v = view(project("alpha", [member("alpha", "A")]), project("beta", [member("beta", "B")]));
    const gone = drawTeam({ projectName: "gone", page: 0, detail: null }, { view: v, detailOf: full, link: null }, key);
    expect(gone.html).toContain("No one is on this project's team yet.");
    const beta = drawTeam({ projectName: "beta", page: 0, detail: null }, { view: v, detailOf: full, link: null }, key);
    expect(texts(beta.rows).at(-2)).toEqual(["All", "alpha", "● beta"]);
    expect(beta.html).toContain("👥 <b>Team</b> · beta");
    expect(beta.html).not.toContain("<b>alpha</b>");
  });

  it("keeps the filter row with All while a filter is set, even when only one project has a team", () => {
    const one = view(project("alpha", [member("alpha", "A")]));
    const drawn = drawTeam({ projectName: "alpha", page: 0, detail: null }, { view: one, detailOf: full, link: null }, key);
    expect(texts(drawn.rows).at(-2)).toEqual(["All", "● alpha"]);
    expect(texts(drawTeam(list(), { view: one, detailOf: full, link: null }, key).rows).flat()).not.toContain("All");
  });

  it("shows the selected project's chip even past the first chips", () => {
    const many = view(...Array.from({ length: 14 }, (_, i) => project(`p${String(i).padStart(2, "0")}`, [member(`p${i}`, `M${i}`)])));
    const chips = texts(drawTeam({ projectName: "p13", page: 0, detail: null }, { view: many, detailOf: full, link: null }, key).rows).flat();
    expect(chips).toContain("● p13");
  });

  it("escapes what a person or an AI wrote and redacts secrets", () => {
    const evil = member("alpha", "<b>Bad</b> & co", { chatTitle: "x <script>alert(1)</script> sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789" });
    const { html } = drawTeam(list(), { view: view(project("alpha", [evil])), detailOf: full, link: null }, key);
    expect(html).toContain("&lt;b&gt;Bad&lt;/b&gt; &amp; co");
    expect(html).not.toContain("<script>");
    expect(html).not.toContain("sk-ant-api03");
  });
});

describe("a project set to Telegram detail \"title\"", () => {
  const v = view(project("secret", [member("secret", "Mail", { state: "working" })], { childCounts: { "s-Mail": 2 } }));
  const title = () => "title" as const;

  it("lists agent name and state only: no chat title", () => {
    const { html } = drawTeam(list(), { view: v, detailOf: title, link: null }, key);
    expect(html).toContain("2. 🟢 <b>Mail</b> · working · +2 chats");
    expect(html).not.toContain("chat of Mail");
    expect(html).not.toContain("manager chat");
  });

  it("keeps the task and the schedules off the detail card", () => {
    const { html } = drawTeam({ ...list(), detail: { sessionId: "s-Mail" } }, { view: v, detailOf: title, link: null }, key);
    expect(html).not.toContain("Fix the payroll bug");
    expect(html).not.toContain("Working on");
    expect(html).not.toContain("Schedules");
    expect(html).not.toContain("chat of Mail");
    expect(html).toContain("Reports to: Manager");
  });

  it("answers per project: a full project beside it still shows its details", () => {
    const both = view(project("secret", [member("secret", "S")]), project("open", [member("open", "O")]));
    const { html } = drawTeam(list(), { view: both, detailOf: (p) => (p === "secret" ? "title" : "full"), link: null }, key);
    expect(html).toContain("chat of O");
    expect(html).not.toContain("chat of S");
  });
});

describe("the detail card", () => {
  const lead = member("alpha", "Lead", { departmentId: "d1" });
  const v = view(project("alpha", [lead, member("alpha", "Mail", { reportsTo: { kind: "member", sessionId: lead.sessionId } })], {
    departments: [{ id: "d1", projectName: "alpha", name: "Support", headSessionId: null, createdAt: 1 }],
  }));
  const open = { projectName: null, page: 0, detail: { sessionId: "s-Mail" } };

  it("shows superior, department, current task, schedules and the rule-line count", () => {
    const { html } = drawTeam({ ...open, detail: { sessionId: "s-Lead" } }, { view: v, detailOf: full, link: null }, key);
    expect(html).toContain("Project: alpha");
    expect(html).toContain("Reports to: Manager");
    expect(html).toContain("Department: Support");
    expect(html).toContain("Working on: alpha/12 Fix the payroll bug");
    expect(html).toContain("Schedules: 2");
    expect(html).toContain(`Rules: ${orgRuleLineCount("s-Lead")} lines`);
    expect(drawTeam(open, { view: v, detailOf: full, link: null }, key).html).toContain("Reports to: Lead");
  });

  it("puts Open in PPM first as a button when it is a public link, else in the text", () => {
    const button = drawTeam(open, { view: v, detailOf: full, link: { button: { text: "Open in PPM", url: "https://ppm.example.com/x" } } }, key);
    expect(texts(button.rows)).toEqual([["Open in PPM"], ["‹ Back", "↻ Refresh"]]);
    const inline = drawTeam(open, { view: v, detailOf: full, link: { inline: "Open in PPM: http://localhost:8080/x" } }, key);
    expect(inline.html).toContain("Open in PPM: http://localhost:8080/x");
    expect(texts(inline.rows)).toEqual([["‹ Back", "↻ Refresh"]]);
  });

  it("goes back to the list with a word when the agent has left the team", () => {
    const drawn = drawTeam({ ...open, detail: { sessionId: "s-Gone" } }, { view: v, detailOf: full, link: null }, key);
    expect(drawn.view.detail).toBeNull();
    expect(drawn.html).toContain("That agent is no longer on the team.");
    expect(drawn.html).toContain("<b>Lead</b>");
  });

  it("reports 0 rule lines for a chat no rules reach", () => {
    expect(orgRuleLineCount("anything")).toBe(0);
  });
});
