/**
 * Row access for the org chart's members and departments (`org-schema.ts`). Plain reads and
 * writes only: who may report to whom, and every other rule, is decided in `org.service.ts`.
 * Session ids come back as stored; callers resolve `migrated_to`.
 */
import { getDb } from "../db.service.ts";
import { isOrgIcon, ORG_DEFAULT_ICON, type OrgCreatedByKind, type OrgIcon } from "../../shared/org.ts";

export interface OrgMemberRow {
  sessionId: string;
  providerId: string;
  projectKey: string;
  title: string;
  icon: OrgIcon;
  superiorSessionId: string | null;
  departmentId: string | null;
  createdByKind: OrgCreatedByKind;
  createdBySession: string | null;
  createdAt: number;
  updatedAt: number;
  archivedAt: number | null;
}

export interface OrgDepartmentRow {
  id: string;
  projectKey: string;
  name: string;
  headSessionId: string | null;
  createdAt: number;
  archivedAt: number | null;
}

interface RawMember {
  session_id: string;
  provider_id: string;
  project_key: string;
  title: string;
  icon: string;
  superior_session_id: string | null;
  department_id: string | null;
  created_by_kind: OrgCreatedByKind;
  created_by_session: string | null;
  created_at: number;
  updated_at: number;
  archived_at: number | null;
}

interface RawDepartment {
  id: string;
  project_key: string;
  name: string;
  head_session_id: string | null;
  created_at: number;
  archived_at: number | null;
}

const toMember = (r: RawMember): OrgMemberRow => ({
  sessionId: r.session_id,
  providerId: r.provider_id,
  projectKey: r.project_key,
  title: r.title,
  // An icon dropped from the allowed list since it was stored still draws something.
  icon: isOrgIcon(r.icon) ? r.icon : ORG_DEFAULT_ICON,
  superiorSessionId: r.superior_session_id,
  departmentId: r.department_id,
  createdByKind: r.created_by_kind,
  createdBySession: r.created_by_session,
  createdAt: r.created_at,
  updatedAt: r.updated_at,
  archivedAt: r.archived_at,
});

const toDepartment = (r: RawDepartment): OrgDepartmentRow => ({
  id: r.id,
  projectKey: r.project_key,
  name: r.name,
  headSessionId: r.head_session_id,
  createdAt: r.created_at,
  archivedAt: r.archived_at,
});

/** Every member row, archived ones included, oldest first. */
export function listOrgMemberRows(): OrgMemberRow[] {
  return (getDb().query("SELECT * FROM org_members ORDER BY created_at, session_id").all() as RawMember[]).map(toMember);
}

/** The member row stored under any of `ids` (a session's aliases), or null. */
export function getOrgMemberRow(ids: readonly string[]): OrgMemberRow | null {
  if (ids.length === 0) return null;
  const row = getDb().query(`SELECT * FROM org_members WHERE session_id IN (${ids.map(() => "?").join(", ")}) LIMIT 1`)
    .get(...ids) as RawMember | null;
  return row ? toMember(row) : null;
}

export function countActiveOrgMembers(projectKey: string): number {
  return (getDb().query("SELECT COUNT(*) AS n FROM org_members WHERE project_key = ? AND archived_at IS NULL")
    .get(projectKey) as { n: number }).n;
}

