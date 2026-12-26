/**
 * Shapes behind Settings → Storage: how much disk PPM's own databases and backups take,
 * and the session trace's retention limits. Server: `src/server/routes/settings.ts`.
 */

/** The app database `ppm.db`. `sizeBytes` includes its `-wal` file, which holds unflushed pages. */
export interface StorageAppDb {
  path: string;
  sizeBytes: number;
}

/**
 * The snapshot folder (`~/.ppm-backups`). Read-only in the UI: retention is not editable there.
 * The folder is shared by every database PPM runs on this machine (`ppm.db`, `ppm.dev.db`), so the
 * figures are this server's own database, and every other database's snapshots are listed apart.
 */
export interface StorageBackups {
  dir: string;
  /** Stem of the database this server runs on, e.g. `ppm` or `ppm.dev`. */
  dbStem: string;
  count: number;
  totalBytes: number;
  /** Most recent snapshot of this database by modification time, or null when there is none. */
  newest: { name: string; mtimeMs: number } | null;
  /** Snapshots of other databases in the same folder, largest first. */
  others: { dbStem: string; count: number; totalBytes: number }[];
}

/** `session-trace.db` and the limits its daily cleanup applies. */
export interface StorageSessionTrace {
  path: string;
  sizeBytes: number;
  /** Timestamp (ms) of the oldest recorded event, or null when the trace is empty or missing. */
  oldestTs: number | null;
  retention_days: number;
  max_size_mb: number;
}

/**
 * A folder PPM prunes by age and, optionally, by size: `card-files/` (the files cards carry) and
 * `session-baselines/` (the review's "before" copies and the history of files a chat wrote).
 * Server: `ppm-server/src/storage_retention.rs`; only the Rust server reports them.
 */
export interface StorageRetentionFolder {
  path: string;
  sizeBytes: number;
  /** Timestamp (ms) of the oldest file (card files) or last write of the longest-idle session (baselines); null when empty. */
  oldestTs: number | null;
  retention_days: number;
  /** The size limit in MB; null for a folder that has none set (only the baselines can be without). */
  max_size_mb: number | null;
}

export interface StorageCardFiles extends StorageRetentionFolder {
  fileCount: number;
  max_size_mb: number;
}

export interface StorageSessionBaselines extends StorageRetentionFolder {
  sessionCount: number;
}

/** GET /api/settings/storage */
export interface StorageOverview {
  appDb: StorageAppDb;
  backups: StorageBackups;
  sessionTrace: StorageSessionTrace;
  cardFiles?: StorageCardFiles;
  sessionBaselines?: StorageSessionBaselines;
}

/** PUT /api/settings/card-files and /api/settings/session-baselines; a null size takes the baselines' limit off. */
export interface RetentionLimitsInput {
  retention_days?: number;
  max_size_mb?: number | null;
}

/** The floors the routes enforce, so a form catches an obvious mistake before a round trip. */
export const CARD_FILES_MIN_RETENTION_DAYS = 3;
export const CARD_FILES_MIN_SIZE_MB = 1024;
export const BASELINES_MIN_RETENTION_DAYS = 7;
export const BASELINES_MIN_SIZE_MB = 256;

/** PUT /api/settings/session-trace answers with the refreshed `StorageSessionTrace`. */
export interface SessionTraceLimitsInput {
  retention_days?: number;
  max_size_mb?: number;
}

/** Below these the trace would empty itself on the next busy turn. Shared so the form and the route agree. */
export const SESSION_TRACE_MIN_RETENTION_DAYS = 1;
export const SESSION_TRACE_MIN_SIZE_MB = 50;
