// Help lines of commands and options only ppm-rs has (ppm/85, docs/deviations.md): `chat trace`, `notify feed`,
// `db history`, `schedule logs`, `status --runs` and `logs --source/--since/--grep`. A paired help page drops them
// from the Rust side (with any wrapped continuation lines) so the rest still compares with the reference; the
// commands themselves are checked one-sided.
const RUST_ONLY_HELP = [
  /^  trace \[options\] <session-id> /,
  /^  feed \[options\] /,
  /^  history \[options\] <name> /,
  /^  logs \[options\] <id> /,
  /^  --runs /,
  /^  --source <area> /,
  /^  --since <time> /,
  /^  --grep <text> /,
];

export function dropRustOnlyHelp(text) {
  const lines = String(text ?? "").split("\n");
  const out = [];
  let dropping = false;
  for (const line of lines) {
    if (RUST_ONLY_HELP.some((re) => re.test(line))) {
      dropping = true;
      continue;
    }
    if (dropping && /^ {20,}\S/.test(line)) continue;
    dropping = false;
    out.push(line);
  }
  return out.join("\n");
}
