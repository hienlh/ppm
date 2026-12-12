/**
 * The version chip's account of a dev build (`ppm upgrade --from-local`, ops/dev_build.rs): the marker the server
 * reports as `devBuild` on GET /api/upgrade is read back strictly, and the note names the branch, the commit and the
 * command that puts the release back.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { createElement } = await import("react");
const { parseDevBuild, shortCommit } = await import("../../src/shared/dev-build");
const { DevBuildNote, devBuildLabel, devBuildTitle } = await import("../../src/web/components/layout/dev-build-note");

afterAll(uninstallDom);

const MARKER = {
  commit: "0123456789abcdef0123456789abcdef01234567",
  branch: "feat/a-very-long-branch-name",
  builtAt: "2026-12-12T08:00:00.000Z",
  baseVersion: "0.28.0-beta.1",
  schemaVersion: 6,
};

describe("dev build marker", () => {
  it("reads what the Rust server writes, and nothing that is not one", () => {
    expect(parseDevBuild(MARKER)).toEqual(MARKER);
    expect(parseDevBuild(null)).toBeNull();
    expect(parseDevBuild({ ...MARKER, commit: "HEAD" })).toBeNull();
    expect(parseDevBuild({ ...MARKER, builtAt: "yesterday" })).toBeNull();
    expect(parseDevBuild({ ...MARKER, schemaVersion: null })?.schemaVersion).toBeNull();
  });

  it("labels the chip with the short commit and names the way back", async () => {
    const build = parseDevBuild(MARKER)!;
    expect(shortCommit(build)).toBe("012345678");
    expect(devBuildLabel(build)).toBe("dev 012345678");
    expect(devBuildTitle(build)).toContain("ppm upgrade --rollback");
    const view = await mount(createElement(DevBuildNote, { build }));
    const note = view.container.querySelector('[data-testid="dev-build-note"]');
    expect(note?.textContent).toContain("feat/a-very-long-branch-name @ 012345678");
    expect(note?.textContent).toContain("on top of v0.28.0-beta.1");
    expect(note?.textContent).toContain("ppm upgrade --rollback");
    await view.unmount();
  });
});
