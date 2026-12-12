// Runs the card-reply follow-up corpus through the pinned TypeScript service (b22b8718 at ~/Projects/ppm) and prints what it says:
// the block predicates, the text cut, the answer taken from a turn's blocks, the Telegram follow-up text, and a tracker driven
// through a scripted sequence of events on a fake clock. The Rust port (ppm-server/src/assistant/telegram/followup_*.rs) replays
// the same scenario and must print the same.
// Usage: PPM_HOME=$(mktemp -d) bun followup-trace.ts followup-traces/<name>.json > followup-traces/<name>.golden.json
// PPM_TS_REF_DIR names another TS checkout. tracker.golden.json was recorded from main bf4c50172 (d7789e8a0 puts
// `clientMessageId` in each delivered result; the pin does not have it yet); pure.golden.json prints the same on both.
// Drop the `[config] …` line the TS setup prints first.
// A string written as {"$repeat": ["ab ", 3]} stands for "ab ab ab ", so the long cases stay readable.
import { readFileSync } from "node:fs";

const REF = process.env.PPM_TS_REF_DIR ?? "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const tr = await import(`${REF}/src/services/assistant-cards/card-reply-followup-tracker.ts`);
const fmt = await import(`${REF}/src/services/assistant-telegram/assistant-telegram-followup-format.ts`);
const links = await import(`${REF}/src/services/assistant-telegram/assistant-telegram-links.ts`);

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8"), (_key, value) =>
  value && typeof value === "object" && Array.isArray(value.$repeat) ? String(value.$repeat[0]).repeat(value.$repeat[1]) : value);

const out: Record<string, unknown[]> = { blocks: [], cuts: [], answers: [], urls: [], formats: [], pointers: [], answerCards: [], trackers: [] };

for (const [i, b] of (scenario.blocks ?? []).entries()) out.blocks!.push({ i, throwaway: tr.isThrowawayBlock(b), confirmation: tr.isConfirmationBlock(b) });
for (const [i, c] of (scenario.cuts ?? []).entries()) out.cuts!.push({ i, ...tr.cutFollowupText(c.text, c.max, c.overflow ?? false) });
for (const [i, c] of (scenario.answers ?? []).entries()) {
  out.answers!.push({ i, name: c.name ?? null, ...tr.answerOf({ blocks: c.blocks, size: 0, sawTool: c.sawTool ?? false, overflow: c.overflow ?? false }, c.openedCard ?? false) });
}
for (const [i, u] of (scenario.urls ?? []).entries()) out.urls!.push({ i, url: u, public: links.isPublicHttpsUrl(u), placed: links.placeLink(u) });
for (const [i, c] of (scenario.formats ?? []).entries()) out.formats!.push({ i, name: c.name ?? null, ...fmt.formatCardFollowup({ overflow: false, projectName: null, url: null, ...c.input }) });
for (const [i, c] of (scenario.pointers ?? []).entries()) out.pointers!.push({ i, ...fmt.formatNewCardPointer(c) });
for (const [i, c] of (scenario.answerCards ?? []).entries()) out.answerCards!.push({ i, answer: tr.isAnswerCard(c) });

for (const [i, c] of (scenario.trackers ?? []).entries()) {
  let t = c.start ?? 1_000_000;
  const timers: Array<{ at: number; fn: () => void; live: boolean; seq: number }> = [];
  const canonical: Record<string, string> = c.canonical ?? {};
  const turns = new Map<string, string | undefined>();
  const busy = new Set<string>();
  let delivered: unknown[] = [];
  let unanswered: unknown[] = [];
  const tracker = tr.createFollowupTracker({
    canonical: (s: string) => canonical[s] ?? s,
    isIdle: (s: string) => !busy.has(s),
    turnId: (s: string) => turns.get(s),
    now: () => t,
    setTimer(fn: () => void, ms: number) {
      const timer = { at: t + Math.max(0, ms), fn, live: true, seq: timers.length };
      timers.push(timer);
      return () => { timer.live = false; };
    },
    deliver: (r: unknown) => delivered.push(r),
    ...(c.graceMs !== undefined ? { graceMs: c.graceMs } : {}),
    ...(c.maxAgeMs !== undefined ? { maxAgeMs: c.maxAgeMs } : {}),
    ...(c.deliverEmpty ? { deliverEmpty: true } : {}),
    ...(c.onUnanswered ? { onUnanswered: (r: unknown) => unanswered.push(r) } : {}),
  });
  const handles = new Map<string, any>();
  const steps: unknown[] = [];
  for (const s of c.steps) {
    let result: unknown = null;
    if (s.expect) handles.set(s.as ?? s.expect.clientMessageId, tracker.expect(s.expect));
    else if (s.flood) for (let n = 0; n < s.flood.n; n++) tracker.expect({ cardId: `c${n}`, clientMessageId: `f${n}`, origin: { channel: "ppm" }, sessionId: s.flood.session });
    else if (s.attach !== undefined)handles.get(s.attach).attach(s.delivered ?? undefined);
    else if (s.abandon !== undefined) handles.get(s.abandon).abandon();
    else if (s.stream) tracker.onStream(s.stream[0], s.stream[1]);
    else if (s.ended) tracker.onTurnEnded(s.ended[0], s.ended[1] ?? {});
    else if (s.card) tracker.onCardCreated(s.card);
    else if (s.migrated) tracker.onMigrated(s.migrated[0], s.migrated[1]);
    else if (s.turn) turns.set(s.turn[0], s.turn[1] ?? undefined);
    else if (s.idle) { if (s.idle[1]) busy.delete(s.idle[0]); else busy.add(s.idle[0]); }
    else if (s.answering !== undefined) result = tracker.answering(s.answering);
    else if (s.clear) tracker.clear();
    else if (s.advance !== undefined) {
      const until = t + s.advance;
      for (;;) {
        const due = timers.filter((x) => x.live && x.at <= until).sort((a, b) => a.at - b.at || a.seq - b.seq)[0];
        if (!due) break;
        due.live = false;
        t = Math.max(t, due.at);
        due.fn();
      }
      t = until;
    } else if (s.at !== undefined) t = s.at;
    steps.push({ delivered, unanswered, size: tracker.size(), result });
    delivered = [];
    unanswered = [];
  }
  out.trackers!.push({ i, name: c.name ?? null, steps });
}

console.log(JSON.stringify(out, null, 1));
process.exit(0);
