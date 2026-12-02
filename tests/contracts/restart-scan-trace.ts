// Runs the restart scans of the pinned TypeScript server (b22b8718 at ~/Projects/ppm) over hand-made session traces and
// prints, per case, the cut-off and background scans as `scanLive` combines them; then `scrubCommand` and `firstLine`.
// Usage: PPM_HOME=$(mktemp -d) bun restart-scan-trace.ts restart-scan-traces/cases.json | grep -v "^\[config\]" > restart-scan-traces/cases.golden.json
// The Rust scans (ppm-server/src/assistant/restart_scan.rs, `the_scans_match_the_pinned_reference`) replay the same cases.
import { Database } from "bun:sqlite";
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { findInterruptedChats, firstLine } = await import(`${REF}/src/services/restart-news/interrupted-chats.ts`);
const { findBackgroundWorkChats, withKilledTasks } = await import(`${REF}/src/services/restart-news/background-work-chats.ts`);
const { scrubCommand } = await import(`${REF}/src/services/restart-news/background-command-text.ts`);

const input = JSON.parse(readFileSync(process.argv[2]!, "utf8"));
const R: number = input.restartAt;

const cases = input.cases.map((c: any) => {
  const db = new Database(":memory:");
  db.exec(`CREATE TABLE session_events (trace_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT, ts INTEGER NOT NULL, source TEXT NOT NULL,
    origin TEXT NOT NULL, provider_id TEXT, ref_id TEXT, type TEXT NOT NULL, payload_json TEXT NOT NULL, PRIMARY KEY (trace_id, seq))`);
  const seqs = new Map<string, number>();
  const insert = db.query("INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, type, payload_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)");
  for (const [trace, turn, ts, source, origin, provider, type, payload] of c.rows) {
    const seq = (seqs.get(trace) ?? 0) + 1;
    seqs.set(trace, seq);
    insert.run(trace, seq, turn, R + ts, source, origin, provider, type, JSON.stringify(payload));
  }
  const f = c.facts;
  const deps = {
    traceDb: db,
    sessionOf: (id: string) => f.sessions?.[id] ?? id,
    projectPathOf: (id: string) => f.paths?.[id] ?? null,
    projectNameOf: (path: string) => f.projects?.[path] ?? null,
    providerOf: (id: string) => f.providers?.[id] ?? null,
    titleOf: (id: string) => f.titles?.[id] ?? null,
    isAssistant: (id: string) => (f.assistants ?? []).includes(id),
    isDesign: (id: string) => (f.designs ?? []).includes(id),
    managerOf: (path: string) => f.managers?.[path] ?? null,
    parentOf: (id: string) => f.parents?.[id] ?? null,
    openCardsOf: (id: string) => f.cards?.[id] ?? 0,
    taskOutputWrittenSince: (s: string, t: string) => (f.outputs ?? []).some(([a, b]: [string, string]) => a === s && b === t),
  };
  const window = { since: R + c.since, restartAt: R };
  const cutOff = findInterruptedChats(deps, window);
  const background = findBackgroundWorkChats(deps, { ...window, ...(c.runEnd !== null ? { runEnd: R + c.runEnd } : {}) }, new Set(cutOff.allIds));
  const combined = withKilledTasks(cutOff, background);
  return { name: c.name, cutOff: { chats: combined.chats, more: combined.more }, background: { chats: background.chats, more: background.more } };
});

const commands = input.commands.map((c: string) => scrubCommand(c));
const lines = input.lines.map(([text, max]: [string, number]) => firstLine(text, max) ?? null);
console.log(JSON.stringify({ cases, commands, lines }, null, 1));
