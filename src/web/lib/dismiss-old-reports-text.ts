/** The count sentence "Dismiss old reports" shows before anything is dismissed (null while counting). */
export function dismissCountText(count: number | null, days: number, project: string | null): string {
  if (count === null) return "Counting…";
  const where = project ? ` in ${project}` : " across all projects";
  const age = `older than ${days} day${days === 1 ? "" : "s"}`;
  if (count === 0) return `No report ${age}${where}.`;
  return `${count} report${count === 1 ? "" : "s"} ${age}${where} will be dismissed.`;
}
