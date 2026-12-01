/**
 * Fetch + parse release notes (CHANGELOG.md) between the installed and latest version.
 *
 * A beta has a section of its own, `## [0.27.0-beta.1] - <date>`, holding one line: betas are
 * announced in one line, and only to machines on the beta channel (`notesForChannel`).
 */
import { compareSemver, isPrerelease } from "../../shared/semver";
import type { UpdateChannel } from "../../shared/update-channel";

export { compareSemver };

const CHANGELOG_URL = "https://raw.githubusercontent.com/hienlh/ppm/main/CHANGELOG.md";

export interface ChangelogSection {
  version: string;
  date: string;
  /** Markdown body of the section (between this heading and the next). */
  body: string;
}

/** `## [0.26.51] - date` and `## [0.27.0-beta.1] - date`. */
const HEADING_RE = /^##\s*\[(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\]\s*(?:-\s*(.+))?\s*$/;

/** Parse CHANGELOG markdown into all version sections (newest first, as authored). */
export function parseChangelog(md: string): ChangelogSection[] {
  const lines = md.split(/\r?\n/);
  const sections: ChangelogSection[] = [];
  let current: ChangelogSection | null = null;
  const bodyLines: string[] = [];

  const flush = () => {
    if (current) {
      current.body = bodyLines.join("\n").trim();
      sections.push(current);
    }
    bodyLines.length = 0;
  };

  for (const line of lines) {
    const m = line.match(HEADING_RE);
    if (m) {
      flush();
      current = { version: m[1]!, date: (m[2] ?? "").trim(), body: "" };
    } else if (current) {
      bodyLines.push(line);
    }
  }
  flush();

  return sections;
}

/**
 * Newest version among the given sections, or null when there are none.
 * Order-independent on purpose: the file is authored newest-first by
 * convention, and a release that lands out of order must not read as "no newer
 * version" to the upgrade check that consumes this.
 */
export function newestSectionVersion(sections: ChangelogSection[]): string | null {
  return sections.reduce<string | null>(
    (best, s) => (best && compareSemver(s.version, best) <= 0 ? best : s.version),
    null,
  );
}

/** The sections a machine on `channel` is shown: a stable machine never sees a beta's. */
export function notesForChannel(sections: ChangelogSection[], channel: UpdateChannel): ChangelogSection[] {
  return channel === "beta" ? sections : sections.filter((s) => !isPrerelease(s.version));
}

/** True for a beta's section, which is shown as one line. */
export function isBetaSection(section: ChangelogSection): boolean {
  return isPrerelease(section.version);
}

/**
 * The one line a beta is announced with: the first line of its section, without a bullet or
 * a category heading. Falls back to naming the build when the section says nothing.
 */
export function betaNoticeLine(section: ChangelogSection): string {
  for (const raw of section.body.split("\n")) {
    const t = raw.trim();
    if (!t || t.startsWith("#")) continue;
    return t.replace(/^[-*]\s+/, "");
  }
  return `Beta ${section.version} is out.`;
}

/** Parse CHANGELOG markdown into version sections strictly newer than `since`. */
export function parseChangelogSince(md: string, since: string): ChangelogSection[] {
  return parseChangelog(md).filter((s) => compareSemver(s.version, since) > 0);
}

/**
 * Fetch the published CHANGELOG markdown.
 * A timestamp query busts GitHub's raw CDN cache (~5min TTL) — otherwise the
 * changelog can lag the npm-registry version signal right after a release,
 * so the newest section(s) go missing from the upgrade popover.
 */
async function fetchChangelogMd(): Promise<string> {
  const res = await fetch(`${CHANGELOG_URL}?t=${Date.now()}`, { cache: "no-store" });
  if (!res.ok) throw new Error(`CHANGELOG fetch failed (${res.status})`);
  return res.text();
}

/** Fetch the published CHANGELOG and return sections newer than the installed version. */
export async function fetchChangelogSince(since: string): Promise<ChangelogSection[]> {
  return parseChangelogSince(await fetchChangelogMd(), since);
}

/** Fetch the published CHANGELOG and return the most recent `limit` sections. */
export async function fetchRecentChangelog(limit = 10): Promise<ChangelogSection[]> {
  return parseChangelog(await fetchChangelogMd()).slice(0, limit);
}
