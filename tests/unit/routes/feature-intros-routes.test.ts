import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { Hono } from "hono";
import { configService } from "../../../src/services/config.service.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { createFeatureIntroRoutes } from "../../../src/server/routes/feature-intros.ts";
import { settingsRoutes } from "../../../src/server/routes/settings.ts";
import { forgetEveryChat, forgetFeatureIntroSettings } from "../../helpers/forget-feature-intro-settings.ts";
import {
  FEATURE_INTRO_SKIP_WINDOW_MS, FEATURE_INTROS, FEATURE_INTROS_CHANGED_EVENT, type FeatureIntroStates,
} from "../../../src/shared/feature-intros.ts";

const INTRO = FEATURE_INTROS[0]!;
/** The features introduced after this one, already answered, so only this one is asked here. */
const otherIntrosAnswered = (): FeatureIntroStates =>
  Object.fromEntries(FEATURE_INTROS.slice(1).map((i) => [i.id, { answer: "off" as const, skips: 0, via: "tour" as const }]));
let events: unknown[] = [];
const app = () => new Hono().route("/api/feature-intros", createFeatureIntroRoutes((e) => events.push(e))).route("/api/settings", settingsRoutes);
const post = (path: string, body?: unknown) => app().request(path, {
  method: "POST", headers: { "Content-Type": "application/json" }, ...(body !== undefined && { body: JSON.stringify(body) }),
});
const view = async () => ((await (await app().request("/api/feature-intros")).json()) as { data: Record<string, unknown> }).data;
const record = () => (configService.get("feature_intros") as FeatureIntroStates | undefined)?.[INTRO.id];
/** Moves the last counted skip back past the window, as if the next app open came a day later. */
function aDayLater(): void {
  const current = record()!;
  const lastSkipAt = new Date(Date.parse(current.lastSkipAt!) - FEATURE_INTRO_SKIP_WINDOW_MS - 1000).toISOString();
  configService.set("feature_intros", { ...configService.get("feature_intros"), [INTRO.id]: { ...current, lastSkipAt } });
}

beforeEach(() => {
  events = [];
  configService.set("feature_intros", otherIntrosAnswered());
  const { ppm_tools: _drop, ...rest } = configService.get("ai");
  configService.set("ai", rest);
  forgetEveryChat();
  // An install in use: a new one is given the recommended answers and never asked (tested below).
  getDb().run("INSERT INTO session_metadata (session_id) VALUES ('in-use')");
});
afterEach(() => {
  configService.set("feature_intros", {});
  forgetEveryChat();
});

