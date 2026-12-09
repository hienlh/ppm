/**
 * `irm https://ppm.sh/install.ps1 | iex` (ppm.sh redirects to `scripts/install.ps1` on main) must
 * not install an archive whose SHA-256 does not match the release's SHA256SUMS — the in-app
 * upgrade already refuses one (`binary-upgrade-download.ts`), the installer used to extract
 * whatever it downloaded.
 */
import { describe, expect, it } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const SCRIPT = resolve(import.meta.dir, "../../../scripts/install.ps1");
const source = readFileSync(SCRIPT, "utf8");
const onWindows = process.platform === "win32";
const ARCHIVE = "ppm-windows-x64.zip";

function runPowerShell(file: string, args: string[]): { code: number | null; out: string } {
  const r = Bun.spawnSync({
    cmd: ["powershell", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", file, ...args],
    stdout: "pipe", stderr: "pipe",
  });
  return { code: r.exitCode, out: r.stdout.toString() + r.stderr.toString() };
}

describe("install.ps1 checksum", () => {
  it("verifies the archive before anything is extracted or copied", () => {
    const verify = source.indexOf("Assert-PpmChecksum $TmpZip");
    expect(verify).toBeGreaterThan(-1);
    expect(source.indexOf("Expand-Archive")).toBeGreaterThan(verify);
    expect(source.indexOf("Copy-Item")).toBeGreaterThan(verify);
    expect(source).toContain(`releases/download/$Tag/SHA256SUMS`);
  });
});

describe.skipIf(!onWindows)("install.ps1 checksum (Windows PowerShell)", () => {
  const fn = source.match(/^function Assert-PpmChecksum[\s\S]*?^}/m)?.[0];

  function check(sums: string): { code: number | null; out: string } {
    const dir = mkdtempSync(join(tmpdir(), "ppm-install-sum-"));
    try {
      const archive = join(dir, ARCHIVE);
      writeFileSync(archive, "archive bytes");
      const sumsFile = join(dir, "SHA256SUMS");
      writeFileSync(sumsFile, sums);
      const test = join(dir, "check.ps1");
      writeFileSync(test, [
        "param($Archive, $Sums)",
        "$ErrorActionPreference = 'Stop'",
        fn!,
        "try { Assert-PpmChecksum $Archive (Get-Content -Raw -LiteralPath $Sums) 'ppm-windows-x64.zip'; 'VERIFIED' } catch { \"REFUSED: $($_.Exception.Message)\" }",
      ].join("\r\n"));
      return runPowerShell(test, [archive, sumsFile]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }
  const good = createHash("sha256").update("archive bytes").digest("hex");

  it("accepts the hash SHA256SUMS lists, in sha256sum's own format", () => {
    expect(fn).toBeDefined();
    const r = check(`${"0".repeat(64)}  ppm-linux-x64.tar.gz\r\n${good.toUpperCase()} *${ARCHIVE}\r\n`);
    expect(r.out).toContain("VERIFIED");
  }, 30_000);

  it("refuses a hash that does not match", () => {
    const r = check(`${"a".repeat(64)}  ${ARCHIVE}\n`);
    expect(r.out).toContain("REFUSED: checksum mismatch");
  }, 30_000);

  it("refuses when SHA256SUMS has no entry for the archive", () => {
    const r = check(`${good}  ppm-linux-x64.tar.gz\n`);
    expect(r.out).toContain("REFUSED: SHA256SUMS has no entry");
  }, 30_000);

  /**
   * The whole script, with GitHub replaced: `Invoke-RestMethod` and `curl.exe` are shadowed by
   * functions (PowerShell resolves a function before a cmdlet or a program). Only failing runs
   * are driven end to end, because a successful one writes the user's PATH.
   */
  function runInstaller(opts: { sums?: string; sumsDownloadFails?: boolean }) {
    const work = mkdtempSync(join(tmpdir(), "ppm-install-run-"));
    mkdirSync(join(work, "fake"));
    const zip = join(work, "fake", ARCHIVE);
    writeFileSync(zip, "archive bytes");
    const sums = join(work, "fake", "SHA256SUMS");
    writeFileSync(sums, opts.sums ?? "");
    const wrapper = join(work, "fake", "run.ps1");
    writeFileSync(wrapper, [
      "param($Work, $Script, $FakeZip, $FakeSums, $SumsFails)",
      "$env:TEMP = $Work",
      "$env:PPM_INSTALL_DIR = \"$Work\\bin\"",
      // A plain function (no [Parameter]) so `-ErrorAction` lands in $args instead of clashing
      // with the common parameter an advanced function gets.
      "function Invoke-RestMethod { param($Uri)",
      "  if ($Uri -like '*releases/latest') { return [pscustomobject]@{ tag_name = 'v9.9.9' } }",
      "  throw 'unexpected request' }",
      "function curl.exe {",
      "  $o = $null; for ($i = 0; $i -lt $args.Count; $i++) { if ($args[$i] -eq '-o') { $o = $args[$i + 1] } }",
      "  $url = $args[$args.Count - 1]",
      "  if ($url -like '*/SHA256SUMS') { if ($SumsFails -eq '1') { $global:LASTEXITCODE = 22; return }; Copy-Item $FakeSums $o }",
      "  else { Copy-Item $FakeZip $o }",
      "  $global:LASTEXITCODE = 0 }",
      "& $Script",
      "\"EXIT=$LASTEXITCODE\"",
    ].join("\r\n"));
    try {
      const r = runPowerShell(wrapper, [work, SCRIPT, zip, sums, opts.sumsDownloadFails ? "1" : "0"]);
      return {
        ...r,
        installed: existsSync(join(work, "bin", "ppm.exe")),
        leftovers: existsSync(join(work, "ppm-install.zip")) || existsSync(join(work, "ppm-extract")),
      };
    } finally {
      rmSync(work, { recursive: true, force: true });
    }
  }

  it("stops, installing nothing, when the downloaded archive does not match SHA256SUMS", () => {
    const r = runInstaller({ sums: `${"a".repeat(64)}  ${ARCHIVE}\n` });
    expect(r.out).toContain("Checksum verification failed");
    expect(r.out).toContain("EXIT=1");
    expect(r.installed).toBe(false);
    expect(r.leftovers).toBe(false);
  }, 60_000);

  it("stops, installing nothing, when SHA256SUMS cannot be downloaded", () => {
    const r = runInstaller({ sumsDownloadFails: true });
    expect(r.out).toContain("Could not download SHA256SUMS");
    expect(r.out).toContain("EXIT=1");
    expect(r.installed).toBe(false);
    expect(r.leftovers).toBe(false);
  }, 60_000);
});