export function insertOrgMemberRow(row: OrgMemberRow): void {
  getDb().query(
    `INSERT INTO org_members (session_id, provider_id, project_key, title, icon, superior_session_id, department_id,
      created_by_kind, created_by_session, created_at, updated_at, archived_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  ).run(
    row.sessionId, row.providerId, row.projectKey, row.title, row.icon, row.superiorSessionId, row.departmentId,
    row.createdByKind, row.createdBySession, row.createdAt, row.updatedAt, row.archivedAt,
  );
}

export type OrgMemberPatch = Partial<Pick<OrgMemberRow, "title" | "icon" | "superiorSessionId" | "departmentId" | "archivedAt">>;

const MEMBER_COLUMNS: Record<keyof OrgMemberPatch, string> = {
  title: "title",
  icon: "icon",
  superiorSessionId: "superior_session_id",
  departmentId: "department_id",
  archivedAt: "archived_at",
};

/** Applies the fields present in `patch` to the row stored under `sessionId`. */
export function patchOrgMemberRow(sessionId: string, patch: OrgMemberPatch, now: number): boolean {
  const sets: string[] = [];
  const args: Array<string | number | null> = [];
  for (const key of Object.keys(MEMBER_COLUMNS) as Array<keyof OrgMemberPatch>) {
    if (patch[key] === undefined) continue;
    sets.push(`${MEMBER_COLUMNS[key]} = ?`);
    args.push(patch[key] as string | number | null);
  }
  if (sets.length === 0) return false;
  const result = getDb().query(`UPDATE org_members SET ${sets.join(", ")}, updated_at = ? WHERE session_id = ?`)
    .run(...args, now, sessionId);
  return result.changes > 0;
}

export function deleteOrgMemberRow(sessionId: string): boolean {
  return getDb().query("DELETE FROM org_members WHERE session_id = ?").run(sessionId).changes > 0;
}

/** Points every member reporting to one of `ids` at `to` instead. */
export function repointOrgSuperiors(ids: readonly string[], to: string | null, now: number): number {
  if (ids.length === 0) return 0;
  return getDb().query(
    `UPDATE org_members SET superior_session_id = ?, updated_at = ? WHERE superior_session_id IN (${ids.map(() => "?").join(", ")})`,
  ).run(to, now, ...ids).changes;
}

/** Clears the head of every department led by one of `ids`. */
export function clearOrgDepartmentHeads(ids: readonly string[]): number {
  if (ids.length === 0) return 0;
  return getDb().query(
    `UPDATE org_departments SET head_session_id = NULL WHERE head_session_id IN (${ids.map(() => "?").join(", ")})`,
  ).run(...ids).changes;
}

/** Every department row, archived ones included, oldest first. */
export function listOrgDepartmentRows(): OrgDepartmentRow[] {
  return (getDb().query("SELECT * FROM org_departments ORDER BY created_at, id").all() as RawDepartment[]).map(toDepartment);
}

export function getOrgDepartmentRow(id: string): OrgDepartmentRow | null {
  const row = getDb().query("SELECT * FROM org_departments WHERE id = ?").get(id) as RawDepartment | null;
  return row ? toDepartment(row) : null;
}

export function countActiveOrgDepartments(projectKey: string): number {
  return (getDb().query("SELECT COUNT(*) AS n FROM org_departments WHERE project_key = ? AND archived_at IS NULL")
    .get(projectKey) as { n: number }).n;
}

/** A live department of the project with this name, compared without case. */
export function findOrgDepartmentByName(projectKey: string, name: string): OrgDepartmentRow | null {
  const row = getDb().query(
    "SELECT * FROM org_departments WHERE project_key = ? AND name = ? COLLATE NOCASE AND archived_at IS NULL",
  ).get(projectKey, name) as RawDepartment | null;
  return row ? toDepartment(row) : null;
}

export function insertOrgDepartmentRow(row: OrgDepartmentRow): void {
  getDb().query(
    "INSERT INTO org_departments (id, project_key, name, head_session_id, created_at, archived_at) VALUES (?, ?, ?, ?, ?, ?)",
  ).run(row.id, row.projectKey, row.name, row.headSessionId, row.createdAt, row.archivedAt);
}

export function patchOrgDepartmentRow(id: string, patch: Partial<Pick<OrgDepartmentRow, "name" | "headSessionId">>): boolean {
  const sets: string[] = [];
  const args: Array<string | null> = [];
  if (patch.name !== undefined) { sets.push("name = ?"); args.push(patch.name); }
  if (patch.headSessionId !== undefined) { sets.push("head_session_id = ?"); args.push(patch.headSessionId); }
  if (sets.length === 0) return false;
  return getDb().query(`UPDATE org_departments SET ${sets.join(", ")} WHERE id = ?`).run(...args, id).changes > 0;
}

/** Removes a department and takes its members out of it. */
export function deleteOrgDepartmentRow(id: string, now: number): boolean {
  const database = getDb();
  return database.transaction(() => {
    database.query("UPDATE org_members SET department_id = NULL, updated_at = ? WHERE department_id = ?").run(now, id);
    return database.query("DELETE FROM org_departments WHERE id = ?").run(id).changes > 0;
  })();
}
