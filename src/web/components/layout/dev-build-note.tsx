/**
 * The version chip's account of a dev build (`ppm upgrade --from-local`): which commit and branch
 * this PPM runs, when it was built, and the command that puts the release back.
 */
import { shortCommit, type DevBuild } from "../../../shared/dev-build";

/** "dev b511919e6", the suffix the chip shows after the version. */
export function devBuildLabel(build: DevBuild): string {
  return `dev ${shortCommit(build)}`;
}

/** One line for the chip's tooltip. */
export function devBuildTitle(build: DevBuild): string {
  return `Dev build ${shortCommit(build)} from ${build.branch} (on top of v${build.baseVersion}) — ppm upgrade --rollback returns to the release`;
}

export function DevBuildNote({ build }: { build: DevBuild }) {
  const built = new Date(build.builtAt);
  return (
    <div className="mb-2 rounded-md border border-warning/40 bg-warning/10 px-2 py-1.5 text-[11.5px] text-text-2" data-testid="dev-build-note">
      <div className="font-medium text-warning-ink">Dev build, not a release</div>
      {/* A long branch may wrap anywhere; the commit never splits. */}
      <div className="font-mono [overflow-wrap:anywhere]">
        {build.branch} @ <span className="whitespace-nowrap">{shortCommit(build)}</span>
      </div>
      <div className="text-text-3">
        Built {Number.isNaN(built.getTime()) ? build.builtAt : built.toLocaleString()} on top of v{build.baseVersion}.
      </div>
      <div className="text-text-3">
        Back to the release: <code className="font-mono">ppm upgrade --rollback</code>
      </div>
    </div>
  );
}