describe("/api/feature-intros", () => {
  it("lists the pending feature with its copy and whether the install is in use", async () => {
    const data = await view();
    expect(data.pending).toEqual([JSON.parse(JSON.stringify(INTRO))]);
    expect(data.newInSettings).toEqual([]);
    expect(typeof data.isExistingUser).toBe("boolean");
  });

  it("records an answer, writes the six switches and tells every device", async () => {
    const res = await post(`/api/feature-intros/${INTRO.id}/answer`, { answer: "on" });
    expect(res.status).toBe(200);
    expect(configService.get("ai").ppm_tools).toEqual(Object.fromEntries(INTRO.tools.map((t) => [t, true])));
    expect(events).toEqual([{ type: FEATURE_INTROS_CHANGED_EVENT, change: "answer", id: INTRO.id, answer: "on" }]);
    expect((await view()).pending).toEqual([]);
  });

  it("rejects a bad answer and an unknown feature without broadcasting", async () => {
    for (const body of [{ answer: "yes" }, {}, null]) expect((await post(`/api/feature-intros/${INTRO.id}/answer`, body)).status).toBe(400);
    expect((await app().request(`/api/feature-intros/${INTRO.id}/answer`, { method: "POST", body: "not json" })).status).toBe(400);
    expect((await post("/api/feature-intros/nope/answer", { answer: "on" })).status).toBe(404);
    expect((await post("/api/feature-intros/nope/skip")).status).toBe(404);
    expect(events).toEqual([]);
    expect(configService.get("ai").ppm_tools).toBeUndefined();
  });

  it("turns the feature off after three skips on three days, marks it NEW in Settings until seen there", async () => {
    for (let n = 0; n < 3; n++) {
      if (n > 0) aDayLater();
      expect((await post(`/api/feature-intros/${INTRO.id}/skip`)).status).toBe(200);
    }
    expect(events).toHaveLength(3);
    const data = await view();
    expect(data.pending).toEqual([]);
    expect(data.newInSettings).toEqual([INTRO.id]);
    expect((await post(`/api/feature-intros/${INTRO.id}/seen-in-settings`)).status).toBe(200);
    expect((await view()).newInSettings).toEqual([]);
  });

  it("counts one skip for every tab and device closing the question in one sitting, and tells them all", async () => {
    for (let n = 0; n < 3; n++) expect((await post(`/api/feature-intros/${INTRO.id}/skip`)).status).toBe(200);
    expect(record()).toMatchObject({ answer: null, skips: 1 });
    expect((await view()).pending).toHaveLength(1);
    // Every close is announced, so the tabs still showing the question hide it without a skip.
    expect(events).toEqual(Array(3).fill({ type: FEATURE_INTROS_CHANGED_EVENT, change: "skip", id: INTRO.id, answer: null }));
  });

  it("leaves a feature already decided alone when a late answer arrives, and announces nothing", async () => {
    // Decided one tool at a time in Settings on one device…
    await app().request("/api/settings/ai", {
      method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ ppm_tools: { send_to_session: true } }),
    });
    const decided = configService.get("ai").ppm_tools;
    events = [];
    // …then a device that missed it presses Turn off.
    const res = await post(`/api/feature-intros/${INTRO.id}/answer`, { answer: "off" });
    expect(res.status).toBe(200);
    expect(((await res.json()) as { data: unknown }).data).toMatchObject({ answer: "on", via: "settings" });
    expect(configService.get("ai").ppm_tools).toEqual(decided);
    expect(events).toEqual([]);
  });

  it("settles the question when one of its switches is saved in Settings, without flipping the others", async () => {
    const res = await app().request("/api/settings/ai", {
      method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ ppm_tools: { create_session: true } }),
    });
    expect(res.status).toBe(200);
    expect(configService.get("ai").ppm_tools).toEqual({
      search_sessions: false, list_session_turns: false, read_session_turns: false,
      create_session: true, send_to_session: false, session_status: false, design_screenshot: false,
    });
    expect((await view()).pending).toEqual([]);
    expect(record()).toMatchObject({ answer: "on", via: "settings" });
  });

  it("records a switch saved outside the settings route on the next read and tells every device once", async () => {
    // Written straight to the config, as `ppm config set` or an older build would: no route saw it.
    configService.set("ai", { ...configService.get("ai"), ppm_tools: { search_sessions: false } });
    expect((await view()).pending).toEqual([]);
    expect(events).toEqual([{ type: FEATURE_INTROS_CHANGED_EVENT, change: "settings" }]);
    expect(record()).toMatchObject({ answer: "off", via: "settings" });
    // Every device reloads on that event; already recorded, the reads announce nothing more.
    await view();
    await view();
    expect(events).toHaveLength(1);
  });

  it("announces nothing on a read that changes nothing", async () => {
    await view();
    expect(events).toEqual([]);
  });
});

