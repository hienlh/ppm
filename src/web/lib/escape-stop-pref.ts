/**
 * "Escape stops the AI" is kept on the server (`ui_prefs.escapeStopsTurn`), so every device shows the same
 * switch and the PPM Assistant can change it. It used to live only in this browser's localStorage.
 *
 * `carryLocalEscapeOff` decides the one-time move: a machine that had switched it off keeps it off. The server
 * answer wins whenever it has one; only when it has none yet and this browser holds an explicit `false` is that
 * `false` sent up. An unset or `true` local value is never sent: it is the default, and sending it could
 * overwrite a choice another device makes a moment later.
 */
export function carryLocalEscapeOff(local: unknown, server: unknown): false | null {
  if (typeof server === "boolean") return null;
  return local === false ? false : null;
}
