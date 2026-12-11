/**
 * The supervisor imports the Cloud WS module in one place only, `loadCloudWs`, and its upgrade and
 * shutdown paths use the handle that keeps.
 *
 * By the time a supervisor exits for an upgrade, npm or bun has replaced the package under it. On
 * Bun 1.3.x a second import of a file that existed at start and is gone now never settles (the
 * first rejects), and the supervisor imported `cloud-ws.service.ts` twice on that path — so a
 * 0.27 supervisor upgraded to 0.28, whose package has no such file, hung instead of exiting for
 * systemd to restart it. Bun 1.4 rejects both imports, so this cannot be reproduced under the
 * runtime the suite uses; the source is what is checked.
 */
import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const SRC = readFileSync(resolve(import.meta.dir, "../../../src/services/supervisor.ts"), "utf-8");

/** The body of the top-level function named `name`, up to the next top-level declaration. */
function fnBody(name: string): string {
  const start = SRC.search(new RegExp(`^(export )?(async )?function ${name}\\b`, "m"));
  expect(start).toBeGreaterThanOrEqual(0);
  const rest = SRC.slice(start + 1);
  const end = rest.search(/^(export |async |function |const |let |type |\/\/ ─)/m);
  return SRC.slice(start, end === -1 ? undefined : start + 1 + end);
}

describe("supervisor Cloud WS handle", () => {
  it("imports cloud-ws.service.ts only inside loadCloudWs", () => {
    // `typeof import(...)` is a type and loads nothing.
    const imports = [...SRC.matchAll(/(?<!typeof )import\(\s*["']\.\/cloud-ws\.service\.ts["']\s*\)/g)];
    expect(imports).toHaveLength(1);
    expect(fnBody("loadCloudWs")).toContain('import("./cloud-ws.service.ts")');
  });

  it.each(["selfReplace", "notifyStateChange", "shutdown"])("%s loads nothing, it uses the handle", (name) => {
    const body = fnBody(name);
    expect(body).not.toContain("cloud-ws.service");
    expect(body).not.toContain("loadCloudWs(");
  });
});
