import { afterAll, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { killHard, startDriver } from "../../helpers/instance-lock-processes.ts";

/**
 * 09/12/2026: after a reboot the watchdog task ran twice, 12 s apart. The first run was still
 * on its way to starting PPM (~20 s after a boot) when the second read the same stale
 * status.json, decided PPM was down too, and started a second PPM on the same database. Both
 * read the Telegram bot, and every message was answered twice. Here two real watchdog runs race
 * the same way; the start stands in for the slow real one.
 */
describe("two watchdog runs at once", () => {
  const made: string[] = [];
  const scratch = () => {
    const dir = mkdtempSync(join(tmpdir(), "watchdog-race-"));
    made.push(dir);
    // The previous run died at the reboot: status.json still says running, its supervisor is gone.
    writeFileSync(join(dir, "status.json"), JSON.stringify({ supervisorPid: 2 ** 30, pid: 2 ** 30 - 1, state: "running" }));
    return dir;
  };
  afterAll(() => { for (const d of made) rmSync(d, { recursive: true, force: true }); });
  const startsIn = (log: string) => existsSync(log) ? readFileSync(log, "utf-8").trim().split("\n").filter(Boolean) : [];

  it("start PPM once: the second run finds the first one starting it", async () => {
    const dir = scratch();
    const log = join(dir, "starts.log");
    const first = startDriver(["watchdog", dir, log], dir);
    await Bun.sleep(300);
    const second = startDriver(["watchdog", dir, log], dir);
    const decisions = (await Promise.all([first.line, second.line])).map((l) => l.decision as { action: string; reason?: string });
    expect(startsIn(log).length).toBe(1);
    expect(decisions.filter((d) => d.action === "start").length).toBe(1);
    expect(decisions).toContainEqual({ action: "none", reason: "starting" });
  });

  it("leave PPM alone when a supervisor holds the database that status.json does not name", async () => {
    const dir = scratch();
    const log = join(dir, "starts.log");
    const stray = startDriver(["supervisor", dir, "ppm.db", "0"], dir);
    expect((await stray.line).status).toBe("held");
    const run = startDriver(["watchdog", dir, log], dir);
    expect((await run.line).decision).toEqual({ action: "none", reason: "running" });
    expect(startsIn(log)).toEqual([]);
    await killHard(stray.proc);
  });

  it("start PPM again once that supervisor is killed hard", async () => {
    const dir = scratch();
    const log = join(dir, "starts.log");
    const old = startDriver(["supervisor", dir, "ppm.db", "0"], dir);
    expect((await old.line).status).toBe("held");
    await killHard(old.proc);
    const run = startDriver(["watchdog", dir, log], dir);
    expect(((await run.line).decision as { action: string }).action).toBe("start");
    expect(startsIn(log).length).toBe(1);
  });
});
