/**
 * Settings → Voice → PPM voice on this computer with several speech models (ppm/177): one card per
 * model with its own Install (behind its license card) or Remove, VieNeu int8 locked on a CPU
 * without VNNI, the "Reads with" picker over the models that can read here, and the voice and
 * quality rows following the model shown. Mounted for real, so each assertion is on what a click
 * sends to the server.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
// The Remove confirmation is a Radix dialog, whose focus scope watches the DOM.
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
const { act } = await import("react");
const { VoiceReplySettings } = await import("../../src/web/components/settings/voice-reply-settings");

afterAll(uninstallDom);

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const settle = (ms = 30) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

const VIENEU_VOICES = Array.from({ length: 25 }, (_, sid) => ({ sid, name: sid === 4 ? "Hải Đăng" : sid === 11 ? "Phạm Tuyên" : `V${sid}`, gender: "male" }));
const SUPERTONIC_VOICES = Array.from({ length: 10 }, (_, sid) => ({ sid, name: sid < 5 ? `F${sid + 1}` : `M${sid - 4}`, gender: sid < 5 ? "female" : "male" }));
const APACHE = {
  id: "apache-2.0", name: "Apache License 2.0", url: "https://example.invalid/LICENSE", kind: "apache2",
  notice: "VieNeu-TTS\nCopyright 2025-2026 Pham Nguyen Ngoc Bao\n", caveats: ["Reads Vietnamese and English only.", "Acronyms may be mispronounced."], restrictions: [],
};
const model = (id: string, name: string, over: Record<string, unknown> = {}) => ({
  id, name, engine: "vieneu", langs: ["vi", "en"], voices: VIENEU_VOICES, defaultVoice: 4, sampleRate: 48000, license: APACHE,
  installed: false, downloadBytes: 612_000_000, cpuNote: `${name} note`, int8Supported: true, ...over,
});
const SUPERTONIC = model("supertonic-3", "Supertonic 3", {
  engine: "supertonic",
  langs: Array.from({ length: 31 }, (_, i) => `l${i}`), voices: SUPERTONIC_VOICES, defaultVoice: 0, sampleRate: 44100,
  license: { id: "openrail", name: "BigScience OpenRAIL-M", url: "https://example.invalid/openrail", kind: "openRail", notice: "", caveats: [], restrictions: ["harm people"] },
});

function status(over: Record<string, unknown>) {
  return {
    supported: true, installed: true, modelId: "supertonic-3", downloadBytes: 0, license: SUPERTONIC.license, licenseAccepted: null,
    job: null, missingTool: null, voices: SUPERTONIC_VOICES, restrictions: [], ffmpeg: true,
    settings: { when: "voice", engine: "host", sid: 0, speed: 1, quality: "high" },
    ...over,
  };
}

type Status = ReturnType<typeof status>;
type Model = ReturnType<typeof model>;

/**
 * The server's `default_reads`: the chosen model in the chosen voice when installed and runnable, else Supertonic 3 in
 * its default voice when installed, else nothing.
 */
function readsFor(st: Status): { model: string; sid: number } | null {
  const usable = ((st as { models?: Model[] }).models ?? []).filter((m) => m.installed && m.int8Supported);
  const settings = st.settings as { model?: string; sid: number };
  const chosen = usable.find((m) => m.id === (settings.model ?? "supertonic-3"));
  if (chosen) return { model: chosen.id, sid: settings.sid };
  return usable.some((m) => m.id === "supertonic-3") ? { model: "supertonic-3", sid: 0 } : null;
}

/** A server answering with `current` and recording every write. */
function server(initial: ReturnType<typeof status>) {
  let current = initial;
  const writes: Array<{ path: string; body: unknown }> = [];
  installGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), "http://localhost");
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    if (init?.method && init.method !== "GET") writes.push({ path: url.pathname, body });
    if (url.pathname === "/api/speech/voice-reply-settings") {
      current = { ...current, settings: { ...current.settings, ...body } };
      const reads = readsFor(current);
      current = { ...current, reads, installed: reads !== null };
      return envelope(current.settings);
    }
    if (url.pathname.startsWith("/api/speech/tts/")) return envelope(current);
    return new Response("not found", { status: 404 });
  });
  return { writes, set: (next: ReturnType<typeof status>) => { current = next; } };
}

