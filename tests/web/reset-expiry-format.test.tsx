/**
 * How a free reset's expiry reads: a deadline with its time in the viewer's zone ("expires Dec 25,
 * 07:59 · 12h left"), counted in hours under 48 hours and never rounded up to a day, and the same
 * wording on the card, in the Use sheet and in Switch account.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

// The moment is drawn in the viewer's zone; pin it so the expected text is the same everywhere.
const ORIGINAL_TZ = process.env.TZ;
process.env.TZ = "UTC";
installDom();
const fmt = await import("../../src/web/components/settings/accounts/reset-expiry-format");
const { ResetRow, ResetsSection } = await import("../../src/web/components/settings/accounts/account-resets");
const { CodexResetCreditButton } = await import("../../src/web/components/settings/accounts/codex-reset-credit-button");

afterAll(() => {
  uninstallDom();
  if (ORIGINAL_TZ === undefined) delete process.env.TZ; else process.env.TZ = ORIGINAL_TZ;
});

const H = 3_600_000;
const NOW = Date.parse("2026-12-24T19:08:00Z");
const at = (ms: number) => new Date(NOW + ms).toISOString();

describe("formatResetExpiry", () => {
  it("13 hours left: the moment with its time, counted in hours, not '1 day'", () => {
    // The real case: 2026-12-25T07:59Z seen at 19:08 the evening before.
    expect(fmt.formatResetExpiry("2026-12-25T07:59:00Z", { now: NOW })).toBe("expires Dec 25, 07:59 · 12h left");
    expect(fmt.formatResetExpiry(at(13 * H), { now: NOW })).toBe("expires Dec 25, 08:08 · 13h left");
  });

  it("47h59m is still hours, rounded down", () => {
    expect(fmt.expiryLeft(at(47 * H + 59 * 60_000), NOW)).toBe("47h left");
    expect(fmt.formatResetExpiry(at(47 * H + 59 * 60_000), { now: NOW })).toContain("· 47h left");
  });

  it("48h switches to days", () => {
    expect(fmt.expiryLeft(at(48 * H), NOW)).toBe("2 days left");
    expect(fmt.expiryLeft(at(48 * H - 1), NOW)).toBe("47h left");
    expect(fmt.expiryLeft(at(71 * H), NOW)).toBe("2 days left");
  });

  it("75 days keeps the day count and, compact, only the date", () => {
    const iso = "2027-03-09T21:00:00Z";
    expect(fmt.expiryLeft(iso, NOW)).toBe("75 days left");
    expect(fmt.formatResetExpiry(iso, { now: NOW })).toBe("expires Mar 9, 2027, 21:00 · 75 days left");
    expect(fmt.formatResetExpiry(iso, { now: NOW, compact: true })).toBe("expires Mar 9, 2027 · 75 days left");
  });

  it("compact keeps the time under 48 hours", () => {
    expect(fmt.formatResetExpiry("2026-12-25T07:59:00Z", { now: NOW, compact: true })).toBe("expires Dec 25, 07:59 · 12h left");
  });

  it("draws the moment in the viewer's zone, and the year by that zone's calendar", () => {
    const iso = "2026-12-31T17:00:00Z"; // 17:00 UTC, already New Year's Day in Saigon
    const now = Date.parse("2026-12-24T19:08:00Z");
    try {
      process.env.TZ = "Asia/Saigon";
      expect(fmt.expiryMoment(iso, now)).toBe("Jan 1, 2027, 00:00");
      process.env.TZ = "America/Los_Angeles";
      expect(fmt.expiryMoment(iso, now)).toBe("Dec 31, 09:00");
      process.env.TZ = "UTC";
      expect(fmt.expiryMoment(iso, now)).toBe("Dec 31, 17:00");
    } finally {
      process.env.TZ = "UTC";
    }
    // Midnight reads 00:00, never 24:00.
    expect(fmt.expiryMoment("2026-12-25T00:00:00Z", now)).toBe("Dec 25, 00:00");
  });

  it("under an hour counts minutes, and the last seconds still say 1m", () => {
    expect(fmt.expiryLeft(at(42 * 60_000), NOW)).toBe("42m left");
    expect(fmt.expiryLeft(at(20_000), NOW)).toBe("1m left");
  });

  it("an expiry that has passed says so, with when", () => {
    expect(fmt.formatResetExpiry(at(-H), { now: NOW })).toBe("expired Dec 24, 18:08");
    expect(fmt.expiryLeft(at(-H), NOW)).toBe("Expired");
    expect(fmt.expiryLeft(at(0), NOW)).toBe("Expired");
  });

  it("no moment, or one that cannot be read, is 'No expiry'", () => {
    for (const v of [undefined, null, "", "not a date"]) expect(fmt.formatResetExpiry(v, { now: NOW })).toBe("No expiry");
    expect(fmt.expiryLeft("not a date", NOW)).toBeNull();
  });

  it("says 'expiry unknown' only when asked to, for a reset that has an expiry the reading lacks", () => {
    expect(fmt.formatResetExpiry(undefined, { now: NOW, unknown: true })).toBe("expiry unknown");
    expect(fmt.formatResetExpiry("not a date", { now: NOW, unknown: true })).toBe("expiry unknown");
    expect(fmt.formatResetExpiry(undefined, { now: NOW })).toBe("No expiry");
    expect(fmt.formatResetExpiry(at(13 * H), { now: NOW, unknown: true })).toContain("· 13h left");
  });

  it("warns within 7 days, and for an expiry already past", () => {
    expect(fmt.expiresSoon(at(13 * H), NOW)).toBe(true);
    expect(fmt.expiresSoon(at(7 * 24 * H), NOW)).toBe(true);
    expect(fmt.expiresSoon(at(7 * 24 * H + 1), NOW)).toBe(false);
    expect(fmt.expiresSoon("nope", NOW)).toBe(false);
  });
});

describe("the reset lines", () => {
  it("the card line and the sheet row read the same expiry", async () => {
    const soon = new Date(Date.now() + 12 * H + 30 * 60_000).toISOString();
    const far = new Date(Date.now() + 75 * 24 * H + H).toISOString();
    const card = await mount(
      <ResetsSection count={3} usable={false} onOpen={() => {}} lines={[
        { key: "full", title: "Full reset", expiresAt: soon },
        { key: "fable", title: "Fable reset", expiresAt: far },
        { key: "none", title: "Other" },
      ]} />,
    );
    const lines = Array.from(card.container.querySelectorAll('[data-testid="reset-line-expiry"]')).map((n) => n.textContent);
    expect(lines[0]).toBe(fmt.formatResetExpiry(soon, { compact: true }));
    expect(lines[0]).toMatch(/^expires .+ · 12h left$/);
    expect(lines[1]).toBe(fmt.formatResetExpiry(far, { compact: true }));
    expect(lines[1]).toMatch(/ · 75 days left$/);
    expect(lines[2]).toBe("No expiry");
    expect(card.container.textContent).not.toContain("1 day");
    await card.unmount();

    const row = await mount(<ResetRow title="Full reset" expiresAt={soon} action="Use reset" onUse={() => {}} />);
    const text = row.container.querySelector('[data-testid="reset-row-expiry"]')!.textContent!;
    expect(text).toBe(`E${fmt.formatResetExpiry(soon).slice(1)}`);
    expect(text).toMatch(/^Expires .+ · 12h left$/);
    await row.unmount();
  });

  it("a Codex reading that lists only the soonest credit: the others read 'expiry unknown', not 'No expiry'", async () => {
    const soon = new Date(Date.now() + 29 * H + 30 * 60_000).toISOString();
    const view = await mount(
      <CodexResetCreditButton
        account={{ id: "x", label: "Codex" }}
        usage={{ resetCredits: { available: 3, nextExpiresAt: soon, title: "Full reset", nextCreditId: "c1" } }}
        onDone={() => {}}
      />,
    );
    const lines = Array.from(view.container.querySelectorAll('[data-testid="reset-line-expiry"]')).map((n) => n.textContent);
    expect(lines).toEqual([fmt.formatResetExpiry(soon, { compact: true }), "expiry unknown", "expiry unknown"]);
    expect(view.container.textContent).not.toContain("No expiry");

    await view.unmount();

    // The Use sheet's rows read the same (the dialog itself needs a real browser; the row does not).
    const row = await mount(<ResetRow title="Full reset" expiryUnknown action="Use reset" onUse={() => {}} />);
    expect(row.container.querySelector('[data-testid="reset-row-expiry"]')!.textContent).toBe("Expiry unknown");
    await row.unmount();
  });
});
