/**
 * The viewer screens speak PPM's own input messages (`{type:"pointer", xFrac, yFrac, …}`, built
 * by `use-remote-input-capture.ts` and the touch engine). The console host takes `input{e}` with
 * its own field names and limits. This turns one into the other, so the same screens drive both.
 *
 * Anything the service would refuse is fixed or dropped here rather than sent: the service closes
 * the connection on a malformed message, and losing the session over one odd keystroke would be
 * far worse than losing the keystroke.
 */
import type { InputEvent, ViewerSessionMsg } from "../transport/sealed-channel-format";

const MAX_WHEEL = 12_000;
const MAX_TEXT_CHARS = 256;
const KEY_CODE = /^[A-Za-z0-9]{1,32}$/;
/** Control characters other than newline and tab. */
const DISALLOWED_CONTROL = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/g;

const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
const clampWheel = (v: number) => Math.min(MAX_WHEEL, Math.max(-MAX_WHEEL, v));

/** Splits typed text into pieces the service accepts, by code point so no character is cut. */
export function textChunks(text: string): string[] {
  const clean = text.replace(/\r\n?/g, "\n").replace(DISALLOWED_CONTROL, "");
  const chars = [...clean];
  const out: string[] = [];
  for (let i = 0; i < chars.length; i += MAX_TEXT_CHARS) out.push(chars.slice(i, i + MAX_TEXT_CHARS).join(""));
  return out;
}

export function toConsoleMessages(msg: Record<string, unknown>): ViewerSessionMsg[] {
  const input = (e: InputEvent): ViewerSessionMsg => ({ t: "input", e });
  switch (msg.type) {
    case "pointer": {
      if (typeof msg.xFrac !== "number" || typeof msg.yFrac !== "number" || !Number.isFinite(msg.xFrac) || !Number.isFinite(msg.yFrac)) return [];
      const x = clamp01(msg.xFrac);
      const y = clamp01(msg.yFrac);
      const button = msg.button;
      if ((button === "left" || button === "right" || button === "middle") && typeof msg.down === "boolean") {
        return [input({ k: "pointer", x, y, button, down: msg.down })];
      }
      return [input({ k: "pointer", x, y })];
    }
    case "wheel": {
      if (typeof msg.dy !== "number" || !Number.isFinite(msg.dy)) return [];
      const e: InputEvent = { k: "wheel", dy: clampWheel(msg.dy) };
      if (typeof msg.dx === "number" && Number.isFinite(msg.dx) && msg.dx !== 0) e.dx = clampWheel(msg.dx);
      return [input(e)];
    }
    case "key":
      return typeof msg.code === "string" && KEY_CODE.test(msg.code) && typeof msg.down === "boolean"
        ? [input({ k: "key", code: msg.code, down: msg.down })]
        : [];
    case "text":
      return typeof msg.text === "string" ? textChunks(msg.text).map((text) => input({ k: "text", text })) : [];
    case "releaseAll":
      return [input({ k: "release-all" })];
    default:
      return [];
  }
}
