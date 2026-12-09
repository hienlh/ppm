import { afterAll, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import {
  claimSupervisorInstance, dbFileForProfile, handOffSupervisorInstance, holdStartLock,
  reclaimSupervisorInstance, startLockPath, supervisorLockHolder, supervisorLockPath,
} from "../../../src/services/ppm-instance-locks.ts";
import { processLockHeld, tryHoldProcessLock } from "../../../src/services/process-lock.ts";
import { killHard, startDriver } from "../../helpers/instance-lock-processes.ts";

/**
 * One supervisor per database, through every way one starts or stops: a second start, a
 * self-replace (upgrade, memory recycle), a hard kill (`ppm stop --kill`, a crash), and a dev
 * instance on its own database. The test process plays the running supervisor; drivers play the
 * others.
 */
describe("one PPM per database", () => {
  const dir = mkdtempSync(join(tmpdir(), "instance-locks-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));

  it("names the database file each profile uses", () => {
    expect(dbFileForProfile(undefined)).toBe("ppm.db");
    expect(dbFileForProfile("dev")).toBe("ppm.dev.db");
    expect(supervisorLockPath("ppm.db", dir)).toBe(join(dir, "supervisor.ppm.db.lock"));
    expect(startLockPath("ppm.dev.db", dir)).toBe(join(dir, "start.ppm.dev.db.lock"));
  });

  it("refuses a second supervisor on the same database, naming the first", async () => {
    const first = startDriver(["supervisor", dir, "ppm.db", "0"], dir);
    expect((await first.line).status).toBe("held");
    const second = startDriver(["supervisor", dir, "ppm.db", "500"], dir);
    expect(await second.line).toMatchObject({ status: "busy", holderPid: first.proc.pid });
    await killHard(second.proc);
    await killHard(first.proc);
  });

  it("lets a dev instance run beside the real one: the locks are per database", async () => {
    const real = startDriver(["supervisor", dir, "ppm.db", "0"], dir);
    expect((await real.line).status).toBe("held");
    const dev = startDriver(["supervisor", dir, "ppm.dev.db", "0"], dir);
    expect((await dev.line).status).toBe("held");
    await killHard(dev.proc);
    await killHard(real.proc);
  });

  it("is free for the next start once the supervisor is killed hard (ppm stop --kill, a crash)", async () => {
    const old = startDriver(["supervisor", dir, "ppm.db", "0"], dir);
    expect((await old.line).status).toBe("held");
    await killHard(old.proc);
    const next = startDriver(["supervisor", dir, "ppm.db", "0"], dir);
    expect((await next.line).status).toBe("held");
    await killHard(next.proc);
  });

  it("self-replace: the replacement waits, and gets the lock when the old supervisor hands it over", async () => {
    expect((await claimSupervisorInstance("ppm.db", 0, dir)).status).toBe("held");
    const replacement = startDriver(["supervisor", dir, "ppm.db", "5000"], dir);
    await Bun.sleep(600);
    expect(processLockHeld(supervisorLockPath("ppm.db", dir)).holderPid).toBe(process.pid);
    handOffSupervisorInstance();
    expect(await replacement.line).toMatchObject({ status: "held" });
    // A replacement that never took over is killed; the old supervisor carries on with the lock.
    await killHard(replacement.proc);
    const back = await reclaimSupervisorInstance(5000, dir);
    expect(back?.status).toBe("held");
    expect(processLockHeld(supervisorLockPath("ppm.db", dir)).holderPid).toBe(process.pid);
    handOffSupervisorInstance();
  });

  it("ppm stop --kill finds a supervisor status.json does not name, by the lock it holds", async () => {
    const own = mkdtempSync(join(dir, "stray-"));
    expect(await supervisorLockHolder("ppm.db", own)).toBeNull();
    const stray = startDriver(["supervisor", own, "ppm.db", "0"], own);
    expect((await stray.line).status).toBe("held");
    expect(await supervisorLockHolder("ppm.db", own)).toBe(stray.proc.pid);
    // The pid file beside the lock is only a hint: with no holder, nothing is named, whatever it says.
    await killHard(stray.proc);
    expect(await supervisorLockHolder("ppm.db", own)).toBeNull();
  });

  it("start lock: the watchdog that took it may call startServer, which asks again; a second starter may not", async () => {
    const first = holdStartLock("ppm.db", dir);
    expect(first.status).toBe("held");
    expect(holdStartLock("ppm.db", dir).status).toBe("held");
    const other = startDriver(["hold", startLockPath("ppm.db", dir)], dir);
    expect((await other.line).status).toBe("busy");
    await killHard(other.proc);
    if (first.status === "held") first.lock.release();
    const later = tryHoldProcessLock(startLockPath("ppm.db", dir));
    expect(later.status).toBe("held");
    if (later.status === "held") later.lock.release();
  });
});