describe("/api/feature-intros on a new install (no chat yet)", () => {
  beforeEach(() => {
    forgetEveryChat();
    configService.set("feature_intros", {});
    forgetFeatureIntroSettings();
  });
  afterEach(forgetFeatureIntroSettings);

  it("asks nothing: the first read gives every feature its recommended answer and tells every device once", async () => {
    const data = await view();
    expect(data.pending).toEqual([]);
    expect(data.isExistingUser).toBe(false);
    expect(events).toEqual([{ type: FEATURE_INTROS_CHANGED_EVENT, change: "install" }]);
    const states = configService.get("feature_intros") as FeatureIntroStates;
    for (const intro of FEATURE_INTROS) expect(states[intro.id]).toMatchObject({ answer: intro.recommended, via: "install" });
    // Every feature is NEW in Settings, with the answer it was given, until Settings is opened.
    expect(data.newInSettings).toEqual(FEATURE_INTROS.map((i) => i.id));
    expect(data.newInSettingsAnswers).toEqual(Object.fromEntries(FEATURE_INTROS.map((i) => [i.id, i.recommended])));
    await view();
    expect(events).toHaveLength(1);
  });

  it("does nothing for an install whose chats were all deleted, after a restart too", async () => {
    // Used: a chat was recorded and one feature put off once; then every chat was deleted.
    getDb().run("INSERT INTO session_metadata (session_id) VALUES ('deleted-later')");
    configService.set("feature_intros", { [INTRO.id]: { answer: null, skips: 1, lastSkipAt: new Date().toISOString() } });
    getDb().run("DELETE FROM session_metadata");
    const before = JSON.stringify(configService.get("feature_intros"));
    const data = await view();
    expect(JSON.stringify(configService.get("feature_intros"))).toBe(before);
    expect(configService.get("ai").ppm_tools).toBeUndefined();
    expect(data.isExistingUser).toBe(true);
    expect((data.pending as Array<{ id: string }>).length).toBeGreaterThan(0);
    expect(events).toEqual([]);
  });
});

describe("/api/feature-intros: the one screen", () => {
  const ids = () => FEATURE_INTROS.slice(0, 3).map((i) => i.id);
  beforeEach(() => configService.set("feature_intros", {}));

  it("saves every switch on the screen in one request and tells every device once", async () => {
    const [a, b, c] = ids();
    const res = await post("/api/feature-intros/answers", { answers: { [a!]: "on", [b!]: "off", [c!]: "on" } });
    expect(res.status).toBe(200);
    const states = configService.get("feature_intros") as FeatureIntroStates;
    expect(states[a!]).toMatchObject({ answer: "on", via: "tour" });
    expect(states[b!]).toMatchObject({ answer: "off", via: "tour" });
    expect(states[c!]).toMatchObject({ answer: "on", via: "tour" });
    expect(events).toEqual([{ type: FEATURE_INTROS_CHANGED_EVENT, change: "answer", ids: [a, b, c] }]);
    expect(((await view()).pending as Array<{ id: string }>).map((i) => i.id)).not.toContain(a);
  });

  it("puts every feature on the screen off once, in one request", async () => {
    const res = await post("/api/feature-intros/skip", { ids: ids() });
    expect(res.status).toBe(200);
    const states = configService.get("feature_intros") as FeatureIntroStates;
    for (const id of ids()) expect(states[id]).toMatchObject({ answer: null, skips: 1 });
    // A second "Later" in the same sitting counts nothing but still tells the other devices.
    await post("/api/feature-intros/skip", { ids: ids() });
    for (const id of ids()) expect((configService.get("feature_intros") as FeatureIntroStates)[id]).toMatchObject({ skips: 1 });
    expect(events).toEqual(Array(2).fill({ type: FEATURE_INTROS_CHANGED_EVENT, change: "skip", ids: ids() }));
  });

  it("rejects a bad body or an unknown feature and writes nothing", async () => {
    for (const body of [{}, { answers: {} }, { answers: [] }, { answers: { [ids()[0]!]: "yes" } }]) {
      expect((await post("/api/feature-intros/answers", body)).status).toBe(400);
    }
    for (const body of [{}, { ids: [] }, { ids: [1] }]) expect((await post("/api/feature-intros/skip", body)).status).toBe(400);
    expect((await post("/api/feature-intros/answers", { answers: { [ids()[0]!]: "on", nope: "on" } })).status).toBe(404);
    expect((await post("/api/feature-intros/skip", { ids: [ids()[0], "nope"] })).status).toBe(404);
    expect(configService.get("feature_intros")).toEqual({});
    expect(events).toEqual([]);
  });
});
