/**
 * `ppm start` (and the Task Scheduler watchdog, which goes through it) starts the supervisor with
 * PowerShell `Start-Process` and must return as soon as it has, not when the supervisor exits.
 * With the PID read from PowerShell's stdout pipe, Bun 1.4.4 waited for the child to close the
 * inherited pipe: a 20 s child kept it 20,228 ms, and a real `ppm start` never returned.
 */
import { describe, expect, it } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { detachedStartScript, psQuote, startDetachedOnWindows } from "../../../src/services/windows-detached-start.ts";

const onWindows = process.platform === "win32";

describe("detachedStartScript", () => {
  it("passes one command line, quoted for the child and for PowerShell, and stands in for an empty argument", () => {
    expect(psQuote("it's")).toBe("'it''s'");
    // PowerShell also closes a single-quoted string at ‘ ’ ‚ ‛.
    expect(psQuote("C:\\Users\\O’Brien")).toBe("'C:\\Users\\O’’Brien'");
    expect(psQuote("‘a‚b‛")).toBe("'‘‘a‚‚b‛‛'");
    const script = detachedStartScript(
      { exe: "C:\\b\\bun.exe", args: ["run", "C:\\x y\\s.ts", "", "it's"], stdoutPath: "C:\\o.log", stderrPath: "C:\\e.log" },
      "C:\\t\\pid.txt", "C:\\t\\error.txt",
    );
    // Not an array: PowerShell 5.1 joins an array with spaces and would split "C:\x y\s.ts".
    expect(script).toContain(`-FilePath 'C:\\b\\bun.exe' -ArgumentList 'run "C:\\x y\\s.ts" _ it''s'`);
    expect(script).toContain("Set-Content -LiteralPath 'C:\\t\\pid.txt' -Value $p.Id");
    expect(script).toContain("Set-Content -LiteralPath 'C:\\t\\error.txt' -Value $_.Exception.Message");
    expect(script).not.toContain("Write-Output");
  });
});

describe.skipIf(!onWindows)("startDetachedOnWindows (Windows)", () => {
  it("hands the child a script path with a space, and every other argument, intact", async () => {
    // The npm install under the user "Games Room" ran `bun run C:\Users\Games Room\…\supervisor.ts`
    // through here and the supervisor died with `Module not found "C:\Users\Games"`. The folder
    // also holds the log paths, which is where a typographic quote (O’Brien) broke the script.
    const dir = mkdtempSync(join(tmpdir(), "ppm detached Hiền O’Brien & it's "));
    const script = join(dir, "probe script.ts");
    const out = join(dir, "argv.json");
    writeFileSync(script, `require("node:fs").writeFileSync(process.argv[2], JSON.stringify(process.argv.slice(3)));\n`);
    const args = ["8080", "", 'say "hi"', "C:\\Games Room\\", "it’s 100% $(x) `y`"];
    try {
      const started = startDetachedOnWindows({
        exe: process.execPath,
        args: ["run", script, out, ...args],
        stdoutPath: join(dir, "out.log"),
        stderrPath: join(dir, "err.log"),
      });
      expect(started).toHaveProperty("pid");
      const deadline = Date.now() + 20_000;
      while (!existsSync(out) && Date.now() < deadline) await Bun.sleep(100);
      expect(JSON.parse(readFileSync(out, "utf8"))).toEqual(args.map((a) => a || "_"));
    } finally {
      try { rmSync(dir, { recursive: true, force: true }); } catch { /* child may still hold its logs */ }
    }
  }, 30_000);

  it("returns the PID at once while the child keeps running", () => {
    const dir = mkdtempSync(join(tmpdir(), "ppm-detached-test-"));
    const t0 = performance.now();
    const started = startDetachedOnWindows({
      exe: process.execPath,
      args: ["-e", "setTimeout(() => {}, 20000)"],
      stdoutPath: join(dir, "out.log"),
      stderrPath: join(dir, "err.log"),
    });
    const ms = performance.now() - t0;
    try {
      expect("pid" in started).toBe(true);
      const pid = (started as { pid: number }).pid;
      expect(() => process.kill(pid, 0)).not.toThrow();
      // PowerShell's own start-up is ~200 ms; waiting on the child would take its whole 20 s.
      expect(ms).toBeLessThan(10_000);
      process.kill(pid);
    } finally {
      try { rmSync(dir, { recursive: true, force: true }); } catch { /* child may still hold its logs */ }
    }
  }, 30_000);

  it("reports why when the program cannot be started", () => {
    const dir = mkdtempSync(join(tmpdir(), "ppm-detached-test-"));
    const started = startDetachedOnWindows({
      exe: join(dir, "no-such-program.exe"),
      args: [],
      stdoutPath: join(dir, "out.log"),
      stderrPath: join(dir, "err.log"),
    });
    expect("error" in started).toBe(true);
    expect((started as { error: string }).error.length).toBeGreaterThan(0);
    rmSync(dir, { recursive: true, force: true });
  }, 30_000);
});
