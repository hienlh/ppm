/**
 * What the Assistant's cards say on Telegram: the title detail level keeps the body and the draft
 * off the phone and offers nothing that acts on them; "OK, send" only where the whole decision is
 * shown; "Approve change" only where the whole diff is; everything parses as Telegram HTML.
 */
import { describe, expect, it } from "bun:test";
import { formatManagerCard, cardEndLine } from "../../../src/services/assistant-telegram/assistant-telegram-card-kinds.ts";
import { cardOkOffered } from "../../../src/services/assistant-cards/card-ok-rule.ts";
import { pressedToast } from "../../../src/services/assistant-telegram/assistant-telegram-card-replies.ts";
import { parseTelegramHtml } from "../../helpers/fake-telegram-bot-api.ts";
import type { AssistantCard } from "../../../src/shared/assistant-cards.ts";

function card(over: Partial<AssistantCard>): AssistantCard {
  const base: AssistantCard = {
    id: "3f1c2a9e-5b7d-4e21-9a0c-7d1e2f3a4b5c", kind: "needs_decision", projectName: "nxsys", projectKey: "k", sessionId: "mgr",
    title: "Slack draft to Top", body: "Pension <wrong> in period 32 & 33.", status: "open", answer: null,
    provenance: "Written by the nxsys manager AI", createdAt: 1, updatedAt: 1,
    payload: { draft: { to: "#culi-devs", text: "Fix is in PR #1301 — staging this afternoon.", sha256: "a".repeat(64) } },
    ...over,
  };
  return cardOkOffered(base) ? { ...base, okOffered: true } : base;
}
const visible = (html: string) => {
  const parsed = parseTelegramHtml(html);
  if ("error" in parsed) throw new Error(parsed.error);
  return parsed.text;
};

describe("a needs-decision card on Telegram", () => {
  it("shows the label, provenance, body and quoted draft, with OK, send and the reply hint", () => {
    const f = formatManagerCard(card({}), "full");
    const text = visible(f.html);
    expect(text).toContain("Needs your decision · nxsys");
    expect(text).toContain("Written by the nxsys manager AI");
    expect(text).toContain("Pension <wrong> in period 32 & 33.");
    expect(text).toContain("Fix is in PR #1301");
    expect(text).toContain("Reply to this message to answer in your own words.");
    expect(f.buttons).toEqual([{ text: "OK, send", op: "ok" }]);
  });

  it("offers no OK for a 4000-character draft, and shows only a preview of it", () => {
    const f = formatManagerCard(card({ payload: { draft: { to: "x", text: "y".repeat(4000), sha256: "a".repeat(64) } } }), "full");
    expect(f.buttons).toEqual([]);
    expect(visible(f.html)).toContain("Too long to review here");
    expect(visible(f.html).length).toBeLessThan(4096);
  });

  it("at the title level shows no body or draft, and no OK", () => {
    const f = formatManagerCard(card({}), "title");
    const text = visible(f.html);
    expect(text).toContain("Slack draft to Top");
    expect(text).not.toContain("Pension");
    expect(text).not.toContain("PR #1301");
    expect(f.buttons).toEqual([]);
  });

  // The place the draft replies into opens from the To line (ppm/253).
  const draftWith = (to: string, link?: string) =>
    card({ payload: { draft: { to, text: "Fixed.", sha256: "a".repeat(64), ...(link ? { link } : {}) } } });
  const toLine = (html: string) => html.split("\n").find((l) => l.startsWith("<b>To:</b>"))!;

  it("links the To line to the draft's permalink, escaped for the attribute", () => {
    const link = "https://nxsys.slack.com/archives/C01/p17?thread_ts=1.2&cid=C01";
    const html = formatManagerCard(draftWith("#culi-devs <thread>", link), "full").html;
    expect(toLine(html)).toBe(`<b>To:</b> <a href="https://nxsys.slack.com/archives/C01/p17?thread_ts=1.2&amp;cid=C01">#culi-devs &lt;thread&gt;</a>`);
    expect(visible(html)).toContain("To: #culi-devs <thread>");
  });

  it("links a URL written in the recipient when there is no permalink", () => {
    const html = formatManagerCard(draftWith("PR https://github.com/o/r/pull/7"), "full").html;
    expect(toLine(html)).toBe(`<b>To:</b> PR <a href="https://github.com/o/r/pull/7">https://github.com/o/r/pull/7</a>`);
    visible(html);
  });

  it("never links javascript:, http or a recipient with no URL", () => {
    for (const [to, link] of [["#ops", "javascript:alert(1)"], ["see http://example.com", undefined], ["Jim", undefined]] as const) {
      const line = toLine(formatManagerCard(draftWith(to, link), "full").html);
      expect(line).not.toContain("<a ");
      expect(line).not.toContain("javascript");
    }
  });

  it("keeps a link whose address looks like a secret off Telegram", () => {
    const link = "https://hooks.slack.com/services/T/B/x?token=ghp_x";
    const line = toLine(formatManagerCard(draftWith("#ops", link), "full").html);
    expect(line).toBe("<b>To:</b> #ops");
  });

  it("says OK, not OK, send, when there is no draft", () => {
    expect(formatManagerCard(card({ payload: {} }), "full").buttons).toEqual([{ text: "OK", op: "ok" }]);
  });
});

