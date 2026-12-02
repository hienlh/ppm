/**
 * Files between a Remote Desktop viewer and this machine, through PPM: names that cannot reach
 * outside Downloads, numbering instead of overwriting, the clipboard's file list read from a
 * stand-in PowerShell, and the restart that a person in PPM may ask for and an AI chat may not.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  numberedName,
  parseCopiedFiles,
  readCopiedFiles,
  restartMachine,
  safeFileName,
  saveToDownloads,
} from "../../../src/services/console-host/console-host-files.ts";
import { restartRefusal } from "../../../src/server/routes/console-host.ts";
import type { Runner } from "../../../src/services/host-info/spawn-runner.ts";

const dirs: string[] = [];
afterEach(() => { while (dirs.length) rmSync(dirs.pop()!, { recursive: true, force: true }); });
const scratch = () => { const d = mkdtempSync(join(tmpdir(), "ppm-ch-files-")); dirs.push(d); return d; };
const stream = (text: string) => new Response(text).body;

describe("names of sent files", () => {
  test.each([
    ["report.pdf", "report.pdf"],
    ["..\\..\\Windows\\win.ini", "win.ini"],
    ["../../etc/passwd", "passwd"],
    ["a<b>c:d|e?f*.txt", "a_b_c_d_e_f_.txt"],
    ["trailing dots... ", "trailing dots"],
    ["Báo cáo tháng 11.xlsx", "Báo cáo tháng 11.xlsx"],
    ["CON", "_CON"],
    ["nul.txt", "_nul.txt"],
    ["COM1", "_COM1"],
    ["COM¹", "_COM¹"],
    ["com².txt", "_com².txt"],
    ["LPT³", "_LPT³"],
    ["lpt¹.log", "_lpt¹.log"],
    ["CONIN$", "_CONIN$"],
    ["conout$.txt", "_conout$.txt"],
    ["COM10", "COM10"],
    ["CONINX", "CONINX"],
    ["..", null],
    ["", null],
    ["dir/", null],
  ])("%p → %p", (raw, want) => {
    expect(safeFileName(raw)).toBe(want);
  });

  test("a taken name is numbered before its extension", () => {
    expect(numberedName("report.pdf", 0)).toBe("report.pdf");
    expect(numberedName("report.pdf", 2)).toBe("report (2).pdf");
    expect(numberedName("archive.tar.gz", 1)).toBe("archive.tar (1).gz");
    expect(numberedName(".env", 1)).toBe(".env (1)");
    expect(numberedName("README", 3)).toBe("README (3)");
  });
});

describe("sending into Downloads", () => {
  test("lands under its own name, then numbered, never overwriting", async () => {
    const dl = scratch();
    writeFileSync(join(dl, "notes.txt"), "already here");
    const first = await saveToDownloads("notes.txt", stream("one"), async () => dl);
    const second = await saveToDownloads("..\\notes.txt", stream("two"), async () => dl);
    expect(first.path).toBe(join(dl, "notes (1).txt"));
    expect(second.path).toBe(join(dl, "notes (2).txt"));
    expect(readFileSync(join(dl, "notes.txt"), "utf8")).toBe("already here");
    expect(readFileSync(first.path, "utf8")).toBe("one");
    expect(readFileSync(second.path, "utf8")).toBe("two");
    expect(readdirSync(dl).sort()).toEqual(["notes (1).txt", "notes (2).txt", "notes.txt"]);
  });

  test("no name, or no Downloads folder, is refused", async () => {
    await expect(saveToDownloads("..", stream("x"), async () => scratch())).rejects.toMatchObject({ code: "EINVAL" });
    await expect(saveToDownloads("a.txt", stream("x"), async () => null)).rejects.toMatchObject({ code: "ENOENT" });
  });
});

describe("files copied on this machine", () => {
  const b64 = (v: unknown) => Buffer.from(JSON.stringify(v), "utf8").toString("base64");
  const fake = (stdout: string, code: number | null = 0): Runner & { argv: string[][] } => {
    const argv: string[][] = [];
    const run = (async (a: string[]) => { argv.push(a); return { stdout, stderr: "", code, timedOut: false }; }) as Runner & { argv: string[][] };
    run.argv = argv;
    return run;
  };

  test("the clipboard's file list, Vietnamese names intact", async () => {
    const run = fake(b64([
      { path: "C:\\Users\\me\\Tài liệu\\báo cáo.docx", name: "báo cáo.docx", isDir: false, size: 1234 },
      { path: "C:\\Users\\me\\Ảnh", name: "Ảnh", isDir: true, size: 0 },
    ]));
    const r = await readCopiedFiles(run, "win32");
    expect(r).toEqual({ supported: true, files: [
      { path: "C:\\Users\\me\\Tài liệu\\báo cáo.docx", name: "báo cáo.docx", size: 1234, isDir: false },
      { path: "C:\\Users\\me\\Ảnh", name: "Ảnh", size: 0, isDir: true },
    ] });
    expect(run.argv[0]![0]).toBe("powershell.exe");
    expect(run.argv[0]).toContain("-STA");
  });

  test("an empty clipboard, a single file, and malformed entries", () => {
    expect(parseCopiedFiles(b64([]))).toEqual([]);
    expect(parseCopiedFiles(b64({ path: "C:\\a.txt", name: "a.txt", isDir: false, size: 3 }))).toEqual([{ path: "C:\\a.txt", name: "a.txt", size: 3, isDir: false }]);
    expect(parseCopiedFiles(b64([{ path: 5 }, { name: "x" }, { path: "C:\\b", name: "b", size: -1 }]))).toEqual([{ path: "C:\\b", name: "b", size: 0, isDir: false }]);
    expect(parseCopiedFiles("not base64 json")).toEqual([]);
  });

  test("a failed read is reported, and other platforms have none", async () => {
    expect((await readCopiedFiles(fake("", 1), "win32")).error).toBe("could not read the clipboard");
    expect(await readCopiedFiles(fake(""), "linux")).toEqual({ supported: false, files: [] });
  });
});

describe("restarting the machine", () => {
  test("runs shutdown /r with five seconds' warning on Windows only", async () => {
    const argv: string[][] = [];
    const run: Runner = async (a) => { argv.push(a); return { stdout: "", stderr: "", code: 0, timedOut: false }; };
    expect(await restartMachine(run, "win32")).toEqual({ ok: true });
    expect(argv[0]!.slice(0, 4)).toEqual(["shutdown.exe", "/r", "/t", "5"]);
    expect((await restartMachine(run, "linux")).ok).toBe(false);
    expect(argv.length).toBe(1);
  });

  test("a command run from an AI chat is refused", () => {
    expect(restartRefusal({ origin: "https://ppm.example.com", aiChat: "1" }, { confirm: true })?.status).toBe(403);
  });
  test("a call with no page Origin (a script) is refused", () => {
    expect(restartRefusal({}, { confirm: true })?.status).toBe(403);
  });
  test("it needs an explicit confirmation", () => {
    expect(restartRefusal({ origin: "https://ppm.example.com" }, {})?.status).toBe(400);
    expect(restartRefusal({ origin: "https://ppm.example.com" }, { confirm: "yes" })?.status).toBe(400);
  });
  test("a person in PPM who confirmed may restart", () => {
    expect(restartRefusal({ origin: "https://ppm.example.com" }, { confirm: true })).toBeNull();
  });
});
