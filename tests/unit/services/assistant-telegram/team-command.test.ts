/**
 * `/team` in the command table: offered in the menu and `/help` only while the agent org chart is
 * on, handed its argument, and answered when the bridge has no team view.
 */
import { describe, expect, it } from "bun:test";
import { BOT_COMMANDS, botCommands, helpText, parseCommand, runCommand } from "../../../../src/services/assistant-telegram/assistant-telegram-commands.ts";

describe("/team in the commands", () => {
  it("joins the menu after /cards only while the org chart is on", () => {
    expect(botCommands(false)).toEqual(BOT_COMMANDS);
    const names = botCommands(true).map((c) => c.command);
    expect(names).toContain("team");
    expect(names.indexOf("team")).toBe(names.indexOf("cards") + 1);
    expect(BOT_COMMANDS.map((c) => c.command)).not.toContain("team");
  });

  it("is in /help only while the org chart is on", () => {
    expect(helpText("PPM Assistant", false)).not.toContain("/team");
    expect(helpText("PPM Assistant", true)).toContain("/team —");
  });

  it("passes its project argument to the team view", async () => {
    const calls: string[] = [];
    const replies: string[] = [];
    const ctx = { chatId: "1", reply: (h: string) => { replies.push(h); }, switchCode: () => "", relayCard: () => {}, team: (a: string) => { calls.push(a); } };
    await runCommand(parseCommand("/team beta")!, ctx);
    await runCommand(parseCommand("/team@ppm_bot")!, ctx);
    expect(calls).toEqual(["beta", ""]);
    expect(replies).toEqual([]);
  });

  it("says so when the bridge has no team view", async () => {
    const replies: string[] = [];
    await runCommand(parseCommand("/team")!, { chatId: "1", reply: (h) => { replies.push(h); }, switchCode: () => "", relayCard: () => {} });
    expect(replies).toEqual(["The team view is not available here."]);
  });
});