describe("a card whose task was closed", () => {
  const closedTask = { aboutTask: { taskId: "t-530", ref: "Nxsys/530" }, taskClosed: { closedAs: "done" as const, at: 2 } };

  it("says so on a done report, which stays to be read (a card held overnight goes out with it)", () => {
    const text = visible(formatManagerCard(card({ kind: "done", title: "Fix shipped", payload: closedTask }), "full").html);
    expect(text).toContain("Task Nxsys/530 was closed (done).");
  });

  it("says so at the title level too, and not once the card has ended or the task is open", () => {
    expect(visible(formatManagerCard(card({ kind: "failed", payload: closedTask }), "title").html)).toContain("Task Nxsys/530 was closed");
    expect(visible(formatManagerCard(card({ kind: "done", status: "dismissed", payload: closedTask }), "full").html)).not.toContain("was closed");
    expect(visible(formatManagerCard(card({ kind: "done", payload: { aboutTask: closedTask.aboutTask } }), "full").html)).not.toContain("was closed");
  });

  it("never takes OK away from a decision: the line is not part of what the user decides on", () => {
    // Hidden characters are one character each to the 3500-character review limit but a longer
    // marker on Telegram, so the card reaches Telegram's room while it is still under that limit.
    const hidden = "​".repeat(60);
    let offeredSomewhere = false;
    let refusedSomewhere = false;
    // Across every body length up to the limit, so whichever one lands right at Telegram's room is tried.
    for (let n = 2400; n <= 3400; n++) {
      const draft = { to: "#culi-devs", text: `${"d".repeat(n)}${hidden}`, sha256: "a".repeat(64) };
      const open = cardOkOffered(card({ payload: { draft, aboutTask: closedTask.aboutTask } }) as AssistantCard);
      const closed = cardOkOffered(card({ payload: { draft, ...closedTask } }) as AssistantCard);
      expect({ n, closed }).toEqual({ n, closed: open });
      offeredSomewhere ||= open;
      refusedSomewhere ||= !open;
    }
    // The range crosses the point where the card stops fitting, or the loop proves nothing.
    expect(offeredSomewhere && refusedSomewhere).toBe(true);
  });
});

