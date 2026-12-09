/**
 * A separate process for the one-instance tests (`process-lock.test.ts`,
 * `ppm-instance-locks.test.ts`, `supervisor-watchdog-start-race.test.ts`): a lock held by the test
 * process itself proves nothing about two processes. Prints one JSON line with what it got, then
 * holds (until killed) or exits, as the mode says.
 *
 *   bun instance-lock-driver.ts hold <lockPath>                    take the lock, hold until killed
 *   bun instance-lock-driver.ts race <lockPath> <atEpochMs>        take it at that instant, hold 1.5 s
 *   bun instance-lock-driver.ts supervisor <dir> <dbFile> <waitMs> claim as a supervisor, hold until killed
 *   bun instance-lock-driver.ts watchdog <dir> <startsLog>         one watchdog run whose start sleeps 1.5 s
 */
import { appendFileSync } from "node:fs";

const [mode, a, b, c] = process.argv.slice(2);
const say = (o: unknown) => console.log(JSON.stringify({ pid: process.pid, ...(o as object) }));
const forever = () => new Promise<never>(() => {});

if (mode === "hold") {
  const { tryHoldProcessLock } = await import("../../src/services/process-lock.ts");
  const r = tryHoldProcessLock(a!);
  say({ status: r.status, holderPid: r.status === "busy" ? r.holderPid : null });
  await forever();
} else if (mode === "race") {
  const { tryHoldProcessLock } = await import("../../src/services/process-lock.ts");
  await Bun.sleep(Math.max(0, Number(b) - Date.now()));
  const r = tryHoldProcessLock(a!);
  say({ status: r.status });
  await Bun.sleep(1500);
  process.exit(0);
} else if (mode === "supervisor") {
  const { claimSupervisorInstance } = await import("../../src/services/ppm-instance-locks.ts");
  const r = await claimSupervisorInstance(b!, Number(c), a!);
  say({ status: r.status, holderPid: r.status === "busy" ? r.holderPid : null });
  await forever();
} else if (mode === "watchdog") {
  const { runEnsureSupervisor } = await import("../../src/services/supervisor-watchdog/ensure-supervisor.ts");
  const d = await runEnsureSupervisor({
    ppmDir: a!,
    // What a real start costs after a boot is the window the second run used to fall into.
    start: async () => { appendFileSync(b!, `${process.pid}\n`); await Bun.sleep(1500); },
    notifyGaveUp: async () => {},
  });
  say({ decision: d });
  process.exit(0);
} else {
  console.error(`unknown mode ${mode}`);
  process.exit(2);
}
