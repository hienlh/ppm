import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { parseChangelog } from "../../../src/web/lib/changelog";

// The app reads release notes from the repository's CHANGELOG.md with `parseChangelog`. A version heading it cannot
// read (`## 0.28.0-beta.3` without brackets) is not just missing from the notes: its lines are glued onto the section
// above it, so the newer version's notes show the older version's text too.
const md = readFileSync(join(import.meta.dir, "../../../CHANGELOG.md"), "utf8");

describe("CHANGELOG.md", () => {
  test("every `## ` heading is one the app's parser reads as a version", () => {
    const headings = md.split(/\r?\n/).filter((l) => l.startsWith("## "));
    const unread = headings.filter((h) => parseChangelog(`${h}\n`).length !== 1);
    expect(unread).toEqual([]);
    expect(parseChangelog(md).length).toBe(headings.length);
  });

  test("no version has two sections", () => {
    const versions = parseChangelog(md).map((s) => s.version);
    expect(versions.filter((v, i) => versions.indexOf(v) !== i)).toEqual([]);
  });

  test("a heading without brackets is not read, so the check above can fail", () => {
    expect(parseChangelog("## 0.28.0-beta.3\n- a line\n")).toEqual([]);
    expect(parseChangelog("## [0.28.0-beta.3] - 2026-12-20\n- a line\n")[0]?.version).toBe("0.28.0-beta.3");
  });
});
