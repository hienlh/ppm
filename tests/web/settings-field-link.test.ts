/**
 * A setting the PPM Assistant may not change is handed to the user as a link to its exact field:
 * `/?openSettings=<pane>&settingsField=<key>` (or `ui_open_tab` with `field`). This checks that the link is read
 * safely, that the field is scrolled to and ringed, and that every refused key of the Rust catalog
 * (`ppm-server/src/assistant/settings_refused.rs`) has a field carrying it, or is listed below with why not.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { installDom, uninstallDom } from "./helpers/react-dom";

installDom();
const { settingsLinkFromSearch, addressWithoutSettingsLink } = await import("../../src/web/lib/settings-deep-link");
const { focusSettingsField, isSettingsField } = await import("../../src/web/lib/settings-field-focus");
afterAll(uninstallDom);

const ROOT = join(import.meta.dir, "../..");

describe("the settings link", () => {
  it("carries a field only when it is a plain key", () => {
    expect(settingsLinkFromSearch("?openSettings=general&settingsField=auth.password")).toEqual({ category: "general", assistantTab: null, field: "auth.password" });
    expect(settingsLinkFromSearch("?openSettings=general&settingsField=%3Cscript%3E")?.field).toBeNull();
    expect(settingsLinkFromSearch("?openSettings=general")?.field).toBeNull();
    expect(isSettingsField('auth"]')).toBe(false);
    expect(addressWithoutSettingsLink("https://ppm.example.org/?openSettings=general&settingsField=auth.password&x=1")).toBe("/?x=1");
  });

  it("scrolls to the field that carries the key and rings it", async () => {
    document.body.innerHTML = `<div data-settings-field="ntfy.server ntfy.token" id="ntfy"></div><div data-settings-field="fcm" id="fcm"></div>`;
    expect(await focusSettingsField("ntfy.token", 50)).toBe(true);
    const ntfy = document.getElementById("ntfy")!;
    expect(ntfy.hasAttribute("data-settings-field-focused")).toBe(true);
    expect(ntfy.classList.contains("ring-2")).toBe(true);
    expect(document.getElementById("fcm")!.hasAttribute("data-settings-field-focused")).toBe(false);
    expect(await focusSettingsField("missing.key", 50)).toBe(false);
  });

  it("waits for a pane that mounts after the link was read", async () => {
    document.body.innerHTML = "";
    setTimeout(() => { document.body.innerHTML = `<section data-settings-field="auth.password"></section>`; }, 120);
    expect(await focusSettingsField("auth.password", 1000)).toBe(true);
  });
});

/** Refused keys whose link opens the pane without a single field to ring, and why. */
const PANE_ONLY: Record<string, string> = {
  "auth.token": "the access token is not shown in Settings; the General pane is where its password is changed",
  port: "set with `ppm config set port`; the General pane explains it",
  host: "set with `ppm config set host`; the General pane explains it",
  "ai.providers.cli_command": "a provider's command line is part of its whole form, not one field",
  "ai.mcp_servers": "chats' MCP servers are a list with its own dialog",
  vault: "the whole Vault pane is the user's",
  "remote_desktop.owner_binding": "an elevated administrator provisions it with a command; the Remote Desktop pane's Console Host section explains it, and no control shows or changes it",
};

function filesUnder(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? filesUnder(path) : path.endsWith(".tsx") ? [path] : [];
  });
}

describe("every refused setting has a field to land on", () => {
  it("matches the Rust catalog's refused keys against the panes' data-settings-field", () => {
    const refused = readFileSync(join(ROOT, "ppm-server/src/assistant/settings_refused.rs"), "utf8");
    const keys = [...refused.matchAll(/(?:refused|secret)\("([^"]+)"|key: "([^"]+)", category/g)].map((m) => m[1] ?? m[2]!);
    expect(keys.length).toBeGreaterThan(20);
    const panes = filesUnder(join(ROOT, "src/web/components/settings")).map((f) => readFileSync(f, "utf8")).join("\n");
    const anchors = new Set([...panes.matchAll(/data-settings-field=(?:"([^"]+)"|\{[^}]*?"([^"]+)"\s*:\s*"([^"]+)"\})/g)]
      .flatMap((m) => [m[1], m[2], m[3]].filter(Boolean).flatMap((v) => v!.split(" "))));
    const missing = keys
      .map((k) => k.split(".").filter((s) => s !== "*").join(".").toLowerCase())
      .filter((field) => !anchors.has(field) && !(field in PANE_ONLY));
    expect(missing).toEqual([]);
  });
});
