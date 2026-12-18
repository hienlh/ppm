/**
 * The header lines of the PPM Assistant's Remote Desktop tools. Two are about admin unlock: how Remote
 * Desktop's admin screens open (a passkey scan, or the owner's own Tailscale devices with no passkey).
 * The third, `remote_desktop_show_desktop`, minimises every window on the PC ("Showed desktop").
 *
 * - `remote_desktop_admin_unlock_get`: "Read admin screens setting", with what is in force.
 * - `remote_desktop_admin_unlock_set`: "Changed admin screens", "passkey → Tailscale devices", and, once the
 *   change was made, an Undo that sets the previous mode back (`summary.undo`, the person's own press).
 *
 * The output is the tool's JSON; a refusal (plain text, such as the command an administrator must run) or an
 * answer of another shape gives a line from the input alone, never "undefined".
 */
import { isObj, jsonAnswer, labelFor, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

type Mode = "passkey" | "tailscale-device";

const mode = (v: unknown): Mode | undefined => (v === "passkey" || v === "tailscale-device" ? v : undefined);
const words = (m: Mode): string => (m === "tailscale-device" ? "Tailscale devices" : "passkey");

export function remoteDesktopToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  const answer = jsonAnswer(ctx.text);
  switch (ctx.tool) {
    case "remote_desktop_admin_unlock_get": {
      const state = isObj(answer?.adminUnlock) ? answer.adminUnlock : null;
      const effective = mode(state?.effective);
      const label = labelFor(ctx, "Read admin screens setting", "Read admin screens setting");
      if (effective) return { label, detail: `in force: ${words(effective)}` };
      return answer?.needsUpdate === true ? { label, detail: "the Console Host needs an update" } : { label };
    }
    case "remote_desktop_admin_unlock_set": {
      const wanted = mode(ctx.args.mode);
      const outcome = str(answer?.outcome);
      const previous = mode(answer?.previous);
      const after = mode(answer?.mode) ?? wanted;
      if (ctx.ok && outcome === "changed" && after) {
        return {
          label: "Changed admin screens",
          detail: previous ? `${words(previous)} → ${words(after)}` : `now ${words(after)}`,
          undo: previous && previous !== after ? { mode: previous, expect: after } : undefined,
        };
      }
      if (ctx.ok && outcome === "unchanged" && after) return { label: "Admin screens unchanged", detail: `already ${words(after)}` };
      return { label: labelFor(ctx, "Change admin screens", "Changed admin screens"), detail: wanted ? `to ${words(wanted)}` : undefined };
    }
    case "remote_desktop_show_desktop": {
      const label = labelFor(ctx, "Show desktop", "Showed desktop");
      return ctx.ok && str(answer?.outcome) === "shown" ? { label, detail: "every window minimised" } : { label };
    }
    default:
      return null;
  }
}