describe("a rules change on Telegram", () => {
  const rules = (added: string[], complete = true) => card({
    kind: "rules_change", provenance: null, body: "", title: "Rules change waiting",
    payload: {
      changes: [{ op: "remove", line: "Never push to main." }, ...added.map((line) => ({ op: "add" as const, line }))],
      ...(complete ? { rulesComplete: true } : {}), rulesHash: "f".repeat(64),
    },
  });

  it("offers Approve change only when the whole diff fits; Revert always", () => {
    expect(formatManagerCard(rules(["Push to main when green."]), "full").buttons.map((b) => b.op)).toEqual(["approve", "revert"]);
    expect(formatManagerCard(rules(["x".repeat(4000)]), "full").buttons.map((b) => b.op)).toEqual(["revert"]);
    expect(formatManagerCard(rules(["Push to main when green."]), "title").buttons.map((b) => b.op)).toEqual(["revert"]);
  });

  it("draws a removal as a removal, in file order", () => {
    const text = visible(formatManagerCard(rules(["Push to main when green."]), "full").html);
    expect(text).toContain("- Never push to main.\n+ Push to main when green.");
  });

  it("offers no Approve when the card does not hold the whole change, or holds nothing", () => {
    expect(formatManagerCard(rules(["Push to main when green."], false), "full").buttons.map((b) => b.op)).toEqual(["revert"]);
    const empty = card({ kind: "rules_change", provenance: null, body: "", title: "t", payload: { changes: [], rulesHash: "f".repeat(64) } });
    const f = formatManagerCard(empty, "full");
    expect(f.buttons.map((b) => b.op)).toEqual(["revert"]);
    expect(visible(f.html)).toContain("open it in PPM to see it whole and approve it");
  });

  it("links a change too long for the message to its card in PPM, which shows it whole", () => {
    const long = { ...rules(Array.from({ length: 60 }, (_, i) => `Rule ${i}`), false), id: "22222222-2222-2222-2222-222222222222", fileLinkBase: "https://ppm.example.com/" };
    const f = formatManagerCard(long, "full");
    expect(f.html).toContain('<a href="https://ppm.example.com/rules-change/22222222-2222-2222-2222-222222222222">Open the whole change in PPM</a>');
    expect(f.buttons.map((b) => b.op)).toEqual(["revert"]);
    // No address for PPM (no tunnel, no Tailscale): the note stays, with no dead link.
    expect(formatManagerCard({ ...long, fileLinkBase: null }, "full").html).not.toContain("<a href");
    // A change that fits is approved right there, with no link.
    expect(formatManagerCard({ ...rules(["Push to main when green."]), id: long.id, fileLinkBase: long.fileLinkBase }, "full").html).not.toContain("rules-change/");
  });

  it("offers no Approve when the change as shown would not fit one message", () => {
    // Each hidden character is shown as ⟨U+200B⟩: 30 raw characters become 270 shown.
    const hidden = Array.from({ length: 30 }, (_, i) => `Rule ${i}: ${"​".repeat(30)}`);
    const f = formatManagerCard(rules(hidden), "full");
    expect(f.buttons.map((b) => b.op)).toEqual(["revert"]);
    expect(visible(f.html).length).toBeLessThan(4096);
  });

  it("offers no Approve when part of the diff was hidden as a secret", () => {
    const f = formatManagerCard(rules(["Use key AKIAABCDEFGHIJKLMNOP for uploads."]), "full");
    expect(f.buttons.map((b) => b.op)).toEqual(["revert"]);
    expect(visible(f.html)).toContain("1 secret-looking value hidden");
  });
});

describe("the morning digest on Telegram", () => {
  const digest = (projects: NonNullable<AssistantCard["payload"]["projects"]>) => card({
    kind: "digest", projectName: null, projectKey: null, sessionId: null, body: "", title: "Morning digest · 3 projects, 2 items",
    provenance: "Put together by PPM; each item was written by that project's manager AI", payload: { date: "2026-11-10", projects },
  });

  it("lists each project's items, says who did not answer, and keeps a title-only project's items off the phone", () => {
    const f = formatManagerCard(digest([
      { name: "nxsys", state: "answered", items: ["OK the Slack draft <now>", "Release 2.14"] },
      { name: "pex", state: "no_answer", items: [] },
      { name: "tax", state: "answered", items: ["Client 4471 payslip wrong"], titleOnly: true },
    ]), "full");
    const text = visible(f.html);
    expect(text).toContain("Morning digest");
    expect(text).toContain("1. OK the Slack draft <now>");
    expect(text).toContain("2. Release 2.14");
    expect(text).toContain("No answer yet (busy)");
    expect(text).toContain("1 item; the details stay in PPM for this project.");
    expect(text).not.toContain("4471");
    expect(f.buttons).toEqual([]);
  });

  it("stays under Telegram's limit however many projects answered", () => {
    const many = Array.from({ length: 30 }, (_, i) => ({ name: `p${i}`, state: "answered" as const, items: Array(12).fill("x".repeat(200)) }));
    const text = visible(formatManagerCard(digest(many), "full").html);
    expect(text.length).toBeLessThan(4096);
    expect(text).toContain("The rest is on the card in PPM.");
  });
});

