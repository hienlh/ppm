import { describe, expect, it } from "bun:test";
import { ppmToolSummary } from "../../src/web/lib/ppm-tool-call";
import { approvalLabel } from "../../src/web/lib/settings-tool-call";
import { changeHowBadges } from "../../src/web/components/settings/assistant/assistant-settings-changes-view";

const input = {
  kind: "needs_decision",
  title: "Move the Assistant to London time?",
  options: [
    { id: "london", label: "Move all to London", does: "Both zones switch now.", effects: [
      { setting: "assistant.timezone", value: "Europe/London" },
      { setting: "assistant.timezone_secondary", value: "Asia/Saigon" },
    ] },
    { id: "keep", label: "Keep Saigon", does: "Nothing changes." },
  ],
};

describe("report_to_assistant with effects", () => {
  for (const name of ["mcp__ppm-sessions__report_to_assistant", "ppm_sessions:report_to_assistant"]) {
    it(`says how many settings a press changes (${name})`, () => {
      const done = ppmToolSummary(name, input, { output: JSON.stringify({ cardId: "c1", kind: "needs_decision" }), isError: false });
      expect(done?.label).toBe("Reported to Assistant");
      expect(done?.detail).toContain("a press changes 2 settings");
      // Running, failed and odd output still read the line from the input, never "undefined".
      const running = ppmToolSummary(name, input, { isError: false });
      expect(running?.detail).toContain("a press changes 2 settings");
      const failed = ppmToolSummary(name, input, { output: "`effects`: \"x\" is not a setting", isError: true });
      expect(failed?.detail ?? "").not.toContain("undefined");
    });
  }

  it("counts an OK card's effects, and says nothing when no button names a setting", () => {
    const ok = ppmToolSummary("mcp__ppm-sessions__report_to_assistant",
      { kind: "needs_decision", title: "Stop AI messages?", does: "Turns them off now.", effects: [{ setting: "assistant.ai_messaging_level", value: "off" }] },
      { isError: false });
    expect(ok?.detail).toContain("a press changes 1 setting");
    const plain = ppmToolSummary("mcp__ppm-sessions__report_to_assistant", { kind: "done", title: "Shipped" }, { isError: false });
    expect(plain?.detail ?? "").not.toContain("press changes");
    const odd = ppmToolSummary("mcp__ppm-sessions__report_to_assistant", { kind: "needs_decision", title: "x", options: [{ id: "a", effects: "nope" }, null] }, { isError: false });
    expect(odd?.detail ?? "").not.toContain("press changes");
  });
});

describe("a settings change the user's card press allowed", () => {
  it("is named on the tool card and in the settings history", () => {
    expect(approvalLabel("user_card")).toBe("Your choice on a manager's card");
    const badges = changeHowBadges({ origin: "ppm", approval: "user_card", undoes: null } as never);
    expect(badges.map((b) => b.label)).toContain("Your choice on a manager's card");
  });
});
