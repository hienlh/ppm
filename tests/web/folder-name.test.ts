/** A project is named after its folder, whichever separator the host's path uses (ppm/282). */
import { describe, expect, it } from "bun:test";
import { folderName } from "../../src/web/lib/utils";

describe("folderName", () => {
  const cases: [string, string][] = [
    ["D:\\AI\\AI - Nxsys", "AI - Nxsys"],
    ["D:\\AI\\AI - Nxsys\\", "AI - Nxsys"],
    ["C:/work/app/", "app"],
    ["\\\\nas\\share\\team", "team"],
    ["/home/me/app", "app"],
    ["/home/me/app/", "app"],
    ["D:\\", "D:"],
    ["/", ""],
  ];
  for (const [path, name] of cases) it(`${JSON.stringify(path)} is ${JSON.stringify(name)}`, () => expect(folderName(path)).toBe(name));
});
