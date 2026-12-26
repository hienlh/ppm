/**
 * Settings → Storage: what PPM's own files take on disk. The app database and the backups are
 * shown read-only; the session trace and the Query Audit log carry their retention limits.
 * The Query Audit block is the former "Query Audit Log" pane, mounted here unchanged.
 */
import { useCallback, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Loader2, RefreshCw } from "@/lib/icons";
import { getStorageOverview, updateCardFilesLimits, updateSessionBaselinesLimits } from "@/lib/api-settings";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { formatBytes } from "@/lib/format-bytes";
import { formatRelativeDate } from "@/lib/format-date";
import { QueryAuditSection } from "./query-audit-section";
import { SectionHeader } from "./settings-rows";
import { StorageRetentionBlock } from "./storage-retention-block";
import { StorageSessionTraceBlock } from "./storage-session-trace-block";
import {
  BASELINES_MIN_RETENTION_DAYS,
  BASELINES_MIN_SIZE_MB,
  CARD_FILES_MIN_RETENTION_DAYS,
  CARD_FILES_MIN_SIZE_MB,
  type StorageBackups,
  type StorageCardFiles,
  type StorageOverview,
  type StorageSessionBaselines,
  type StorageSessionTrace,
} from "../../../shared/storage-settings";

const CARD_FILES_RULES = { minDays: CARD_FILES_MIN_RETENTION_DAYS, minSizeMb: CARD_FILES_MIN_SIZE_MB, sizeOptional: false };
const BASELINES_RULES = { minDays: BASELINES_MIN_RETENTION_DAYS, minSizeMb: BASELINES_MIN_SIZE_MB, sizeOptional: true };

/** A label/value row; the value wraps anywhere because paths are one long unbreakable word. */
function Fact({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex flex-col gap-0.5 @[420px]:flex-row @[420px]:items-baseline @[420px]:gap-3">
      <dt className="shrink-0 text-xs text-muted-foreground @[420px]:w-28">{label}</dt>
      <dd className="min-w-0 break-all text-xs">{value}</dd>
    </div>
  );
}

function NewestBackup({ newest }: { newest: StorageBackups["newest"] }) {
  if (!newest) return <Fact label="Newest" value="None yet" />;
  const when = new Date(newest.mtimeMs);
  return <Fact label="Newest" value={`${newest.name} · ${formatRelativeDate(when.toISOString())} (${when.toLocaleString()})`} />;
}

export function StorageSettingsSection() {
  const [overview, setOverview] = useState<StorageOverview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setOverview(await getStorageOverview());
      setLoadError(null);
    } catch (e) {
      setLoadError((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);
  // Trace limits changed elsewhere (another device, `ppm settings trace set`).
  useSettingsChanged("session-trace", () => void load());
  useSettingsChanged("card-files", () => void load());
  useSettingsChanged("session-baselines", () => void load());

  const onTraceSaved = useCallback((sessionTrace: StorageSessionTrace) => {
    setOverview((prev) => (prev ? { ...prev, sessionTrace } : prev));
  }, []);

  const onCardFilesSaved = useCallback((cardFiles: StorageCardFiles) => {
    setOverview((prev) => (prev ? { ...prev, cardFiles } : prev));
  }, []);

  const onBaselinesSaved = useCallback((sessionBaselines: StorageSessionBaselines) => {
    setOverview((prev) => (prev ? { ...prev, sessionBaselines } : prev));
  }, []);

  return (
    <div className="@container space-y-6">
      <div className="flex items-center justify-between gap-2">
        <p className="text-[11px] text-muted-foreground">Space PPM's own files take on this machine.</p>
        <Button
          variant="ghost"
          size="icon"
          aria-label="Refresh sizes"
          title="Refresh sizes"
          disabled={loading}
          onClick={() => void load()}
          className="size-8 cursor-pointer pointer-coarse:size-11"
        >
          <RefreshCw className={loading ? "size-3.5 animate-spin" : "size-3.5"} />
        </Button>
      </div>

      {!overview ? (
        loadError ? (
          <p className="text-xs text-destructive" role="alert">Could not load storage details: {loadError}</p>
        ) : (
          <div className="flex items-center justify-center py-8 text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />
          </div>
        )
      ) : (
        <>
          <section className="space-y-3">
            <SectionHeader title="App database">Settings, projects, sessions and history (ppm.db, with its write-ahead log).</SectionHeader>
            <dl className="space-y-2">
              <Fact label="Size" value={formatBytes(overview.appDb.sizeBytes)} />
              <Fact label="File" value={overview.appDb.path} />
            </dl>
          </section>

          <section className="space-y-3">
            <SectionHeader title="Backups">Verified snapshots of {overview.backups.dbStem}.db, kept by an automatic schedule.</SectionHeader>
            <dl className="space-y-2">
              <Fact label="Snapshots" value={`${overview.backups.count.toLocaleString()} · ${formatBytes(overview.backups.totalBytes)}`} />
              <NewestBackup newest={overview.backups.newest} />
              {overview.backups.others.length > 0 && (
                <Fact
                  label="Other databases"
                  value={overview.backups.others
                    .map((o) => `${o.dbStem}.db: ${o.count.toLocaleString()} · ${formatBytes(o.totalBytes)}`)
                    .join(", ")}
                />
              )}
              <Fact label="Folder" value={overview.backups.dir} />
            </dl>
          </section>

          <section className="space-y-3">
            <SectionHeader title="Session trace">Every chat turn's inputs and events, kept for debugging.</SectionHeader>
            <StorageSessionTraceBlock trace={overview.sessionTrace} onSaved={onTraceSaved} />
          </section>

          {/* Only the Rust server reports these two folders. */}
          {overview.cardFiles && (
            <section className="space-y-3">
              <SectionHeader title="Card files">Videos, images and documents that cards carry, copied so the card still shows them later.</SectionHeader>
              <StorageRetentionBlock
                name="Card files"
                folder={overview.cardFiles}
                countLabel={`${overview.cardFiles.fileCount.toLocaleString()} files`}
                oldestLabel="Oldest file"
                rules={CARD_FILES_RULES}
                hint="Files of closed cards go first once either limit is passed; an open card's files stay a while longer."
                save={updateCardFilesLimits}
                onSaved={onCardFilesSaved}
              />
            </section>
          )}

          {overview.sessionBaselines && (
            <section className="space-y-3">
              <SectionHeader title="File-review copies">What each chat's files looked like before it changed them, so Review can show and undo the change.</SectionHeader>
              <StorageRetentionBlock
                name="File-review copies"
                folder={overview.sessionBaselines}
                countLabel={`${overview.sessionBaselines.sessionCount.toLocaleString()} chats`}
                oldestLabel="Longest idle chat last wrote"
                rules={BASELINES_RULES}
                hint="A chat's copies go with the chat, or after this many days without a write. A chat that is open is never pruned."
                save={updateSessionBaselinesLimits}
                onSaved={onBaselinesSaved}
              />
            </section>
          )}
        </>
      )}

      {/* Independent of the overview: it has its own endpoint and keeps working if that one fails. */}
      <section className="space-y-3">
        <SectionHeader title="Query Audit">SQL history from the editor, the data grid and the CLI.</SectionHeader>
        <QueryAuditSection />
      </section>
    </div>
  );
}
