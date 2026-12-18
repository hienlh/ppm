// Help lines of commands and options only ppm-rs has (ppm/85, ppm/102, docs/deviations.md), by the family whose help page
// shows them. A paired help page of that family drops them from the Rust side (with any wrapped continuation lines)
// so the rest still compares with the reference; the commands themselves are checked one-sided.
const RUST_ONLY_HELP = {
  chat: [/^  trace \[options\] <session-id> /],
  notify: [/^  feed \[options\] /],
  db: [/^  history \[options\] <name> /],
  schedule: [/^  logs \[options\] <id> /],
  spec: [/^  reset \[options\] <slug> <task-id> /],
  design: [/^  share \[options\] \[command\] /],
  status: [/^  --runs /],
  start: [/^  --reason <text> /],
  stop: [/^  --reason <text> /],
  down: [/^  --reason <text> /],
  logs: [/^  --source <area> /, /^  --since <time> /, /^  --grep <text> /],
};

/** `text` (a help page of `family`, e.g. "chat") without the lines of what only ppm-rs has in that family. */
export function dropRustOnlyHelp(text, family) {
  const patterns = RUST_ONLY_HELP[family] ?? [];
  const lines = String(text ?? "").split("\n");
  const out = [];
  let dropping = false;
  for (const line of lines) {
    if (patterns.some((re) => re.test(line))) {
      dropping = true;
      continue;
    }
    if (dropping && /^ {20,}\S/.test(line)) continue;
    dropping = false;
    out.push(line);
  }
  return out.join("\n");
}

/** The family a CLI call's help page belongs to: `ppm help chat` and `ppm chat …` are both "chat". */
export function helpFamily(args) {
  return args[0] === "help" ? args[1] : args[0];
}
