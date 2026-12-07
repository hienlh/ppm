// Settings → Accounts' refresh button (ppm/51): GET /api/accounts/usage?refresh=1 asks the usage API for every Claude
// account before answering, through the poller's sweep. Clicks at once share one sweep, a click within 30 s of the last
// refresh asks nothing, a failing account leaves the others' numbers, a token cooling down after a 429 is not asked, and
// a read without ?refresh never asks. Both sides read one fake usage API (usage-refresh-peer.mjs), each with its own tokens.
import assert from "node:assert/strict";
import { call, check, finish } from "/contracts/basic-lib.mjs";

const SIDES = ["ts", "rs"];
const token = (side, kind) => "sk-ant-oat-p51-" + side + "-" + kind;
const counts = async () => (await fetch("https://api.anthropic.com/p51/count")).json();
const setFive = (n) => fetch("https://api.anthropic.com/p51/set?five=" + n);
const asked = (all, side, kind) => all[token(side, kind)] ?? 0;
/** What the pane shows per account, by the label's first word ("alice (P51)"): comparable across sides. */
const shown = (body) => Object.fromEntries(body.data.map((e) => [e.accountLabel.split(" ")[0], {
  status: e.accountStatus, oauth: e.isOAuth, five: e.usage.session?.utilization ?? null, week: e.usage.weekly?.utilization ?? null,
}]).sort(([a], [b]) => a.localeCompare(b)));
const usage = (side, refresh) => call(side, "/api/accounts/usage" + (refresh ? "?refresh=1" : ""));
async function both(refresh) {
  const [ts, rs] = await Promise.all(SIDES.map((side) => usage(side, refresh)));
  assert.equal(ts.status, 200, JSON.stringify(ts.body));
  assert.equal(rs.status, 200, JSON.stringify(rs.body));
  return { ts: shown(ts.body), rs: shown(rs.body) };
}
const delta = (before, after, side, kind) => asked(after, side, kind) - asked(before, side, kind);
function sameOnBoth(label, before, after, expected) {
  const got = Object.fromEntries(SIDES.map((side) => [side, Object.fromEntries(Object.keys(expected).map((kind) => [kind, delta(before, after, side, kind)]))]));
  check(label, SIDES.every((side) => JSON.stringify(got[side]) === JSON.stringify(expected)), got.ts, got.rs);
}

for (const side of SIDES) for (const kind of ["alice", "broken"]) {
  const r = await call(side, "/api/accounts", "POST", { apiKey: token(side, kind) });
  assert.equal(r.status, 200, side + " add " + kind + ": " + JSON.stringify(r.body));
}
// Adding asked once per account on each side.
let before = await counts();

// A plain read never asks.
await setFive(42);
let view = await both(false);
let after = await counts();
sameOnBoth("a read without ?refresh asks nothing", before, after, { alice: 0, broken: 0 });
check("a read without ?refresh shows the stored numbers", view.ts.alice.five === 0.1 && JSON.stringify(view.ts) === JSON.stringify(view.rs), view.ts, view.rs);

// A click asks every account once and answers the new numbers; the broken one is still listed.
before = after;
view = await both(true);
after = await counts();
sameOnBoth("a refresh asks each account once", before, after, { alice: 1, broken: 1 });
check("a refresh answers the new numbers, the failing account still listed", view.ts.alice.five === 0.42 && "broken" in view.ts && JSON.stringify(view.ts) === JSON.stringify(view.rs), view.ts, view.rs);

// Two clicks at once, then another: within 30 s of the last refresh nothing more is asked.
before = after;
await setFive(55);
await Promise.all(SIDES.flatMap((side) => [usage(side, true), usage(side, true)]));
view = await both(true);
after = await counts();
sameOnBoth("clicks within 30 s of a refresh ask nothing", before, after, { alice: 0, broken: 0 });
check("clicks within 30 s answer the stored numbers", view.ts.alice.five === 0.42 && JSON.stringify(view.ts) === JSON.stringify(view.rs), view.ts, view.rs);

// Two clicks at once after the gap cost one sweep.
await Bun.sleep(31_000);
before = await counts();
const pair = await Promise.all(SIDES.flatMap((side) => [usage(side, true), usage(side, true)]));
after = await counts();
sameOnBoth("two clicks at once cost one sweep", before, after, { alice: 1, broken: 1 });
check("both clicks answer the new numbers", pair.every((r) => shown(r.body).alice.five === 0.55), pair.map((r) => shown(r.body).alice.five));

// A 429 (here on adding the account) cools the token down: the next refresh does not ask it.
for (const side of SIDES) {
  const r = await call(side, "/api/accounts", "POST", { apiKey: token(side, "limited") });
  assert.equal(r.status, 200, side + " add limited: " + JSON.stringify(r.body));
}
before = await counts();
sameOnBoth("adding the limited account asked once and got a 429", {}, before, { limited: 1 });
await Bun.sleep(31_000);
view = await both(true);
after = await counts();
sameOnBoth("a refresh skips the token cooling down after its 429", before, after, { alice: 1, broken: 1, limited: 0 });
check("the cooling account is still listed", "limited" in view.ts && JSON.stringify(view.ts) === JSON.stringify(view.rs), view.ts, view.rs);

finish("basic-usage-refresh");
