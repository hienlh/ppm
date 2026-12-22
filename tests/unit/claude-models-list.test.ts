import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { CLAUDE_MODELS, CLAUDE_MODEL_IDS, claudeModelInitName } from "../../src/types/claude-models";
import { DEFAULT_CONFIG } from "../../src/types/config";
import { modelDisplayName } from "../../src/web/lib/model-display-name";

const read = (path: string) => readFileSync(new URL(`../../${path}`, import.meta.url), "utf8");

/** The ids of the Rust `CLAUDE_MODELS` array, in order. */
function rustModelIds(): string[] {
  const body = /CLAUDE_MODELS: &\[&str\] = &\[([\s\S]*?)\];/.exec(read("ppm-server/src/chat/prepare.rs"))![1]!;
  return [...body.matchAll(/"([^"]+)"/g)].map((m) => m[1]!);
}

describe("Claude model list", () => {
  test("offers Opus 5.6 and Sonnet 5.6 at the top, with every effort level", () => {
    expect(CLAUDE_MODEL_IDS.slice(0, 2)).toEqual(["claude-opus-5-6", "claude-sonnet-5-6"]);
    for (const id of ["claude-opus-5-6", "claude-sonnet-5-6"]) {
      expect(CLAUDE_MODELS.find((m) => m.value === id)?.supportedEfforts).toEqual(["low", "medium", "high", "xhigh", "max"]);
    }
    expect(CLAUDE_MODEL_IDS).toContain("claude-opus-5-5");
  });

  test("the recommended hint sits on Opus 5.6 only", () => {
    const recommended = CLAUDE_MODELS.filter((m) => m.hint.includes("recommended")).map((m) => m.value);
    expect(recommended).toEqual(["claude-opus-5-6"]);
    expect(claudeModelInitName(CLAUDE_MODELS[0]!)).toBe("Claude Opus 5.6 (balanced, recommended)");
  });

  test("a fresh config defaults to Opus 5.6", () => {
    expect(DEFAULT_CONFIG.ai.providers.claude?.model).toBe("claude-opus-5-6");
  });

  test("the server's id list and the dropdown file carry the same models in the same order as this list", () => {
    expect(rustModelIds()).toEqual([...CLAUDE_MODEL_IDS]);
    const file = JSON.parse(read("ppm-server/src/basic/claude-models.json")) as { value: string; label: string; supportedEfforts: string[] }[];
    expect(file.map((m) => m.value)).toEqual([...CLAUDE_MODEL_IDS]);
    expect(file.map((m) => m.label)).toEqual(CLAUDE_MODELS.map((m) => m.label));
    expect(file.map((m) => m.supportedEfforts)).toEqual(CLAUDE_MODELS.map((m) => [...(m.supportedEfforts ?? [])]));
  });

  test("`ppm init` lists the same models in the same order", () => {
    const text = read("ppm-server/src/cli/lifecycle.rs");
    const body = /const CLAUDE_INIT_MODELS: &\[\(&str, &str\)\] = &\[([\s\S]*?)\];/.exec(text)![1]!;
    const rows = [...body.matchAll(/\("([^"]+)", "([^"]+)"\)/g)].map((m) => ({ id: m[1]!, name: m[2]! }));
    expect(rows.map((r) => r.id)).toEqual([...CLAUDE_MODEL_IDS]);
    expect(rows.map((r) => r.name)).toEqual(CLAUDE_MODELS.map(claudeModelInitName));
  });

  test("the new ids read as Opus 5.6 and Sonnet 5.6 in a narrow composer", () => {
    expect(modelDisplayName("claude-opus-5-6")).toBe("Opus 5.6");
    expect(modelDisplayName("claude-sonnet-5-6")).toBe("Sonnet 5.6");
  });
});
