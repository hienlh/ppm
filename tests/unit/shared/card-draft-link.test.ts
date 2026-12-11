/**
 * The draft's "to" line as a link: only an https URL with a host ever becomes one, the report's
 * `draft_link` wins, a URL written in the recipient is linked when there is none, and anything else
 * stays plain text.
 */
import { describe, expect, it } from "bun:test";
import { DRAFT_LINK_MAX, draftToParts, safeHttpsUrl } from "../../../src/shared/card-draft-link.ts";

const SLACK = "https://nxsys.slack.com/archives/C01ABCD/p1733900000123456?thread_ts=1733900000.123456";

describe("safeHttpsUrl", () => {
  it("takes an https URL and answers its parsed form", () => {
    expect(safeHttpsUrl(SLACK)).toBe(SLACK);
    expect(safeHttpsUrl("  https://github.com/hienlh/ppm/pull/301  ")).toBe("https://github.com/hienlh/ppm/pull/301");
    expect(safeHttpsUrl("HTTPS://Example.COM/a")).toBe("https://example.com/a");
  });

  it("refuses every other scheme, odd input, credentials and spaces", () => {
    for (const bad of [
      "javascript:alert(1)", "JaVaScRiPt:alert(1)", "data:text/html,<b>x</b>", "http://example.com", "ftp://example.com",
      "//example.com/a", "example.com/a", "NX-7074", "#culi-devs", "", "   ", "https://", "https://user:pw@example.com",
      "https://example.com/a b", `https://e.com/${"x".repeat(DRAFT_LINK_MAX)}`, 42, null, undefined, { href: SLACK },
    ]) expect(safeHttpsUrl(bad)).toBeNull();
  });
});

describe("draftToParts", () => {
  it("links the whole recipient to `draft_link`", () => {
    expect(draftToParts({ to: "#culi-devs thread", link: SLACK })).toEqual([{ text: "#culi-devs thread", href: SLACK }]);
  });

  it("links a URL written in the recipient when there is no `draft_link`, without the trailing punctuation", () => {
    expect(draftToParts({ to: "PR https://github.com/o/r/pull/7." })).toEqual([
      { text: "PR " }, { text: "https://github.com/o/r/pull/7", href: "https://github.com/o/r/pull/7" }, { text: "." },
    ]);
    expect(draftToParts({ to: SLACK })).toEqual([{ text: SLACK, href: SLACK }]);
  });

  it("falls back to the recipient's own URL when `draft_link` is not a safe one", () => {
    expect(draftToParts({ to: "Jira https://x.atlassian.net/browse/NX-1", link: "javascript:alert(1)" })).toEqual([
      { text: "Jira " }, { text: "https://x.atlassian.net/browse/NX-1", href: "https://x.atlassian.net/browse/NX-1" },
    ]);
  });

  it("keeps plain text when nothing is a safe https link", () => {
    expect(draftToParts({ to: "Jim" })).toEqual([{ text: "Jim" }]);
    expect(draftToParts({ to: "see http://example.com" })).toEqual([{ text: "see http://example.com" }]);
    expect(draftToParts({ to: "javascript:alert(1)" })).toEqual([{ text: "javascript:alert(1)" }]);
    expect(draftToParts({ to: "https://u:p@example.com/x" })).toEqual([{ text: "https://u:p@example.com/x" }]);
  });
});
