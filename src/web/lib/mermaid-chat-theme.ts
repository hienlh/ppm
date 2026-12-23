/**
 * A chat diagram drawn in PPM's own colours. Mermaid computes shades from the values it is given,
 * so it cannot take a CSS variable: each one is read as the browser resolves it now, and the
 * diagram is drawn again when the theme changes.
 */

const VARIABLES: Record<string, string> = {
  background: "var(--panel-2)",
  primaryColor: "color-mix(in srgb, var(--accent) 9%, var(--panel-2))",
  primaryBorderColor: "color-mix(in srgb, var(--accent) 45%, var(--panel-2))",
  primaryTextColor: "var(--text)",
  secondaryColor: "color-mix(in srgb, var(--text) 5%, var(--panel-2))",
  tertiaryColor: "color-mix(in srgb, var(--text) 3%, var(--panel-2))",
  lineColor: "var(--text-2)",
  textColor: "var(--text)",
};

/** `rgb()`, `rgba()` or `color(srgb …)`, which is how a computed `color-mix` reads, as `#rrggbb[aa]`. */
export function hexColor(computed: string): string | null {
  const srgb = computed.startsWith("color(srgb ");
  if (!srgb && !computed.startsWith("rgb")) return null;
  const parts = computed.match(/[\d.]+(e-?\d+)?/g)?.map(Number);
  if (!parts || parts.length < 3) return null;
  const hex = (n: number) => Math.round(Math.min(255, Math.max(0, n))).toString(16).padStart(2, "0");
  const rgb = parts.slice(0, 3).map((n) => hex(srgb ? n * 255 : n)).join("");
  const alpha = parts.length > 3 && parts[3]! < 1 ? hex(parts[3]! * 255) : "";
  return "#" + rgb + alpha;
}

function themeVariables(): Record<string, string> | null {
  const probe = document.createElement("span");
  document.body.appendChild(probe);
  const out: Record<string, string> = {};
  for (const [name, value] of Object.entries(VARIABLES)) {
    probe.style.color = value;
    const hex = hexColor(getComputedStyle(probe).color);
    if (hex) out[name] = hex;
  }
  probe.remove();
  return Object.keys(out).length === Object.keys(VARIABLES).length ? out : null;
}

/** The source with PPM's colours, unless it picks its own theme. */
export function themedSource(source: string): { source: string; themed: boolean } {
  const front = source.match(/^---\r?\n[\s\S]*?\r?\n---\r?\n/)?.[0] ?? "";
  if (source.includes("%%{") || /\btheme\b/.test(front)) return { source, themed: false };
  const variables = themeVariables();
  if (!variables) return { source, themed: false };
  const init = `%%{init: ${JSON.stringify({ theme: "base", themeVariables: variables })}}%%\n`;
  return { source: front + init + source.slice(front.length), themed: true };
}
