/**
 * Runs `tests/fixtures/instance-lock-driver.ts` as a real process and reads the one JSON line it
 * prints. The env passed is explicit: `Bun.spawn` without `env:` hands a child the environment the
 * test process started with, not the `PPM_HOME` test-setup wrote since.
 */
import { resolve } from "node:path";

const DRIVER = resolve(import.meta.dir, "..", "fixtures", "instance-lock-driver.ts");

export interface DriverProcess {
  proc: ReturnType<typeof spawnDriver>;
  /** The driver's JSON line, once it printed it. */
  line: Promise<Record<string, unknown>>;
}

function spawnDriver(args: string[], ppmHome: string) {
  return Bun.spawn([process.execPath, DRIVER, ...args], {
    stdout: "pipe",
    stderr: "inherit",
    env: { ...process.env, PPM_HOME: ppmHome },
  });
}

export function startDriver(args: string[], ppmHome: string): DriverProcess {
  const proc = spawnDriver(args, ppmHome);
  const line = (async () => {
    const reader = proc.stdout.getReader();
    let text = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (value) text += new TextDecoder().decode(value);
      const nl = text.indexOf("\n");
      if (nl >= 0) { reader.releaseLock(); return JSON.parse(text.slice(0, nl)) as Record<string, unknown>; }
      if (done) throw new Error(`driver ${args.join(" ")} printed nothing (exit ${await proc.exited})`);
    }
  })();
  return { proc, line };
}

/** Ends the process the way a crash or `taskkill /F` does: no exit handlers run. */
export async function killHard(proc: DriverProcess["proc"]): Promise<void> {
  if (process.platform === "win32") Bun.spawnSync(["taskkill", "/F", "/PID", String(proc.pid)]);
  else proc.kill("SIGKILL");
  await proc.exited;
}
