/**
 * Brings one Settings field into view after a link opened its pane (`/?openSettings=<pane>&settingsField=<key>`, or
 * the Assistant's `ui_open_tab` with `field`): the PPM Assistant hands such a link out for a setting only the user may
 * change, so the user lands on the exact field rather than hunting for it.
 *
 * Fields carry `data-settings-field`, a space-separated list of the keys they stand for (the Assistant's catalog
 * keys, `*` segments dropped). The pane mounts after the link is read (Settings is a lazy chunk, slow on a cold phone
 * page), so the field is waited for up to 10 s; a key no field carries opens the pane and nothing more.
 */
import { useAssistantSettingsTab } from "@/components/settings/assistant-settings-tab-store";

/** A key as a link may carry it: lower-case words, dots, dashes and underscores. */
const FIELD = /^[a-z][a-z0-9_.-]{0,79}$/;

export function isSettingsField(value: unknown): value is string {
  return typeof value === "string" && FIELD.test(value);
}

/** The selector for the element that stands for `field` (the value is checked first, so no escaping is needed). */
export function settingsFieldSelector(field: string): string {
  return `[data-settings-field~="${field}"]`;
}

const HIGHLIGHT = ["ring-2", "ring-primary", "ring-offset-2", "ring-offset-background", "rounded-md"];

/**
 * Scrolls the field into the middle of its pane and rings it for a moment. Resolves whether it was found within
 * `waitMs`. `root` is the document unless a test hands its own.
 */
export function focusSettingsField(field: string, waitMs = 10_000, root: ParentNode = document): Promise<boolean> {
  if (!isSettingsField(field)) return Promise.resolve(false);
  // A manager chat's row is on a sub-tab of its own, which is not mounted until it is chosen.
  if (field.startsWith("managers.")) useAssistantSettingsTab.getState().setTab("managers");
  const selector = settingsFieldSelector(field);
  const started = Date.now();
  return new Promise((resolve) => {
    const look = () => {
      const el = root.querySelector<HTMLElement>(selector);
      if (el) {
        // A block taller than most of the screen (the ntfy form on a phone) is shown from its top, where its first
        // field is; centring it would scroll that field off the top.
        const tall = el.getBoundingClientRect().height > window.innerHeight * 0.6;
        el.scrollIntoView?.({ block: tall ? "start" : "center", behavior: "smooth" });
        el.classList.add(...HIGHLIGHT);
        el.setAttribute("data-settings-field-focused", "");
        window.setTimeout(() => {
          el.classList.remove(...HIGHLIGHT);
          el.removeAttribute("data-settings-field-focused");
        }, 2500);
        resolve(true);
        return;
      }
      if (Date.now() - started >= waitMs) {
        resolve(false);
        return;
      }
      window.setTimeout(look, 100);
    };
    look();
  });
}
