/**
 * `ppm autostart enable` run over SSH on a workgroup machine built the task principal from
 * `USERDOMAIN`, which there is the workgroup ("WORKGROUP\Games Room"), and schtasks refused it.
 * The account name read from the process token does not depend on the environment.
 */
import { afterEach, describe, expect, it } from "bun:test";
import { join } from "node:path";
import { readWindowsAccountName } from "../../../src/services/windows-account-name.ts";

const onWindows = process.platform === "win32";

describe("readWindowsAccountName", () => {
  it.skipIf(onWindows)("is undefined off Windows", async () => {
    expect(await readWindowsAccountName()).toBeUndefined();
  });
});

describe.skipIf(!onWindows)("readWindowsAccountName (Windows)", () => {
  const saved = process.env.USERDOMAIN;
  afterEach(() => {
    if (saved === undefined) delete process.env.USERDOMAIN;
    else process.env.USERDOMAIN = saved;
  });

  it("answers what whoami answers, whatever USERDOMAIN says", async () => {
    process.env.USERDOMAIN = "WORKGROUP";
    const name = await readWindowsAccountName();
    // Windows' own whoami by full path: Git's whoami.exe, earlier on PATH in Git Bash, prints the bare user.
    const whoamiExe = join(process.env.SystemRoot ?? "C:\\Windows", "System32", "whoami.exe");
    const whoami = Bun.spawnSync({ cmd: [whoamiExe], stdout: "pipe", stderr: "ignore" }).stdout.toString().trim();
    expect(name).toBeDefined();
    expect(name!.toLowerCase()).toBe(whoami.toLowerCase());
    expect(name!.toUpperCase().startsWith("WORKGROUP\\")).toBe(false);
  });
});
