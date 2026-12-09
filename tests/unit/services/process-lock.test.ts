import { afterAll, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { heldHere, holdProcessLock, processLockHeld, tryHoldProcessLock } from "../../../src/services/process-lock.ts";
import { killHard, startDriver } from "../../helpers/instance-lock-processes.ts";

/**
 * The lock behind "one PPM per database". Every case that matters is between real processes: a
 * lock held by this test process says nothing about another one.
 */
describe("process lock", () => {
  const dir = mkdtempSync(join(tmpdir(), "process-lock-"));
  afterAll(() => rmSync(dir, { recursive: true, force: true }));
  let n = 0;
  const fresh = () => join(dir, `lock-${n++}.lock`);

  it("refuses a second process while one holds it, and names the holder", async () => {
    const path = fresh();
    const holder = startDriver(["hold", path], dir);
    expect((await holder.line).status).toBe("held");
    const r = tryHoldProcessLock(path);
    expect(r.status).toBe("busy");
    expect(r.status === "busy" && r.holderPid).toBe(holder.proc.pid);
    expect(processLockHeld(path)).toEqual({ held: true, holderPid: holder.proc.pid });
    await killHard(holder.proc);
  });

  it("is free again the moment its holder is killed hard (crash, taskkill /F, SIGKILL)", async () => {
    const path = fresh();
    const holder = startDriver(["hold", path], dir);
    expect((await holder.line).status).toBe("held");
    await killHard(holder.proc);
    const r = tryHoldProcessLock(path);
    expect(r.status).toBe("held");
    if (r.status === "held") r.lock.release();
  });

  it("is taken by exactly one of several processes asking at the same instant", async () => {
    const path = fresh();
    const at = Date.now() + 800;
    const racers = Array.from({ length: 4 }, () => startDriver(["race", path, String(at)], dir));
    const got = await Promise.all(racers.map((r) => r.line));
    await Promise.all(racers.map((r) => r.proc.exited));
    expect(got.filter((g) => g.status === "held").length).toBe(1);
    expect(got.filter((g) => g.status === "busy").length).toBe(3);
  });

  it("excludes a second holder inside the process that holds it", () => {
    const path = fresh();
    const first = tryHoldProcessLock(path);
    expect(first.status).toBe("held");
    expect(tryHoldProcessLock(path).status).toBe("busy");
    expect(heldHere(path)).not.toBeNull();
    if (first.status === "held") first.lock.release();
    expect(heldHere(path)).toBeNull();
    const again = tryHoldProcessLock(path);
    expect(again.status).toBe("held");
    if (again.status === "held") again.lock.release();
  });

  it("is not fooled by a holder file left behind: only the OS lock counts", () => {
    const path = fresh();
    // What the old `.start-lock` treated as proof: a pid file. Here it names a live process.
    writeFileSync(`${path}.pid`, String(process.pid));
    const r = tryHoldProcessLock(path);
    expect(r.status).toBe("held");
    if (r.status === "held") r.lock.release();
  });

  it("reports a path it cannot lock as an error, not as held by someone", () => {
    const path = join(dir, "a-folder.lock");
    mkdirSync(path);
    const r = tryHoldProcessLock(path);
    expect(r.status).toBe("error");
    expect(processLockHeld(path).held).toBe(false);
  });

  it("waits for a holder that lets go", async () => {
    const path = fresh();
    const holder = startDriver(["hold", path], dir);
    expect((await holder.line).status).toBe("held");
    setTimeout(() => { void killHard(holder.proc); }, 400);
    const t0 = Date.now();
    const r = await holdProcessLock(path, 5000, 100);
    expect(r.status).toBe("held");
    expect(Date.now() - t0).toBeGreaterThanOrEqual(300);
    if (r.status === "held") r.lock.release();
  });
});
