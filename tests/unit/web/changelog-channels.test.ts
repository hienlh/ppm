/**
 * Beta sections in CHANGELOG.md: parsed as sections of their own (not swallowed into the stable
 * section above them), hidden from a stable machine, and shown to a beta machine as one line.
 */
import { describe, expect, it } from "bun:test";
import {
  betaNoticeLine, isBetaSection, newestSectionVersion, notesForChannel, parseChangelog, parseChangelogSince,
} from "../../../src/web/lib/changelog.ts";

const MD = [
  "# Changelog", "",
  "## [0.27.0-beta.2] - 2026-12-04", "", "- **Phone Remote Desktop** takes touch and the keyboard.", "",
  "## [0.26.52] - 2026-12-03", "", "### Fixed", "", "- **Bypass asks nothing again.**", "",
  "## [0.27.0-beta.1] - 2026-12-02", "", "- Release channels: betas on the beta channel.", "",
  "## [0.26.51] - 2026-11-30", "", "### Fixed", "", "- b", "",
].join("\n");

describe("parseChangelog with betas", () => {
  it("reads a beta heading as its own section", () => {
    const versions = parseChangelog(MD).map((s) => s.version);
    expect(versions).toEqual(["0.27.0-beta.2", "0.26.52", "0.27.0-beta.1", "0.26.51"]);
    const stable = parseChangelog(MD).find((s) => s.version === "0.26.52")!;
    expect(stable.body).not.toContain("Release channels");
  });

  it("orders a beta between the stables by semver", () => {
    expect(newestSectionVersion(parseChangelog(MD))).toBe("0.27.0-beta.2");
    const since = parseChangelogSince(MD, "0.27.0-beta.1").map((s) => s.version);
    expect(since).toEqual(["0.27.0-beta.2"]);
  });
});

describe("notesForChannel", () => {
  const sections = parseChangelog(MD);

  it("hides every beta section from a stable machine", () => {
    const stable = notesForChannel(sections, "stable");
    expect(stable.map((s) => s.version)).toEqual(["0.26.52", "0.26.51"]);
    // So a beta in the changelog is never read as an update for it either.
    expect(newestSectionVersion(stable)).toBe("0.26.52");
  });

  it("shows a beta machine betas and stables alike", () => {
    expect(notesForChannel(sections, "beta")).toHaveLength(4);
  });
});

describe("betaNoticeLine", () => {
  it("is the section's first line, without its bullet", () => {
    const beta = parseChangelog(MD)[0]!;
    expect(isBetaSection(beta)).toBe(true);
    expect(betaNoticeLine(beta)).toBe("**Phone Remote Desktop** takes touch and the keyboard.");
  });

  it("skips a category heading and falls back to naming the build", () => {
    expect(betaNoticeLine({ version: "0.27.0-beta.3", date: "", body: "### Added\n\n- x" })).toBe("x");
    expect(betaNoticeLine({ version: "0.27.0-beta.3", date: "", body: "" })).toBe("Beta 0.27.0-beta.3 is out.");
  });

  it("does not call a stable section a beta", () => {
    expect(isBetaSection({ version: "0.26.52", date: "", body: "" })).toBe(false);
  });
});
