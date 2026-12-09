/**
 * `ppm autostart enable` run over SSH on a workgroup machine built the task principal from
 * `USERDOMAIN`, which there is the workgroup ("WORKGROUP\Games Room"), and schtasks refused it.
 * The account name read from the process token does not depend on the environment.
 */
import { afterEach, describe, expect, it } from "bun:test";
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
    const whoami = Bun.spawnSync({ cmd: ["whoami"], stdout: "pipe", stderr: "ignore" }).stdout.toString().trim();
    expect(name).toBeDefined();
    expect(name!.toLowerCase()).toBe(whoami.toLowerCase());
    expect(name!.toUpperCase().startsWith("WORKGROUP\\")).toBe(false);
  });
});