describe("the end of a card", () => {
  it("says how it ended", () => {
    expect(visible(cardEndLine(card({ status: "answered", answer: { by: "user", channel: "ppm", at: 1, note: "OK given in PPM" } })))).toBe("OK given in PPM");
    expect(visible(cardEndLine(card({ status: "gone" })))).toBe("No longer waiting.");
  });

  const AT = Date.UTC(2026, 11, 1, 13, 33, 12);
  const opts = { zone: "Asia/Saigon", now: AT + 60_000, detail: "full" as const };
  const choices = {
    options: [{ id: "tonight", label: "Ship tonight", description: "Merge and release tonight" }, { id: "wait", label: "Wait <review>" }],
  };

  it("says plainly which choice the user pressed, numbered as listed, with where and when", () => {
    const pressed = card({ status: "answered", payload: choices, answer: { by: "user", channel: "telegram", at: AT, choice: { id: "wait", label: "Wait <review>" }, note: "x" } });
    expect(visible(cardEndLine(pressed, opts))).toBe("✅ You chose: 2. Wait <review>\non Telegram · 20:33");
    // The list on the card marks it too.
    const listed = visible(formatManagerCard(pressed, "full").html);
    expect(listed).toContain("✅ 2. Wait <review>");
    expect(listed).not.toContain("✅ 1.");
  });

  it("says what an OK approved: sending the draft to its recipient, or the card's title", () => {
    const ok = card({ status: "answered", answer: { by: "user", channel: "ppm", at: AT - 86_400_000, ok: true, note: "OK given in PPM" } });
    expect(visible(cardEndLine(ok, opts))).toBe("✅ You gave your OK: send this draft to #culi-devs\nin PPM · 30 Nov 20:33");
    const noDraft = card({ status: "answered", payload: {}, answer: { by: "user", channel: "telegram", at: AT, ok: true } });
    expect(visible(cardEndLine(noDraft, opts))).toBe("✅ You gave your OK: Slack draft to Top\non Telegram · 20:33");
  });

  it("names no choice or recipient for a project that shows titles only on Telegram", () => {
    const pressed = card({ status: "answered", payload: choices, answer: { by: "user", channel: "ppm", at: AT, choice: { id: "tonight", label: "Ship tonight" } } });
    expect(visible(cardEndLine(pressed, { ...opts, detail: "title" }))).toBe("✅ You chose one of its choices\nin PPM · 20:33");
    const ok = card({ status: "answered", answer: { by: "user", channel: "ppm", at: AT, ok: true } });
    expect(visible(cardEndLine(ok, { ...opts, detail: "title" }))).toBe("✅ You gave your OK on its draft\nin PPM · 20:33");
  });

  it("names nothing when the caller does not say how much the project shows", () => {
    const pressed = card({ status: "answered", payload: choices, answer: { by: "user", channel: "ppm", at: AT, choice: { id: "tonight", label: "Ship tonight" } } });
    expect(visible(cardEndLine(pressed, { zone: "Asia/Saigon", now: AT }))).toBe("✅ You chose one of its choices\nin PPM · 20:33");
  });

  it("keeps the old ending for a reply, a dismissal and a press PPM undid", () => {
    expect(visible(cardEndLine(card({ status: "answered", answer: { by: "user", channel: "telegram", at: AT, note: "You replied on Telegram" } }), opts))).toBe("You replied on Telegram");
    expect(visible(cardEndLine(card({ status: "dismissed", answer: { by: "user", channel: "ppm", at: AT } }), opts))).toBe("Dismissed.");
  });
});

describe("the toast of a pressed button", () => {
  const answered = (answer: AssistantCard["answer"]) => card({ status: "answered", answer });
  it("names what was pressed before where it went", () => {
    expect(pressedToast(answered({ by: "user", channel: "telegram", at: 1, choice: { id: "a", label: "Ship\n tonight" } }), "Sent to the nxsys manager."))
      .toBe('You chose "Ship tonight". Sent to the nxsys manager.');
    expect(pressedToast(answered({ by: "user", channel: "telegram", at: 1, ok: true }), "Sent to the nxsys manager.")).toBe("You gave your OK. Sent to the nxsys manager.");
  });

  it("shows a label's hidden characters as its button did", () => {
    expect(pressedToast(answered({ by: "user", channel: "telegram", at: 1, choice: { id: "a", label: "Ship\u202e tonight" } }), "Sent."))
      .toBe('You chose "Ship⟨U+202E⟩ tonight". Sent.');
  });

  it("fits Telegram's 200 characters, keeping where it went whole", () => {
    const toast = pressedToast(answered({ by: "user", channel: "telegram", at: 1, choice: { id: "a", label: "x".repeat(300) } }), "Sent to the nxsys manager.");
    expect(toast.length).toBeLessThanOrEqual(200);
    expect(toast.endsWith('…". Sent to the nxsys manager.')).toBe(true);
  });
});
