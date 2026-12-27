/**
 * The browser card: one Allow covers the whole chat, and the card says for how long. There is no second, wider
 * answer: the Allow is the chat's however it is pressed.
 */
import { describe, expect, it } from "bun:test";
import { SESSION_COLLAB_APPROVAL, sessionCollabAnswersFor, sessionCollabApprovalInput, type SessionCollabBrowserApproval } from "../../src/shared/session-collab";
import { answerLabel, browserGrantHours } from "../../src/web/lib/session-collab-card-text";

const card: SessionCollabBrowserApproval = { kind: "browser", url: "https://example.com", grantHours: 4 };

describe("browser card answers", () => {
  it("offers one Allow and Deny, never allow_session", () => {
    expect(sessionCollabAnswersFor(card)).toEqual(["allow_once", "deny"]);
  });

  it("names the whole chat and the time on the Allow button", () => {
    expect(answerLabel(card, "allow_once")).toBe("Allow this chat for 4 hours");
    expect(answerLabel({ ...card, grantHours: 2 }, "allow_once")).toBe("Allow this chat for 2 hours");
    expect(answerLabel(card, "deny")).toBe("Deny");
  });

  it("falls back to the server's default hours when an older server sends none", () => {
    const old: SessionCollabBrowserApproval = { kind: "browser", url: null };
    expect(browserGrantHours(old)).toBe(4);
    expect(browserGrantHours({ grantHours: 0 })).toBe(4);
    expect(answerLabel(old, "allow_once")).toBe("Allow this chat for 4 hours");
  });

  it("is still read as a browser card", () => {
    expect(sessionCollabApprovalInput(SESSION_COLLAB_APPROVAL, card)?.kind).toBe("browser");
  });
});

describe("other cards keep their answers", () => {
  it("leaves create and escalation cards offering allow_session as before", () => {
    expect(sessionCollabAnswersFor("create")).toEqual(["allow_once", "allow_session", "deny"]);
    expect(sessionCollabAnswersFor("escalation")).toEqual(["allow_once", "allow_session", "deny"]);
    expect(sessionCollabAnswersFor("message")).toEqual(["allow_once", "deny"]);
  });
});
