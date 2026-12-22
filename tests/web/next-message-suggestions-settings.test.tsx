/**
 * Settings → AI Provider → Next-message suggestions → Suggestion model (ppm/193):
 * a Select populated from `/api/settings/ai/providers/:provider/models` (matching the Model
 * picker above), keeping any saved model missing from the list, showing "Loading models..."
 * while fetching, surviving failed/empty model loads, and saving `{ provider, model }` in
 * one PUT when switching to a provider that does not carry the saved model.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
const { act } = await import("react");
const { NextMessageSuggestionsSettings } = await import("../../src/web/components/settings/next-message-suggestions-settings");

afterAll(uninstallDom);

const PROVIDERS = [
  { id: "claude", name: "Claude" },
  { id: "codex", name: "Codex" },
  { id: "antigravity", name: "Antigravity" },
];

const CLAUDE_MODELS = [
  { value: "claude-opus-5-5", label: "Claude Opus 5.5" },
  { value: "claude-sonnet-5-5", label: "Claude Sonnet 5.5" },
  { value: "claude-haiku-5-5", label: "Claude Haiku 5.5" },
];

const CODEX_MODELS = [
  { value: "gpt-6.2-astra", label: "GPT-6.2-Astra" },
  { value: "gpt-6.2-sol", label: "GPT-6.2-Sol", isDefault: true },
];

const ANTIGRAVITY_MODELS = [
  { value: "gemini-3-flash", label: "Gemini 3 Flash" },
  { value: "gemini-3-pro", label: "Gemini 3 Pro" },
];

type ModelRow = { value: string; label: string; isDefault?: boolean };
type ModelsHandler = ModelRow[] | "error" | (() => Promise<Response>);

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const failJson = (error: string, status = 500) =>
  new Response(JSON.stringify({ ok: false, error }), { status, headers: { "Content-Type": "application/json" } });
const settle = (ms = 30) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

function mockServer(opts: {
  initial?: Partial<{ enabled: boolean; provider: string; model: string; daily_budget_usd: number }>;
  modelsByProvider?: Record<string, ModelsHandler>;
  putError?: string;
} = {}) {
  let settings = {
    enabled: true,
    provider: "claude",
    model: "claude-haiku-5-5",
    claude_native: false,
    context_turns: 3,
    context_chars: 6000,
    daily_budget_usd: 0.5,
    telegram: true,
    ...opts.initial,
  };
  const modelsByProvider: Record<string, ModelsHandler> = {
    claude: CLAUDE_MODELS,
    codex: CODEX_MODELS,
    antigravity: ANTIGRAVITY_MODELS,
    ...opts.modelsByProvider,
  };
  const puts: Array<Record<string, unknown>> = [];
  const modelGets: string[] = [];

  installGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), "http://localhost");
    if (url.pathname === "/api/settings/next-message-suggestions") {
      if (init?.method === "PUT") {
        const body = init.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
        puts.push(body);
        if (opts.putError) return failJson(opts.putError, 400);
        settings = { ...settings, ...body };
      }
      return envelope({ settings, spentTodayUsd: 0.12 });
    }
    const m = /^\/api\/settings\/ai\/providers\/([^/]+)\/models$/.exec(url.pathname);
    if (m) {
      const providerId = decodeURIComponent(m[1]!);
      modelGets.push(providerId);
      const handler = modelsByProvider[providerId];
      if (typeof handler === "function") return handler();
      if (handler === "error") return failJson("Provider unreachable", 500);
      return envelope(handler ?? []);
    }
    return new Response("not found", { status: 404 });
  });

  return { puts, modelGets, getSettings: () => settings };
}

function renderSettings() {
  return mount(
    <NextMessageSuggestionsSettings
      providers={PROVIDERS}
      labelSize="text-sm"
      fieldGap="space-y-1.5"
    />,
  );
}

/** Open a Radix Select trigger in happy-dom via keyboard (Enter/Space opens the listbox reliably). */
async function openSelect(trigger: HTMLElement): Promise<HTMLElement[]> {
  await act(async () => {
    trigger.focus();
    trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  });
  await settle(20);
  return [...document.body.querySelectorAll('[role="option"]')] as HTMLElement[];
}

/** Open a Radix Select trigger and pick the option with matching text. */
async function chooseOption(trigger: HTMLElement, label: string): Promise<void> {
  const options = await openSelect(trigger);
  const target = options.find((el) => el.textContent?.trim() === label);
  if (!target) {
    throw new Error(`Option "${label}" not found in [${options.map((o) => o.textContent?.trim()).join(", ")}]`);
  }
  await act(async () => {
    target.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, cancelable: true }));
    target.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true }));
    target.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true }));
    target.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
  });
  await settle(40);
}

