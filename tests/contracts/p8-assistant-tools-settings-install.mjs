// Paired contract for the Assistant's `settings_install` and `settings_install_status` tools against the pinned TypeScript.
// Checks, step by step against the reference:
//  - gated behind `settings_tools` (refused with zero cards while off);
//  - `settings_get({})` advertises all four `installs` components;
//  - `settings_install_status` answers for every component (`whisper`, `language_server`, `database_driver`,
//    `webrtc_relay`) and refuses unknown components with zero cards;
//  - `settings_install` validates component, action, option, and already-uninstalled state with zero cards;
//  - Full-mode hard-limit negative check: in Full mode on a user-started turn, `settings_install` STILL shows an
//    approval card (`alwaysAsk`) for `whisper`, `webrtc_relay`, and `language_server`, and denying leaves state untouched.
import assert from "node:assert/strict";
import { assertNoCard, runPaired } from "./p8-assistant-tools-lib.mjs";

await runPaired("Assistant settings_install tools", async kit => {
  const { call, rec, mode, turn, tool, refusals } = kit;

  assert.equal(await mode("ask"), 200);
  // Ensure settings_tools starts off.
  assert.equal((await call("PUT", "/api/assistant/settings", { settings_tools: false }))[0], 200);

  // 1. While settings_tools is off, both tools refuse with zero cards.
  // Note: Claude defers tools that are not advertised in tools/list, so toggle on after verifying tools/list behavior
  // via settings_get/settings_install_status once enabled, or test toggling off mid-session on the same chat.
  const chatId = await kit.chat();
  assert.equal((await call("PUT", "/api/assistant/settings", { settings_tools: true }))[0], 200);

  // 2. `settings_get({})` advertises all four installable components.
  const rootGet = await turn(tool("settings_get", {}), () => { throw Error("settings_get must not ask"); }, () => {}, { chatId });
  assertNoCard(rootGet, "settings_get root");
  const rootJson = JSON.parse(rootGet.results[0]);
  assert.deepEqual(rootJson.installs, ["whisper", "language_server", "database_driver", "webrtc_relay", "tts"]);
  rec("settings_get lists installs", { installs: rootJson.installs });

  // 3. `settings_install_status` for whisper, webrtc_relay, language_server, database_driver, and unknown.
  const statusTurn = await turn(
    "seq " + JSON.stringify([
      ["settings_install_status", { component: "whisper" }],
      ["settings_install_status", { component: "webrtc_relay" }],
      ["settings_install_status", { component: "language_server" }],
      ["settings_install_status", { component: "database_driver" }],
      ["settings_install_status", { component: "bogus" }],
    ]),
    () => { throw Error("settings_install_status must not ask"); },
    () => {},
    { chatId },
  );
  assertNoCard(statusTurn, "settings_install_status");
  const whisperSt = JSON.parse(statusTurn.results[0]);
  const relaySt = JSON.parse(statusTurn.results[1]);
  const lspSt = JSON.parse(statusTurn.results[2]);
  const dbSt = JSON.parse(statusTurn.results[3]);
  rec("status: whisper and webrtc_relay", { whisper: whisperSt, webrtc_relay: relaySt });
  rec("status: language_server ids and shape", {
    component: lspSt.component,
    installed: lspSt.installed,
    running: lspSt.running,
    error: lspSt.error,
    optionIds: (lspSt.options ?? []).map(o => o.id),
  });
  // Rust bundles mysql_async/russh as built-in drivers whereas TS downloads npm mysql2/ssh2; compare structure & ids.
  rec("status: database_driver ids and bogus error", {
    component: dbSt.component,
    running: dbSt.running,
    error: dbSt.error,
    optionIds: (dbSt.options ?? []).map(o => o.id),
    bogus: statusTurn.results[4],
  });

  // 4. Validation refusals & unchanged uninstalls show zero cards.
  const firstModel = whisperSt.options[0].id;
  await refusals("install: validation and unchanged", "settings_install", [
    ["unknown component", { component: "bogus" }],
    ["bad action", { component: "webrtc_relay", action: "repair" }],
    ["null action", { component: "webrtc_relay", action: null }],
    ["missing whisper option", { component: "whisper" }],
    ["unknown whisper option", { component: "whisper", option: "not-a-model" }],
    ["missing language_server option", { component: "language_server" }],
    ["uninstall not-installed relay", { component: "webrtc_relay", action: "uninstall" }],
    ["uninstall not-installed whisper", { component: "whisper", action: "uninstall", option: firstModel }],
  ]);

  // 5. Full-mode hard-limit negative check: installs ALWAYS show a card even in Full mode.
  assert.equal(await mode("full"), 200);

  const whisperCard = await turn(
    tool("settings_install", { component: "whisper", option: firstModel }),
    () => false,
    () => {},
    { chatId },
  );
  assert.equal(whisperCard.cards.length, 1, "whisper install must still ask in Full mode");
  assert.equal(whisperCard.cards[0].tool, "settings_install");
  rec("full mode hard limit: whisper install still asks", whisperCard);

  const relayCard = await turn(
    tool("settings_install", { component: "webrtc_relay" }),
    () => false,
    () => {},
    { chatId },
  );
  assert.equal(relayCard.cards.length, 1, "webrtc_relay install must still ask in Full mode");
  assert.equal(relayCard.cards[0].tool, "settings_install");
  rec("full mode hard limit: webrtc_relay install still asks", relayCard);

  const notInstalledLsp = (lspSt.options ?? []).find(o => !o.installed);
  assert.ok(notInstalledLsp, "expected at least one uninstalled language server in sandbox");
  const lspCard = await turn(
    tool("settings_install", { component: "language_server", option: notInstalledLsp.id }),
    () => false,
    () => {},
    { chatId },
  );
  assert.equal(lspCard.cards.length, 1, "language_server install must still ask in Full mode");
  assert.equal(lspCard.cards[0].tool, "settings_install");
  rec("full mode hard limit: language_server install still asks", lspCard);

  // Confirm nothing started downloading after all three denials.
  const afterSt = await turn(
    "seq " + JSON.stringify([
      ["settings_install_status", { component: "whisper" }],
      ["settings_install_status", { component: "webrtc_relay" }],
    ]),
    () => { throw Error("status must not ask"); },
    () => {},
    { chatId },
  );
  assertNoCard(afterSt, "after denials");
  rec("status unchanged after denials", {
    whisper: JSON.parse(afterSt.results[0]),
    webrtc_relay: JSON.parse(afterSt.results[1]),
  });

  // 6. Turning `settings_tools` back off hides both tools from a new chat (matching `p8-settings-mcp.mjs`).
  assert.equal((await call("PUT", "/api/assistant/settings", { settings_tools: false }))[0], 200);
  const offTurn = await turn(
    "seq " + JSON.stringify([
      ["settings_install_status", { component: "webrtc_relay" }],
      ["settings_install", { component: "webrtc_relay" }],
    ]),
    () => { throw Error("switch off must not ask"); },
    () => {},
  );
  assertNoCard(offTurn, "settings_tools off");
  rec("settings_tools off hides both from new chat", offTurn.results);

  assert.equal(await mode("ask"), 200);
  return kit.log;
});