const card = (root: ParentNode, id: string) => root.querySelector(`[data-testid="voice-model-${id}"]`) as HTMLElement;
const button = (root: ParentNode, label: string) =>
  [...root.querySelectorAll("button")].find((b) => b.textContent?.trim() === label) as HTMLButtonElement | undefined;
const select = (root: ParentNode, label: string) => root.querySelector(`select[aria-label="${label}"]`) as HTMLSelectElement;
async function choose(el: HTMLSelectElement, value: string) {
  await act(async () => {
    el.value = value;
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await settle();
}

describe("the model cards", () => {
  it("lock int8 on a CPU without VNNI, offer Install on the rest, and Remove on what is installed", async () => {
    server(status({
      models: [{ ...SUPERTONIC, installed: true }, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo"), model("vieneu-v3-turbo-int8", "VieNeu-TTS v3 Turbo (int8)", { int8Supported: false })],
      reads: { model: "supertonic-3", sid: 0 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      const int8 = card(view.container, "vieneu-v3-turbo-int8");
      expect(int8.textContent).toContain("neither AVX-VNNI nor AVX-512 VNNI");
      expect(button(int8, "Install…")).toBeUndefined();
      expect(int8.textContent).toContain("VieNeu-TTS v3 Turbo (int8) note");
      const fp32 = card(view.container, "vieneu-v3-turbo");
      expect(fp32.textContent).toContain("Vietnamese, English · 25 voices · Download 612 MB · Apache License 2.0");
      expect(button(fp32, "Install…")).toBeDefined();
      expect(card(view.container, "supertonic-3").textContent).toContain("31 languages");
      expect(button(card(view.container, "supertonic-3"), "Remove")).toBeDefined();
    } finally {
      await view.unmount();
    }
  });

  it("install an Apache model only after its NOTICE and caveats are shown and agreed to, naming the model", async () => {
    const srv = server(status({
      models: [{ ...SUPERTONIC, installed: true }, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo"), model("vieneu-v3-turbo-int8", "VieNeu-TTS v3 Turbo (int8)")],
      reads: { model: "supertonic-3", sid: 0 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      const fp32 = card(view.container, "vieneu-v3-turbo");
      await act(async () => { button(fp32, "Install…")!.click(); });
      expect(fp32.querySelector("pre")?.textContent).toBe(APACHE.notice);
      expect(fp32.textContent).toContain("Acronyms may be mispronounced.");
      const install = button(fp32, "Install")!;
      expect(install.disabled).toBe(true);
      await act(async () => { (fp32.querySelector('input[type="checkbox"]') as HTMLInputElement).click(); });
      expect(install.disabled).toBe(false);
      await act(async () => { install.click(); });
      await settle();
      expect(srv.writes).toEqual([{ path: "/api/speech/tts/install", body: { model: "vieneu-v3-turbo", acceptLicense: true } }]);
    } finally {
      await view.unmount();
    }
  });

  it("show OpenRAIL's restrictions for Supertonic, and an install's progress on its own card only", async () => {
    server(status({
      installed: false,
      models: [SUPERTONIC, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo")],
      reads: null,
      job: { modelId: "vieneu-v3-turbo", phase: "model", receivedBytes: 50, totalBytes: 100, done: false, error: null },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      expect(card(view.container, "vieneu-v3-turbo").textContent).toContain("Downloading the model… 50%");
      const st = card(view.container, "supertonic-3");
      expect(st.textContent).not.toContain("Downloading");
      expect(button(st, "Install…")!.disabled).toBe(true);
      expect(select(view.container, "Model")).toBeNull();
    } finally {
      await view.unmount();
    }
  });

  it("remove the model named, after a confirmation that says only its own files go", async () => {
    const srv = server(status({
      models: [{ ...SUPERTONIC, installed: true }, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo", { installed: true })],
      reads: { model: "supertonic-3", sid: 0 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      await act(async () => { button(card(view.container, "vieneu-v3-turbo"), "Remove")!.click(); });
      await settle();
      expect(document.body.textContent).toContain("Remove VieNeu-TTS v3 Turbo?");
      expect(document.body.textContent).toContain("the files only it uses");
      const confirm = [...document.body.querySelectorAll("button")].filter((b) => b.textContent?.trim() === "Remove").at(-1)!;
      await act(async () => { confirm.click(); });
      await settle();
      expect(srv.writes).toEqual([{ path: "/api/speech/tts/uninstall", body: { model: "vieneu-v3-turbo" } }]);
    } finally {
      await view.unmount();
    }
  });
});

describe("Reads with", () => {
  it("asks which model reads when the only one installed is not the chosen one, and nothing reads yet", async () => {
    // A fresh install: the row names no model (Supertonic 3), and only VieNeu fp32 was installed.
    const srv = server(status({
      installed: false,
      settings: { when: "voice", engine: "host", sid: 0, speed: 1, quality: "high" },
      models: [SUPERTONIC, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo", { installed: true }), model("vieneu-v3-turbo-int8", "VieNeu-TTS v3 Turbo (int8)")],
      reads: null,
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      const picker = select(view.container, "Model");
      expect(picker).not.toBeNull();
      expect([...picker.options].map((o) => o.value)).toEqual(["", "vieneu-v3-turbo"]);
      expect(view.container.textContent).toContain("Choose the model replies read with. Supertonic 3 is not installed.");
      expect(view.container.textContent).toContain("Until you choose which installed model reads (below)");
      await choose(picker, "vieneu-v3-turbo");
      expect(srv.writes).toEqual([{ path: "/api/speech/voice-reply-settings", body: { model: "vieneu-v3-turbo", sid: 4 } }]);
      expect(view.container.textContent).toContain("VieNeu-TTS v3 Turbo · Hải Đăng");
      expect(view.container.textContent).not.toContain("Choose a model");
      expect(select(view.container, "Voice").value).toBe("4");
    } finally {
      await view.unmount();
    }
  });

  it("Listen asks for the model and the voice that read, not the chosen voice on another model", async () => {
    // VieNeu, chosen in voice 4, was removed: Supertonic 3 reads in its own voice 0. Voice 4 is valid on Supertonic
    // too (F5), so a request mixing the two would be read, in the wrong voice.
    const srv = server(status({
      settings: { when: "voice", engine: "host", model: "vieneu-v3-turbo", sid: 4, speed: 1, quality: "high" },
      models: [{ ...SUPERTONIC, installed: true }, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo")],
      reads: { model: "supertonic-3", sid: 0 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      expect(view.container.textContent).toContain("Supertonic 3 · F1 (VieNeu-TTS v3 Turbo is not installed)");
      await act(async () => { button(view.container, "Listen")!.click(); });
      await settle();
      const asked = srv.writes.find((w) => w.path === "/api/speech/tts/preview")?.body as { model?: string; sid?: number };
      expect({ model: asked?.model, sid: asked?.sid }).toEqual({ model: "supertonic-3", sid: 0 });
    } finally {
      await view.unmount();
    }
  });

  it("picks among the models that can read here, and the voice and quality rows follow it", async () => {
    const srv = server(status({
      settings: { when: "voice", engine: "host", model: "vieneu-v3-turbo", sid: 11, speed: 1, quality: "high" },
      models: [
        { ...SUPERTONIC, installed: true },
        model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo", { installed: true }),
        model("vieneu-v3-turbo-int8", "VieNeu-TTS v3 Turbo (int8)", { installed: true }),
      ],
      reads: { model: "vieneu-v3-turbo", sid: 11 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      const picker = select(view.container, "Model");
      expect([...picker.options].map((o) => o.value)).toEqual(["supertonic-3", "vieneu-v3-turbo", "vieneu-v3-turbo-int8"]);
      expect(picker.value).toBe("vieneu-v3-turbo");
      expect(view.container.textContent).toContain("VieNeu-TTS v3 Turbo · Phạm Tuyên");
      expect(select(view.container, "Voice").options.length).toBe(25);
      expect(select(view.container, "Quality")).toBeNull();
      expect(view.container.textContent).toContain("reads at its own pace");
      // fp32 → int8 keeps the voice (the two share theirs); → Supertonic takes its default.
      await choose(picker, "vieneu-v3-turbo-int8");
      expect(srv.writes.at(-1)).toEqual({ path: "/api/speech/voice-reply-settings", body: { model: "vieneu-v3-turbo-int8", sid: 11 } });
      // "Reads with" is the server's answer, asked again after the save.
      expect(view.container.textContent).toContain("VieNeu-TTS v3 Turbo (int8) · Phạm Tuyên");
      expect(view.container.textContent).not.toContain("is not installed");
      await choose(select(view.container, "Model"), "supertonic-3");
      expect(srv.writes.at(-1)).toEqual({ path: "/api/speech/voice-reply-settings", body: { model: "supertonic-3", sid: 0 } });
      expect(view.container.textContent).toContain("Supertonic 3 · F1");
      expect(select(view.container, "Quality")).not.toBeNull();
    } finally {
      await view.unmount();
    }
  });

  it("leaves out a model this CPU cannot run and says why the chosen one is not reading", async () => {
    server(status({
      settings: { when: "voice", engine: "host", model: "vieneu-v3-turbo-int8", sid: 11, speed: 1, quality: "high" },
      models: [
        { ...SUPERTONIC, installed: true },
        model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo", { installed: true }),
        model("vieneu-v3-turbo-int8", "VieNeu-TTS v3 Turbo (int8)", { installed: true, int8Supported: false }),
      ],
      // The server reads with fp32 in the chosen voice.
      reads: { model: "vieneu-v3-turbo", sid: 11 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      const picker = select(view.container, "Model");
      expect([...picker.options].map((o) => o.value)).toEqual(["supertonic-3", "vieneu-v3-turbo"]);
      expect(picker.value).toBe("vieneu-v3-turbo");
      expect(view.container.textContent).toContain("VieNeu-TTS v3 Turbo · Phạm Tuyên (VieNeu-TTS v3 Turbo (int8) cannot run on this computer)");
      expect(select(view.container, "Voice").value).toBe("11");
    } finally {
      await view.unmount();
    }
  });

  it("shows Quality for Supertonic and no speed note", async () => {
    server(status({ models: [{ ...SUPERTONIC, installed: true }, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo")], reads: { model: "supertonic-3", sid: 0 } }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      expect(select(view.container, "Quality")).not.toBeNull();
      expect(select(view.container, "Model").disabled).toBe(true);
      expect(view.container.textContent).not.toContain("reads at its own pace");
    } finally {
      await view.unmount();
    }
  });

  it("KorvaTTS, read by the Supertonic engine, has Quality and speed; VieNeu's speed note names it", async () => {
    const korva = model("korva-tts", "KorvaTTS", { engine: "supertonic", installed: true, voices: SUPERTONIC_VOICES, defaultVoice: 4, sampleRate: 44100 });
    const srv = server(status({
      settings: { when: "voice", engine: "host", model: "korva-tts", sid: 4, speed: 1, quality: "high" },
      models: [{ ...SUPERTONIC, installed: true }, model("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo", { installed: true }), korva],
      reads: { model: "korva-tts", sid: 4 },
    }));
    const view = await mount(<VoiceReplySettings />);
    try {
      await settle();
      expect(select(view.container, "Model").value).toBe("korva-tts");
      expect(select(view.container, "Quality")).not.toBeNull();
      expect(view.container.textContent).not.toContain("reads at its own pace");
      await choose(select(view.container, "Model"), "vieneu-v3-turbo");
      expect(srv.writes.at(-1)).toEqual({ path: "/api/speech/voice-reply-settings", body: { model: "vieneu-v3-turbo", sid: 4 } });
      expect(select(view.container, "Quality")).toBeNull();
      expect(view.container.textContent).toContain("VieNeu-TTS v3 Turbo reads at its own pace: speed applies to Supertonic 3, KorvaTTS and the browser voice.");
    } finally {
      await view.unmount();
    }
  });
});
