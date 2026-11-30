import { randomBytes } from "node:crypto";
import type { PpmConfig, ProjectConfig } from "../types/config.ts";
import { DEFAULT_CONFIG, sanitizeConfig } from "../types/config.ts";
import { createLogger } from "./logger.ts";
import type { Database } from "bun:sqlite";
import {
  getConfigValue,
  setConfigValue,
  getAllConfig,
  getDb,
  getDbFilePath,
  getProjectSettingsJson,
  patchProjectSettingsJson,
} from "./db.service.ts";
import { readDataVersion, readProjectRows, rowsToProjects, sameStored, writeProjectChanges } from "./config-projects-sync.ts";

/**
 * Top-level config keys stored in the config table (not projects), written by `save()` when this
 * process changed them. Not `log_level`: `ppm config set log_level` writes that row from another
 * process while the server runs, and only an explicit `set()` may write over it.
 */
const CONFIG_TABLE_KEYS: (keyof PpmConfig)[] = [
  "device_name", "port", "host", "theme", "auth", "ai", "telegram", "ntfy", "clawbot", "notifications", "query_audit", "session_trace", "tunnel",
  "assistant", "share_host",
];

const log = createLogger("config");

/**
 * The dotted paths at which two config values differ — never the values: `auth.token`,
 * `telegram.bot_token` and every `ai.providers.*.api_key` live in here.
 */
export function changedConfigPaths(before: unknown, after: unknown, prefix = ""): string[] {
  const isPlain = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
  if (isPlain(before) && isPlain(after)) {
    const keys = new Set([...Object.keys(before), ...Object.keys(after)]);
    return [...keys].flatMap((k) => changedConfigPaths(before[k], after[k], prefix ? `${prefix}.${k}` : k));
  }
  return JSON.stringify(before) === JSON.stringify(after) ? [] : [prefix || "(value)"];
}

/** File filter config keys stored in the config table */
export const FILE_CONFIG_KEYS = {
  filesExclude: "files.exclude",
  searchExclude: "files.searchExclude",
  useIgnoreFiles: "files.useIgnoreFiles",
} as const;

/** Stored JSON in one canonical spelling, so formatting alone never counts as a change. */
function canonicalJson(raw: string | undefined): string | undefined {
  if (raw === undefined) return undefined;
  try { return JSON.stringify(JSON.parse(raw)); } catch { return undefined; }
}

/**
 * What this process last read from or wrote to the projects table, on which connection, and the
 * connection's data version at that moment.
 */
interface ProjectsSyncState {
  db: Database;
  dataVersion: number;
  base: ProjectConfig[];
}

/** Whether two lists hold the same stored fields (path, name, colour, avatar) in the same order. */
function sameProjectRows(a: ProjectConfig[], b: ProjectConfig[]): boolean {
  return a.length === b.length && a.every((p, i) => sameStored(p, b[i]!));
}

class ConfigService {
  private config: PpmConfig = structuredClone(DEFAULT_CONFIG);
  /** Told after `set()` changes a key, for state held elsewhere that copies a value (the
   *  extension host's auth token). A listener's error is logged and never reaches the caller. */
  private listeners = new Set<(key: keyof PpmConfig) => void>();
  /** Whether `config` reflects the database rather than the pristine defaults. */
  private loaded = false;
  /**
   * Each config row as this process last read or wrote it (canonical JSON; undefined = no usable
   * row). `save()` writes only the keys whose value differs from it: rewriting every key from
   * memory reverted whatever another process — `ppm config set`, run while the server is up —
   * had written since.
   */
  private storedJson = new Map<string, string | undefined>();
  /** The connection `storedJson` describes; on any other (a test swapped it) every key is written. */
  private storedJsonDb: Database | null = null;
  private projectsSync: ProjectsSyncState | null = null;

  /**
   * Refuse writes that would push the untouched defaults over real data.
   *
   * Until load() runs, `config` is a clone of DEFAULT_CONFIG: an empty auth
   * token, no device name, no projects. Persisting that state overwrites every
   * config key and deletes every project row, which is exactly how a stray
   * bootstrap in a throwaway script once locked the user out of their instance.
   */
  /** Whether load() has run: a caller that only reads can load once instead of re-reading over unsaved state. */
  get isLoaded(): boolean {
    return this.loaded;
  }

  private assertLoaded(operation: string): void {
    if (this.loaded) return;
    throw new Error(
      `ConfigService.${operation}() called before load() — refusing to persist default ` +
        `config over existing data. Call configService.load() first.`,
    );
  }

