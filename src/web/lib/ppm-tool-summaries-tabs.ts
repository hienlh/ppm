/**
 * The header line of `list_tabs` and `close_tabs` (ppm-rs's own tab tools, `tab-tabs-protocol.ts`),
 * read from the call's arguments and its JSON answer. An answer that cannot be read leaves a line
 * from the arguments alone.
 */
import { CLOSE_TABS_TOOL, LIST_TABS_TOOL } from "../../shared/tab-tabs-protocol";
import { isObj, jsonAnswer, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const onDevice = (ctx: PpmToolContext): string | undefined => {
  const device = str(ctx.args.device);
  return device ? `on ${oneLine(device, 30)}` : undefined;
};

function listLine(ctx: PpmToolContext): PpmToolSummary {
  const label = labelFor(ctx, "List tabs", "Listed tabs");
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const devices = Array.isArray(answer?.devices) ? answer.devices.filter(isObj) : null;
  if (!devices) return { label, detail: onDevice(ctx) };
  const tabs = devices.reduce((n, d) => n + (Array.isArray(d.tabs) ? d.tabs.length : 0), 0);
  const silent = Array.isArray(answer?.unanswered) ? answer.unanswered.length : 0;
  return {
    label,
    detail: `${plural(tabs, "tab")} on ${plural(devices.length, "device")}${silent ? `, ${silent} silent` : ""}`,
  };
}

function closeLine(ctx: PpmToolContext): PpmToolSummary {
  const ids = Array.isArray(ctx.args.tabIds) ? ctx.args.tabIds.filter((v) => typeof v === "string") : [];
  const asked = ids.length ? [plural(ids.length, "tab"), onDevice(ctx)].filter(Boolean).join(" ") : onDevice(ctx);
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const results = Array.isArray(answer?.results) ? answer.results.filter(isObj) : null;
  if (!results) return { label: labelFor(ctx, "Close tabs", "Closed tabs"), detail: asked };
  const count = (outcome: string) => results.filter((r) => r.outcome === outcome).length;
  const [closed, skipped, missing] = [count("closed"), count("skipped"), count("not_found")];
  const parts = [`Closed ${plural(closed, "tab")}`, skipped ? `skipped ${skipped}` : "", missing ? `${missing} not found` : ""].filter(Boolean);
  return { label: "Close tabs", detail: parts.join(", ") };
}

export function tabsToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool === LIST_TABS_TOOL) return listLine(ctx);
  if (ctx.tool === CLOSE_TABS_TOOL) return closeLine(ctx);
  return null;
}