describe("NextMessageSuggestionsSettings model select", () => {
  it("renders Suggestion model as a Select (not an input), shows Loading models... while fetching, and lists the provider's models", async () => {
    let releaseModels!: (res: Response) => void;
    const pendingModels = new Promise<Response>((resolve) => { releaseModels = resolve; });
    const srv = mockServer({
      modelsByProvider: { claude: () => pendingModels },
    });

    const view = await renderSettings();
    try {
      await settle();
      const trigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement | null;
      expect(trigger).not.toBeNull();
      expect(trigger!.tagName).toBe("BUTTON");
      expect(trigger!.getAttribute("role")).toBe("combobox");
      expect(trigger!.disabled).toBe(true);
      expect(trigger!.textContent).toContain("Loading models...");

      await act(async () => { releaseModels(envelope(CLAUDE_MODELS)); });
      await settle();

      expect(trigger!.disabled).toBe(false);
      expect(trigger!.textContent).toContain("Claude Haiku 5.5");
      expect(srv.modelGets).toEqual(["claude"]);

      const options = await openSelect(trigger!);
      expect(options.map((o) => o.textContent?.trim())).toEqual([
        "Claude Opus 5.5",
        "Claude Sonnet 5.5",
        "Claude Haiku 5.5",
      ]);

      // Pick another Claude model → saves only { model }
      const sonnet = options.find((o) => o.textContent?.trim() === "Claude Sonnet 5.5")!;
      await act(async () => {
        sonnet.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, cancelable: true }));
        sonnet.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
      });
      await settle();

      expect(srv.puts).toEqual([{ model: "claude-sonnet-5-5" }]);
      expect(trigger!.textContent).toContain("Claude Sonnet 5.5");
    } finally {
      await view.unmount();
    }
  });

  it("keeps a saved model that is not in the provider's model list as an option without auto-saving", async () => {
    const srv = mockServer({
      initial: { provider: "claude", model: "claude-custom-legacy" },
    });

    const view = await renderSettings();
    try {
      await settle();
      const trigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement;
      expect(trigger.textContent).toContain("claude-custom-legacy");
      expect(srv.puts).toEqual([]);

      const options = await openSelect(trigger);
      expect(options.map((o) => o.textContent?.trim())).toEqual([
        "Claude Opus 5.5",
        "Claude Sonnet 5.5",
        "Claude Haiku 5.5",
        "claude-custom-legacy",
      ]);
    } finally {
      await view.unmount();
    }
  });

  it("still shows the saved model when loading models fails or returns an empty list", async () => {
    for (const outcome of ["error", []] as ModelsHandler[]) {
      const srv = mockServer({
        initial: { provider: "claude", model: "claude-haiku-5-5" },
        modelsByProvider: { claude: outcome },
      });
      const view = await renderSettings();
      try {
        await settle();
        const trigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement;
        expect(trigger.disabled).toBe(false);
        expect(trigger.textContent).toContain("claude-haiku-5-5");
        expect(srv.puts).toEqual([]);
      } finally {
        await view.unmount();
      }
    }
  });

  it("picks the new provider's default (or first) model and saves provider + model in one PUT when switching providers", async () => {
    const srv = mockServer({
      initial: { provider: "claude", model: "claude-haiku-5-5" },
    });

    const view = await renderSettings();
    try {
      await settle();
      const providerTrigger = view.container.querySelector("#ai-suggestions-provider") as HTMLButtonElement;
      const modelTrigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement;

      // Switch to Codex: Codex has isDefault on gpt-6.2-sol (second entry)
      await chooseOption(providerTrigger, "Codex");
      expect(srv.puts).toEqual([{ provider: "codex", model: "gpt-6.2-sol" }]);
      expect(modelTrigger.textContent).toContain("GPT-6.2-Sol");

      const codexOptions = await openSelect(modelTrigger);
      expect(codexOptions.map((o) => o.textContent?.trim())).toEqual(["GPT-6.2-Astra", "GPT-6.2-Sol"]);
      // Close model select before opening provider select
      await act(async () => {
        modelTrigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      });
      await settle(20);

      // Switch to Antigravity: no isDefault flag → picks first model (gemini-3-flash)
      await chooseOption(providerTrigger, "Antigravity");
      expect(srv.puts).toEqual([
        { provider: "codex", model: "gpt-6.2-sol" },
        { provider: "antigravity", model: "gemini-3-flash" },
      ]);
      expect(modelTrigger.textContent).toContain("Gemini 3 Flash");
    } finally {
      await view.unmount();
    }
  });

  it("saves Opus, not the list's first row, when switching to Claude, whose list starts with Fable", async () => {
    const srv = mockServer({
      initial: { provider: "codex", model: "gpt-6.2-sol" },
      modelsByProvider: {
        claude: [
          { value: "claude-fable-5-2", label: "Claude Fable 5.2" },
          { value: "claude-opus-5-6", label: "Claude Opus 5.6" },
          { value: "claude-opus-5-5", label: "Claude Opus 5.5" },
        ],
      },
    });

    const view = await renderSettings();
    try {
      await settle();
      await chooseOption(view.container.querySelector("#ai-suggestions-provider") as HTMLButtonElement, "Claude");
      expect(srv.puts).toEqual([{ provider: "claude", model: "claude-opus-5-6" }]);
    } finally {
      await view.unmount();
    }
  });

  it("keeps the saved model when switching to a provider that already offers it, or when its list fails/is empty", async () => {
    const srv = mockServer({
      initial: { provider: "claude", model: "shared-fast-model" },
      modelsByProvider: {
        claude: [{ value: "shared-fast-model", label: "Shared Fast" }],
        codex: [{ value: "other-model", label: "Other" }, { value: "shared-fast-model", label: "Shared Fast" }],
        antigravity: "error",
      },
    });

    const view = await renderSettings();
    try {
      await settle();
      const providerTrigger = view.container.querySelector("#ai-suggestions-provider") as HTMLButtonElement;
      const modelTrigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement;

      // Codex also has shared-fast-model → keep it, only send provider
      await chooseOption(providerTrigger, "Codex");
      expect(srv.puts).toEqual([{ provider: "codex" }]);
      expect(modelTrigger.textContent).toContain("Shared Fast");

      // Antigravity model fetch fails → save provider only, still show saved model
      await chooseOption(providerTrigger, "Antigravity");
      expect(srv.puts).toEqual([{ provider: "codex" }, { provider: "antigravity" }]);
      expect(modelTrigger.textContent).toContain("shared-fast-model");
    } finally {
      await view.unmount();
    }
  });

  it("restores the previous provider and model if saving a provider switch fails", async () => {
    const srv = mockServer({
      initial: { provider: "claude", model: "claude-haiku-5-5" },
      putError: "Rejected by server",
    });

    const view = await renderSettings();
    try {
      await settle();
      const providerTrigger = view.container.querySelector("#ai-suggestions-provider") as HTMLButtonElement;
      const modelTrigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement;

      await chooseOption(providerTrigger, "Codex");
      expect(srv.puts).toEqual([{ provider: "codex", model: "gpt-6.2-sol" }]);
      expect(view.container.querySelector('[role="alert"]')?.textContent).toContain("Rejected by server");
      expect(providerTrigger.textContent).toContain("Claude");
      expect(modelTrigger.textContent).toContain("Claude Haiku 5.5");
    } finally {
      await view.unmount();
    }
  });

  it("enables the model select with Codex's default when switching while Claude's model fetch is still pending, both before and after Claude resolves", async () => {
    let releaseClaude!: (res: Response) => void;
    const pendingClaude = new Promise<Response>((resolve) => { releaseClaude = resolve; });
    const srv = mockServer({
      initial: { provider: "claude", model: "claude-haiku-5-5" },
      modelsByProvider: { claude: () => pendingClaude },
    });

    const view = await renderSettings();
    try {
      await settle();
      const providerTrigger = view.container.querySelector("#ai-suggestions-provider") as HTMLButtonElement;
      const modelTrigger = view.container.querySelector("#ai-suggestions-model") as HTMLButtonElement;

      // Claude's model fetch is still pending
      expect(modelTrigger.disabled).toBe(true);
      expect(modelTrigger.textContent).toContain("Loading models...");

      // Switch to Codex while Claude's GET is still hanging
      await chooseOption(providerTrigger, "Codex");

      // Before Claude resolves: saved cleanly, model select is enabled with Codex's default
      expect(srv.puts).toEqual([{ provider: "codex", model: "gpt-6.2-sol" }]);
      expect(modelTrigger.disabled).toBe(false);
      expect(modelTrigger.textContent).not.toContain("Loading models...");
      expect(modelTrigger.textContent).toContain("GPT-6.2-Sol");

      // Now the stale Claude GET resolves late: must stay enabled with Codex's default & list
      await act(async () => { releaseClaude(envelope(CLAUDE_MODELS)); });
      await settle();

      expect(modelTrigger.disabled).toBe(false);
      expect(modelTrigger.textContent).toContain("GPT-6.2-Sol");
      const options = await openSelect(modelTrigger);
      expect(options.map((o) => o.textContent?.trim())).toEqual(["GPT-6.2-Astra", "GPT-6.2-Sol"]);
    } finally {
      await view.unmount();
    }
  });
});