  /** Load config from SQLite. Creates defaults if DB is empty. */
  load(): PpmConfig {
    // Set before assembling: createDefault() and the sanitize pass below both
    // persist, and they are legitimate writes from inside load() itself.
    this.loaded = true;
    const db = getDb();
    // Before the rows: a write landing in between then shows as a change on the next read.
    const dataVersion = readDataVersion(db);
    const dbConfig = getAllConfig();
    const dbProjects = rowsToProjects(readProjectRows(db));
    this.storedJson = new Map(CONFIG_TABLE_KEYS.map((k) => [String(k), canonicalJson(dbConfig[String(k)])]));
    this.storedJsonDb = db;
    this.projectsSync = { db, dataVersion, base: structuredClone(dbProjects) };

    if (Object.keys(dbConfig).length > 0 || dbProjects.length > 0) {
      this.config = this.assembleConfig(dbConfig, dbProjects);
      log.info("Loaded from SQLite");
    } else {
      log.info("No config found, creating defaults");
      this.config = this.createDefault();
    }

    // Auto-generate token if auth enabled but empty
    if (this.config.auth.enabled && !this.config.auth.token) {
      log.warn("Auth is on with an empty access token — generated a new one; every device has to sign in again");
      this.config.auth.token = randomBytes(16).toString("hex");
      this.save();
    }

    const beforeSanitize = structuredClone(this.config);
    if (sanitizeConfig(this.config)) {
      log.warn(`Rewrote config fields that were missing or invalid: ${changedConfigPaths(beforeSanitize, this.config).join(", ")}`);
      this.save();
    }

    return this.config;
  }

  /** Save current config to DB */
  save(): void {
    this.assertLoaded("save");
    const db = getDb();
    if (db !== this.storedJsonDb) {
      this.storedJson = new Map();
      this.storedJsonDb = db;
    }
    for (const key of CONFIG_TABLE_KEYS) {
      const value = this.config[key];
      if (value === undefined) continue;
      const json = JSON.stringify(value);
      if (json === this.storedJson.get(String(key))) continue;
      setConfigValue(String(key), json);
      this.storedJson.set(String(key), json);
    }
    this.syncProjectsToDb(this.config.projects);
  }

  /** Get a top-level config key */
  get<K extends keyof PpmConfig>(key: K): PpmConfig[K] {
    if (key === "projects") this.refreshProjectsIfChangedElsewhere();
    return this.config[key];
  }

  /** Set a top-level config key (persists immediately) */
  set<K extends keyof PpmConfig>(key: K, value: PpmConfig[K]): void {
    // Writes one row rather than the whole table, but on unloaded defaults that
    // row still replaces real settings with placeholders.
    this.assertLoaded("set");
    this.config[key] = value;
    if (key === "projects") {
      // Adding, editing and removing a project is logged where it happens (project.service).
      this.syncProjectsToDb(value as ProjectConfig[]);
    } else {
      // Against the stored row, not `this.config`: callers often mutate the object they got
      // from get() and pass the same one back, which would compare equal to itself.
      const previous = getConfigValue(String(key));
      const json = JSON.stringify(value);
      setConfigValue(String(key), json);
      if (CONFIG_TABLE_KEYS.includes(key) && getDb() === this.storedJsonDb) this.storedJson.set(String(key), json);
      if (previous !== json) {
        let before: unknown;
        try { before = previous === null ? undefined : JSON.parse(previous); } catch { before = undefined; }
        const paths = changedConfigPaths(before, value, String(key));
        if (paths.length > 0) log.info(`Changed ${paths.join(", ")}`);
      }
    }
    for (const listener of this.listeners) {
      try { listener(key); } catch (e) { log.warn(`config change listener failed for ${String(key)}: ${(e as Error)?.message ?? e}`); }
    }
  }

