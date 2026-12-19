/**
 * The Assistant's watched machines as Settings edits them: Tailscale host or MagicDNS names, typed
 * comma-separated. Checked the way the server checks `assistant.watched_machines` (settings_read.rs):
 * up to 8 names of 1-64 characters, no control characters, repeats dropped ignoring case. The live
 * state shows only these machines, online or offline, on every Assistant turn.
 */

export const WATCHED_MACHINES_MAX = 8;
const NAME_MAX = 64;

export type WatchedMachinesParse = { ok: true; names: string[] } | { ok: false; error: string };

/** The names typed in the field ("hierens-macbook-pro, contabo"), or why they cannot be saved. */
export function parseWatchedMachines(text: string): WatchedMachinesParse {
  const names: string[] = [];
  for (const raw of text.split(/[,\n]/)) {
    const name = raw.trim();
    if (!name) continue;
    // eslint-disable-next-line no-control-regex
    if (name.length > NAME_MAX || /[\u0000-\u001f\u007f]/.test(name)) return { ok: false, error: `"${name.slice(0, 20)}…" is not a machine name (at most ${NAME_MAX} characters).` };
    if (!names.some((n) => n.toLowerCase() === name.toLowerCase())) names.push(name);
  }
  if (names.length > WATCHED_MACHINES_MAX) return { ok: false, error: `At most ${WATCHED_MACHINES_MAX} machines.` };
  return { ok: true, names };
}

/** The saved names as the field shows them. */
export function watchedMachinesText(names: readonly string[] | undefined): string {
  return (names ?? []).join(", ");
}
