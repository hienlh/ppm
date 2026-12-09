/**
 * `curl -fsSL https://ppm.sh/install | sh` (ppm.sh redirects to `scripts/install.sh` on main) must
 * not install an archive whose SHA-256 does not match the release's SHA256SUMS, the same rule as
 * install.ps1 and the in-app upgrade (`binary-upgrade-download.ts`).
 */
import { describe, expect, it } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";

const SCRIPT = resolve(import.meta.dir, "../../../scripts/install.sh");
const source = readFileSync(SCRIPT, "utf8");
const ARCHIVE = "ppm-linux-x64.tar.gz";

/** A POSIX sh. On Windows only Git's: `bash` on the PATH there can be WSL's. */
function findSh(): string | null {
  if (process.platform === "win32") {
    const git = "C:\\Program Files\\Git\\bin\\sh.exe";
    if (existsSync(git)) return git;
    const sh = Bun.which("sh");
    return sh && /\\Git\\/i.test(sh) ? sh : null;
  }
  return Bun.which("sh");
}
const SH = findSh();

function runSh(args: string[], env: Record<string, string> = {}): { code: number | null; out: string } {
  // Windows names it "Path": drop every spelling before setting PATH, or the child gets two.
  const base: Record<string, string | undefined> = { ...process.env };
  if ("PATH" in env) for (const k of Object.keys(base)) if (k.toUpperCase() === "PATH") delete base[k];
  const r = Bun.spawnSync({
    cmd: [SH!, ...args],
    env: { ...base, ...env },
    stdout: "pipe", stderr: "pipe",
  });
  return { code: r.exitCode, out: r.stdout.toString() + r.stderr.toString() };
}

describe("install.sh checksum", () => {
  it("verifies the archive before anything is extracted", () => {
    const verify = source.indexOf('ppm_verify_sha256 "$TMPFILE"');
    expect(verify).toBeGreaterThan(-1);
    expect(source.indexOf("tar -xzf")).toBeGreaterThan(verify);
    expect(source).toContain("releases/download/${TAG}/SHA256SUMS");
  });
});

describe.skipIf(!SH)("install.sh checksum (sh)", () => {
  const fn = source.match(/^ppm_verify_sha256\(\) \{[\s\S]*?^\}/m)?.[0];
  const good = createHash("sha256").update("archive bytes").digest("hex");

  function check(sums: string, name = ARCHIVE): { code: number | null; out: string } {
    const dir = mkdtempSync(join(tmpdir(), "ppm-install-sh-sum-"));
    try {
      writeFileSync(join(dir, "archive"), "archive bytes");
      writeFileSync(join(dir, "SHA256SUMS"), sums);
      const test = join(dir, "check.sh");
      writeFileSync(test, `${fn}\nif ppm_verify_sha256 "$1" "$2" "$3"; then echo VERIFIED; else echo REFUSED; fi\n`);
      return runSh([test, join(dir, "archive"), join(dir, "SHA256SUMS"), name]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  it("accepts the hash listed for the archive among other files, CRLF and '*' marker included", () => {
    expect(fn).toBeDefined();
    const sums = [
      `${"0".repeat(64)}  ppm-darwin-arm64.tar.gz`,
      `${good.toUpperCase()} *${ARCHIVE}`,
      `${"1".repeat(64)}  ppm-windows-x64.zip`,
    ].join("\r\n") + "\r\n";
    expect(check(sums).out).toContain("VERIFIED");
  }, 30_000);

  it("refuses a hash that does not match", () => {
    const r = check(`${"a".repeat(64)}  ${ARCHIVE}\n`);
    expect(r.out).toContain("checksum mismatch");
    expect(r.out).toContain("REFUSED");
  }, 30_000);

  it("refuses when SHA256SUMS has no entry for the archive (a name that only contains it does not count)", () => {
    const r = check(`${good}  ${ARCHIVE}.old\n${good}  x-${ARCHIVE}\n`);
    expect(r.out).toContain("SHA256SUMS has no entry");
    expect(r.out).toContain("REFUSED");
  }, 30_000);

  /**
   * The whole script, with GitHub replaced by a `curl` and a `uname` earlier on PATH. Only failing
   * runs are driven end to end, because a successful one edits the shell profile under $HOME.
   */
  function runInstaller(opts: { sums?: string; sumsDownloadFails?: boolean }) {
    const work = mkdtempSync(join(tmpdir(), "ppm-install-sh-run-"));
    const fake = join(work, "fake");
    const tmp = join(work, "tmp");
    mkdirSync(fake);
    mkdirSync(tmp);
    writeFileSync(join(fake, "archive"), "archive bytes");
    writeFileSync(join(fake, "SHA256SUMS"), opts.sums ?? "");
    writeFileSync(join(fake, "uname"), `#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n`, { mode: 0o755 });
    writeFileSync(join(fake, "curl"), [
      "#!/bin/sh",
      'out=""; url=""',
      'while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift ;; http*) url="$1" ;; esac; shift; done',
      'case "$url" in',
      '  */releases/latest) echo \'{"tag_name": "v9.9.9"}\' ;;',
      '  */SHA256SUMS) [ "$FAKE_SUMS_FAILS" = 1 ] && exit 22; cp "$FAKE_DIR/SHA256SUMS" "$out" ;;',
      '  *.tar.gz) cp "$FAKE_DIR/archive" "$out" ;;',
      "  *) exit 22 ;;",
      "esac",
      "",
    ].join("\n"), { mode: 0o755 });
    try {
      // The fakes go first on PATH from inside sh: Git's sh on Windows puts its own /usr/bin ahead
      // of the PATH it was given, and `cd` + `pwd` turns the folder into sh's own path form.
      const r = runSh(["-c", 'PATH="$(cd "$FAKE_DIR" && pwd):$PATH" exec sh "$1"', "sh", SCRIPT], {
        FAKE_DIR: fake,
        FAKE_SUMS_FAILS: opts.sumsDownloadFails ? "1" : "0",
        PPM_INSTALL_DIR: join(work, "bin"),
        HOME: work,
        TMPDIR: tmp,
        PATH: `${fake}${delimiter}${process.env.PATH ?? process.env.Path ?? ""}`,
      });
      return {
        ...r,
        installed: existsSync(join(work, "bin", "ppm")),
        leftovers: readdirSync(tmp).length,
      };
    } finally {
      rmSync(work, { recursive: true, force: true });
    }
  }

  it("stops, installing nothing, when the downloaded archive does not match SHA256SUMS", () => {
    const r = runInstaller({ sums: `${"a".repeat(64)}  ${ARCHIVE}\n` });
    expect(r.out).toContain("Checksum verification failed");
    expect(r.code).toBe(1);
    expect(r.installed).toBe(false);
    expect(r.leftovers).toBe(0);
  }, 60_000);

  it("stops, installing nothing, when SHA256SUMS cannot be downloaded", () => {
    const r = runInstaller({ sumsDownloadFails: true });
    expect(r.out).toContain("Could not download SHA256SUMS");
    expect(r.code).toBe(1);
    expect(r.installed).toBe(false);
    expect(r.leftovers).toBe(0);
  }, 60_000);
});
