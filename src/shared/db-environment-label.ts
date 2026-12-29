/**
 * Which environment a saved database connection belongs to, read from the folder it sits in and its
 * name (`Prod`, `staging_payroll`, `dev_umbrella`), so an approval can say in one word whether the
 * change touches live data. The reading only ever errs towards caution: when the folder and the
 * name disagree, the more dangerous environment wins.
 */

export type DbEnvironment = "prod" | "staging" | "demo" | "dev";

/** Most dangerous first: the first that matches wins. */
const RULES: ReadonlyArray<readonly [DbEnvironment, RegExp]> = [
  ["prod", /(^|[^a-z])(prod|prd|production|live)([^a-z]|$)/],
  ["staging", /(staging|(^|[^a-z])(stage|uat|preprod|pre-prod)([^a-z]|$))/],
  ["demo", /(^|[^a-z])demo([^a-z]|$)/],
  ["dev", /(^|[^a-z])(dev|develop|development|test|testing|local|sandbox)([^a-z]|$)/],
];

export const DB_ENVIRONMENT_LABELS: Record<DbEnvironment, string> = {
  prod: "PROD",
  staging: "STAGING",
  demo: "DEMO",
  dev: "DEV",
};

/** The environment of a connection, or null when neither its folder nor its name says. */
export function dbEnvironment(group: string | null | undefined, connectionName: string | null | undefined): DbEnvironment | null {
  const text = `${group ?? ""}\n${connectionName ?? ""}`.toLowerCase();
  return RULES.find(([, pattern]) => pattern.test(text))?.[0] ?? null;
}
