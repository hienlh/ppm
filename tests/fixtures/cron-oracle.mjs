// Records croner 9.1 (the reference's cron parser) next fires for the Rust parser to match.
// Run: TZ=UTC bun tests/fixtures/cron-oracle.mjs <path to croner/dist/croner.js> > tests/fixtures/cron-oracle.json
import {writeFileSync} from "node:fs";
const {Cron} = await import(process.argv[2]);
const exprs = ["* * * * *","*/5 * * * *","0 9 * * 1-5","30 2 * * *","30 1 * * *","0 0 31 * *","0 0 29 2 *","0 0 1 * 1","0 0 L * *",
  "15 10 15W * *","0 0 * * 7","0 0 * * sun","0 0 1 jan,jul *","@daily","@hourly","5-10/2 * * * *","0 12 * * 5#L","0 0 * * 0#2","0 */7 * * *",
  "59 23 * * *","0 0 30 2 *","61 * * * *","* * * *","abc","0 0 32 * *","* * * * * *","*/15 9-17 * * mon-fri","0 0 1,15 * 3",
  "0 0 * * 5L","0 0 ? * *","0 0 * * +1","0 0 1 * +1","0 0 */0 * *","0 0 1-5/2 * *","0 0 * * 1,3,5","0 0 1 */3 *","@weekly","@monthly","@yearly","@annually","@reboot",
  "0 0 * * 0-7","0 24 * * *","*/0 * * * *","0 0 0 * *","0 0 * * 8","0 0 * 13 *","  0   0 *  * * ","0 0 29-31 * *","0 0 * * 1#5","0 0 L 2 *","0 0 5W * *","0 0 LW * *","0 0 * * MON#2","0 0 * jan-mar *","7/20 * * * *","0-30/10 2 * * 1-5","0 0 1 1 mon","@midnight","0 0 * * sunday","0 0 * * 1-3,5-6/1"];
const edges = [["America/New_York","2026-03-08T07:00:00.000Z"],["America/New_York","2026-11-01T06:00:00.000Z"],["Europe/London","2026-03-29T01:00:00.000Z"],["Europe/London","2026-10-25T01:00:00.000Z"],
  ["Australia/Lord_Howe","2026-04-04T15:00:00.000Z"],["Australia/Lord_Howe","2026-10-03T15:30:00.000Z"],["Pacific/Auckland","2026-04-04T14:00:00.000Z"],["Pacific/Auckland","2026-09-26T14:00:00.000Z"]];
const edgeExprs = ["* * * * *","*/15 * * * *","30 1 * * *","30 2 * * *","0 0 * * *","0 3 * * *","45 * * * *","0 * * * *","0 2 * * *","15 1 * * *","30 */2 * * *"];
const offsets = [-180,-90,-61,-60,-59,-30,-1,0,1,30,59,60,61,90,180];
const zones = [null,"UTC","Europe/London","America/New_York","Australia/Lord_Howe","Asia/Kathmandu","Asia/Saigon","Pacific/Auckland"];
const starts = ["2026-03-08T05:00:00.000Z","2026-03-29T00:00:00.000Z","2026-10-04T00:00:00.000Z","2026-10-25T00:00:00.000Z","2026-11-01T04:00:00.000Z","2026-12-01T02:03:04.567Z","2028-02-28T00:00:00.000Z"];
const cases = [];
for (const expr of exprs) for (const zone of zones) for (const start of starts) {
  let fires = null, error = false;
  try { fires = new Cron(expr, zone ? {timezone: zone} : {}).nextRuns(8, new Date(start)).map(d => d.toISOString()); } catch { error = true; }
  cases.push({expr, zone, start, error, fires});
}
for (const [zone, edge] of edges) for (const expr of edgeExprs) for (const m of offsets) {
  const start = new Date(Date.parse(edge) + m * 60000).toISOString();
  const fires = new Cron(expr, {timezone: zone}).nextRuns(8, new Date(start)).map(d => d.toISOString());
  cases.push({expr, zone, start, error: false, fires});
}
process.stdout.write(JSON.stringify(cases));