  /** Call `listener` after each `set()`; returns the unsubscribe. */
  onChange(listener: (key: keyof PpmConfig) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Get the full config object */
  getAll(): PpmConfig {
    this.refreshProjectsIfChangedElsewhere();
    return this.config;
  }

  /** Get the DB file path */
  getConfigPath(): string {
    return getDbFilePath();
  }

  /** Get global files.exclude patterns (falls back to empty array if not set) */
  getFilesExclude(): string[] {
    const raw = getConfigValue(FILE_CONFIG_KEYS.filesExclude);
    if (!raw) return [];
    try { return JSON.parse(raw) as string[]; } catch { return []; }
  }

  /** Get global files.searchExclude patterns */
  getSearchExclude(): string[] {
    const raw = getConfigValue(FILE_CONFIG_KEYS.searchExclude);
    if (!raw) return [];
    try { return JSON.parse(raw) as string[]; } catch { return []; }
  }

  /** Get global files.useIgnoreFiles flag (default true) */
  getUseIgnoreFiles(): boolean {
    const raw = getConfigValue(FILE_CONFIG_KEYS.useIgnoreFiles);
    if (raw === null) return true; // default on
    try { return JSON.parse(raw) as boolean; } catch { return true; }
  }

  /** Get per-project settings for a given project path */
  getProjectSettings(projectPath: string): import("../types/project.ts").ProjectSettings {
    const json = getProjectSettingsJson(projectPath);
    try { return JSON.parse(json) as import("../types/project.ts").ProjectSettings; } catch { return {}; }
  }

  /** Merge-patch per-project settings */
  setProjectSettings(projectPath: string, patch: import("../types/project.ts").ProjectSettings): void {
    patchProjectSettingsJson(projectPath, JSON.stringify(patch));
  }

  /** No-op — kept for backward compatibility (init command) */
  setConfigPath(_p: string): void {}

  // ── Private helpers ──────────────────────────────────────────────────

  private createDefault(): PpmConfig {
    const config = structuredClone(DEFAULT_CONFIG);
    config.auth.token = randomBytes(16).toString("hex");
    // A new install starts with Smart approvals and remembered approvals on, so neither question is
    // asked; an install that existed before is asked once (`FEATURE_INTROS`). Not in DEFAULT_CONFIG,
    // which also fills the keys an existing install never saved.
    config.remembered_approvals = { enabled: true };
    config.smart_approvals = { enabled: true };
    this.config = config;
    this.save();
    return config;
  }

  private assembleConfig(dbRows: Record<string, string>, dbProjects: ProjectConfig[]): PpmConfig {
    const config = structuredClone(DEFAULT_CONFIG);
    // Existing installs without an AI row must also retain the old tab behavior.
    config.ai.new_chat_provider_mode = "default";
    for (const [key, jsonValue] of Object.entries(dbRows)) {
      if (key in config && key !== "projects") {
        try {
          (config as any)[key] = JSON.parse(jsonValue);
        } catch {
          // For `auth` the default is an empty token, which load() then replaces: a lockout.
          log.error(`Stored config row '${key}' is not valid JSON — using the defaults for it`);
        }
      }
    }
    // Projects from dedicated table
    config.projects = dbProjects;
    return config;
  }

  /**
   * Write what this process changed in the project list, then adopt the table as it stands —
   * which includes any project another process added or removed meanwhile.
   */
  private syncProjectsToDb(projects: ProjectConfig[]): void {
    // Also guarded here, not just in save(): set("projects", ...) reaches it without save(), and
    // an unloaded service would otherwise remove every project it does not know about.
    this.assertLoaded("syncProjectsToDb");
    const db = getDb();
    // No baseline on this connection (a test swapped the database under a loaded service): take
    // the list given as the whole intended list, as before.
    const base = this.projectsSync?.db === db ? this.projectsSync.base : null;
    let written: ReturnType<typeof writeProjectChanges>;
    try {
      written = writeProjectChanges(db, base, projects);
    } catch (e) {
      // The list was already put in memory (set() stores it first, and callers mutate the array
      // get() returned). Leaving a rejected list there would list a project that was never
      // stored, hide the ones other processes add (the refresh skips a list that differs from
      // its baseline), and hand it to the next unrelated save — which then fails the same way,
      // or persists it. Go back to what the table held at the last read or write.
      if (this.projectsSync) this.config.projects = structuredClone(this.projectsSync.base);
      throw e;
    }
    const { rows, dataVersion } = written;
    const adopted = rowsToProjects(rows);
    this.config.projects = adopted;
    this.projectsSync = { db, dataVersion, base: structuredClone(adopted) };
  }

  /**
   * Pick up a project another process added, removed or edited, so the server lists it without a
   * restart. Cheap when nothing changed: one `PRAGMA data_version`, which moves only when another
   * connection commits to the file.
   *
   * Only on the connection the list was read on, and never through getDb(): a read must not
   * reopen a database that shutdown closed. Once that connection is closed (shutdown, or a test
   * swapping the database) there is nothing to compare with and the list stays as it is.
   */
  private refreshProjectsIfChangedElsewhere(): void {
    const sync = this.projectsSync;
    if (!this.loaded || !sync) return;
    const db = sync.db;
    let dataVersion: number;
    try { dataVersion = readDataVersion(db); } catch { return; /* connection closed */ }
    if (dataVersion === sync.dataVersion) return;
    // An edit made to the list here but not saved yet would be lost; the save merges it instead.
    if (!sameProjectRows(this.config.projects, sync.base)) return;
    const fresh = rowsToProjects(readProjectRows(db));
    this.config.projects = fresh;
    this.projectsSync = { db, dataVersion, base: structuredClone(fresh) };
  }
}

/** Singleton config service */
export const configService = new ConfigService();
