/**
 * Which door of the service this page was served on. The service writes it into the page
 * (`<meta name="ppm-console-door" content="tunnel">` on its Cloudflare hostname) and the page reads
 * it there, never from its own address: a hostname says nothing about which listener answered.
 *
 * The page is only ever served by the service itself, so the answer is `direct` (Tailscale) or
 * `tunnel`; PPM's relay has its own page. Anything else is read as `direct`, and the service
 * refuses a `hello` whose path does not match the door it arrived on, so a wrong answer cannot
 * open a session with rights the door does not have.
 */
/** The `<meta>` name the service writes (`PROTOCOL.md`, the tunnel door). */
export const CONSOLE_DOOR_META = "ppm-console-door";

export type PageDoor = "direct" | "tunnel";

export function readConsoleDoor(doc: Pick<Document, "querySelector">): PageDoor {
  const meta = doc.querySelector(`meta[name="${CONSOLE_DOOR_META}"]`);
  return meta?.getAttribute("content")?.trim() === "tunnel" ? "tunnel" : "direct";
}
