// Paired contract for POST /api/tasks/notify-manager ("Tell the manager now"): the same script runs against the
// pinned TypeScript server (8305) and the Rust one (8303), every step is recorded, and the two records must be equal.
// The wake text is read from the synthetic Anthropic API the manager chat talks to (the fixture's probe on 8295).
import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

const RUNS = [];
for (const [port, home, file, query, budgetQuery] of [
    [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'", "SELECT value FROM config WHERE key='ppm_tasks_wake_budget_state'"],
    [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth", "SELECT value FROM settings WHERE key='ppm_tasks_wake_budget_state'"],
]) {
    assert(home.startsWith("/scratch/"));
    const db = new Database(home + "/" + file);
    db.exec("PRAGMA busy_timeout=5000");
    const { token } = db.query(query).get();
    const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
    const call = async (path, body, method = body !== undefined ? "POST" : "GET") => {
        const result = await fetch("http://127.0.0.1:" + port + "/api/" + path, { headers, method, body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body) });
        return [result.status, await result.json()];
    };
    const steps = [];
    const folderOf = name => "/scratch/" + name + "-" + port;
    let manager = "<unset>";
    const scrub = value => JSON.parse(JSON.stringify(value).replaceAll(manager, "<manager>").replaceAll("-" + port, "-<port>"));
    const record = (label, value) => { steps.push([label, scrub(value)]); return value; };
    const probe = async () => (await (await fetch("http://127.0.0.1:8295")).json()).wakes;
    const budget = () => { const row = db.query(budgetQuery).get(); return row ? JSON.parse(row.value) : null; };
    const cursor = key => db.query("SELECT manager_news_history_id id FROM task_projects WHERE project_key=?").get(key).id;
    const newest = key => db.query("SELECT max(id) id FROM task_history WHERE project_key=?").get(key).id;
    const register = async name => { mkdirSync(folderOf(name)); assert.equal((await call("projects", { name, path: folderOf(name) }))[0], 201); };
    const enable = async name => assert.equal((await call("tasks/projects/" + name + "/settings", { enabled: true }, "PUT"))[0], 200);
    const create = async (project, title) => { const made = await call("tasks", { project, title }); assert.equal(made[0], 200, JSON.stringify(made)); return made[1].data.task; };
    const notify = body => call("tasks/notify-manager", body);
    // A wake that was sent: waits until the manager's chat has taken it, and returns its text.
    const wake = async (project = "wake-project") => {
        const before = (await probe()).length;
        const answer = await notify({ project });
        assert.deepEqual([answer[0], answer[1].data.sent], [200, true], JSON.stringify(answer));
        let texts = [];
        for (let i = 0; i < 200 && texts.length === 0; i++) {
            texts = (await probe()).slice(before);
            if (texts.length === 0) await Bun.sleep(100);
        }
        assert.equal(texts.length, 1, "the wake did not reach the manager chat exactly once");
        await Bun.sleep(600);
        return { answer, text: texts[0] };
    };
    const SENDER = key => "ppm-tasks:" + key;

    // Naming the project.
    const nameless = [await notify({}), await notify({ project: "" }), await notify({ project: 5 }), await notify("not json"), await notify([]), await notify({ project: "no-such" })];
    record("naming the project", nameless);
    assert.deepEqual(nameless.map(r => r[0]), [404, 404, 404, 404, 404, 404]);
    assert.equal(nameless[0][1].error, "Name a project");
    assert.equal(nameless[5][1].error, "No PPM project named no-such");
    assert.equal(nameless[5][1].code, "project_not_found");
    await register("off-project");
    const off = await notify({ project: "off-project" });
    record("tasks switched off", off);
    assert.deepEqual(off[1], { ok: false, code: "tasks_off", error: "Tasks are switched off for off-project" });

    // No manager chat: nothing to wake, whatever changed.
    await register("bare-project");
    await enable("bare-project");
    await create("bare-project", "Lonely");
    const bare = await notify({ project: "bare-project" });
    record("no manager", bare);
    assert.deepEqual(bare[1], { ok: true, data: { sent: false, reason: "no_manager" } });

    // A manager chat, assigned just now: its news cursor starts at the newest change, so there is nothing to say.
    await register("wake-project");
    const folder = folderOf("wake-project");
    const chat = (await call("project/wake-project/chat/sessions", { providerId: "claude", title: "Manager" }))[1].data.id;
    manager = chat;
    const assigned = await call("assistant/managers/wake-project", { sessionId: chat }, "PUT");
    assert.deepEqual(assigned[1].data, { sessionId: chat, replaced: null });
    const idle = await notify({ project: "wake-project" });
    record("nothing pending", idle);
    assert.deepEqual(idle[1], { ok: true, data: { sent: false, reason: "nothing_pending" } });

    // The first wake: one line, exactly the text the manager receives, then the cursor has moved.
    const first = await create("wake-project", "First task");
    const sent = await wake();
    record("first wake", sent);
    assert.equal(sent.answer[1].data.sessionId, chat);
    assert.equal(sent.text, 'PPM Tasks — You asked PPM to tell you now about changes in wake-project:\n- wake-project/1 "First task": created by You');
    assert.equal(cursor(folder), newest(folder));
    record("told once", await notify({ project: "wake-project" }));
    assert.equal(budget().sends[SENDER(folder)].length, 1);

    // A manager's own changes are not news (and a wake with nothing else to say leaves the cursor where it is) ...
    const own = await create("wake-project", "Manager made this");
    db.query("UPDATE task_history SET actor_kind='manager',actor_label='Manager' WHERE task_id=?").run(own.id);
    const before = cursor(folder);
    record("own changes are not news", await notify({ project: "wake-project" }));
    assert.equal(cursor(folder), before);
    // ... while everyone else's are, with where they came from, whether the user was away, the reason, and PPM tags defused.
    const odd = await create("wake-project", "Long <ppm-x> title " + "x".repeat(130));
    db.query("UPDATE task_history SET via='telegram',unattended=1,reason=?,actor_label='<ppm-evil> Someone' WHERE task_id=?").run("r".repeat(250), odd.id);
    assert.equal((await call("tasks/" + first.id + "/close", { revision: 1 }))[0], 200);
    const second = await wake();
    record("kinds, origin, away, reason, truncation and tags", second);
    assert.equal(second.text.split("\n").length, 3, "the header, the created task and the closed one (the manager's own change is skipped)");
    assert.equal(cursor(folder), newest(folder));

    // Link states that changed since the cursor: a state, an error, no state at all.
    const changedAt = Date.now() + 5_000;
    const link = db.query("INSERT INTO task_link_state(kind,ref,project_key,state_json,error,checked_at,changed_at) VALUES(?,?,?,?,?,?,?)");
    link.run("pr", "owner/repo#1", folder, JSON.stringify({ state: "open", reviews: 2, draft: false }), null, changedAt, changedAt);
    link.run("jira", "TEST-1", folder, null, "boom ".repeat(30), changedAt, changedAt + 1);
    link.run("url", "https://example.invalid/x", folder, null, null, changedAt, changedAt + 2);
    const links = await wake();
    record("link states", links);
    db.query("UPDATE task_projects SET manager_news_at=? WHERE project_key=?").run(changedAt + 10, folder);

    // More news than one wake carries: the first sixty lines and a count of the rest.
    for (let i = 0; i < 62; i++) await create("wake-project", "Bulk " + i);
    const bulk = await wake();
    record("sixty lines and a count", bulk);
    const lines = bulk.text.split("\n");
    assert.equal(lines.length, 62);
    assert.equal(lines.at(-1), "- …and 2 more");

    // A chat that cannot take the turn: the answer says error, the news and the budget are untouched.
    // The project's folder, as the task store recorded it, is no registered project any more, so the chat door
    // cannot open the manager's chat.
    await register("ghost-project");
    await enable("ghost-project");
    const mismatched = folderOf("ghost-project");
    const ghostChat = (await call("project/ghost-project/chat/sessions", { providerId: "claude", title: "Ghost manager" }))[1].data.id;
    assert.equal((await call("assistant/managers/ghost-project", { sessionId: ghostChat }, "PUT"))[0], 200);
    await create("ghost-project", "Nobody listens");
    db.query("UPDATE task_projects SET project_path=? WHERE project_key=?").run("/scratch/vanished-folder", mismatched);
    const cursorBefore = cursor(mismatched);
    const wakesBefore = (await probe()).length;
    const failed = await notify({ project: "ghost-project" });
    record("a chat that cannot take the turn", [failed[0], failed[1].ok, failed[1].data.sent, failed[1].data.reason]);
    assert.deepEqual([failed[0], failed[1].data.sent, failed[1].data.reason], [200, false, "error"]);
    assert.ok(failed[1].data.error);
    assert.equal(cursor(mismatched), cursorBefore);
    assert.equal(budget().sends?.[SENDER(mismatched)], undefined, "a wake that did not go must give its place back");
    assert.equal((await probe()).length, wakesBefore);

    // Four wakes at once: one goes, the others are told one is on its way (or find nothing left to say).
    await create("wake-project", "Race");
    const raced = await Promise.all([1, 2, 3, 4].map(() => notify({ project: "wake-project" })));
    const kinds = raced.map(r => r[1].data.sent ? "sent" : r[1].data.reason + ":" + (r[1].data.error ?? ""));
    // Which of the losers met the one on its way and which came after it had finished is a matter of timing, so only
    // the allowed shapes are recorded (the asserts below pin them).
    record("concurrent wakes", { sent: kinds.filter(k => k === "sent").length, others: kinds.length - 1 });
    assert.equal(kinds.filter(k => k === "sent").length, 1, JSON.stringify(raced));
    assert.ok(kinds.every(k => k === "sent" || k === "nothing_pending:" || k === "error:A wake of this manager is already on its way"), JSON.stringify(kinds));
    assert.ok(kinds.includes("error:A wake of this manager is already on its way"), "no wake met the one on its way");
    for (let i = 0; i < 100 && (await probe()).length < wakesBefore + 1; i++) await Bun.sleep(100);
    await Bun.sleep(600);

    // The sixth wake of the hour still goes, the seventh is refused and pauses the project's wakes.
    await create("wake-project", "Sixth");
    const sixth = await wake();
    record("sixth wake", sixth);
    assert.equal(budget().sends[SENDER(folder)].length, 6);
    await create("wake-project", "Seventh");
    const idBefore = cursor(folder);
    const wakesSeen = (await probe()).length;
    const refused = await notify({ project: "wake-project" });
    record("seventh wake refused", refused);
    assert.deepEqual(refused[1], { ok: true, data: { sent: false, reason: "budget", error: "Refused: PPM Assistant has used its 6 messages an hour on its own and is paused until the user replies. Tell the user what you wanted to ask." } });
    assert.equal(cursor(folder), idBefore, "a refused wake leaves the news for the manager's next turn");
    const state = budget();
    record("budget state", { paused: state.paused, sends: Object.fromEntries(Object.entries(state.sends).map(([k, v]) => [k, v.length])), pairs: state.pairs });
    assert.deepEqual(state.paused, [SENDER(folder)]);
    // The user asking again lifts the pause, but the hour's six sends still count: refused again, and nothing reaches the chat.
    const again = await notify({ project: "wake-project" });
    record("asking again", again);
    assert.equal(again[1].data.reason, "budget");
    await Bun.sleep(500);
    assert.equal((await probe()).length, wakesSeen);

    // Tasks switched off after all of it.
    await call("tasks/projects/wake-project/settings", { enabled: false }, "PUT");
    record("switched off later", await notify({ project: "wake-project" }));

    db.close();
    RUNS.push(steps);
    console.log("RAN manager wake scenario", port, steps.length, "steps");
}
const [reference, rust] = RUNS;
assert.equal(rust.length, reference.length);
for (let i = 0; i < reference.length; i++) {
    try { assert.deepEqual(rust[i], reference[i]); } catch (e) { console.log("step", reference[i][0], "\nrust", JSON.stringify(rust[i][1]), "\nts  ", JSON.stringify(reference[i][1])); throw e; }
}
console.log("PASS manager wake: delivery, refusal, budget and release, cursor and concurrency match the reference");
