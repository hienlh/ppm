import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import { Database } from "bun:sqlite";

const CODEX_LIVE_TASK = "11111111-1111-4111-8111-111111111111";
const AG_LIVE_TASK = "22222222-2222-4222-8222-222222222222";
const CODEX_ORIG_TASK = "33333333-3333-4333-8333-333333333333";
const AG_ORIG_TASK = "44444444-4444-4444-8444-444444444444";
const MGR_TASK = "55555555-5555-4555-8555-555555555555";

const refs = {};
// What TS does not have (`dueAt`, `milestones`), and its checker's last verdict, which ppm-rs does not show
// (docs/deviations.md, "State of the chat working on a task").
const ONLY_ONE_SIDE = new Set(["dueAt", "milestones", "check"]);
function recordOrCompare(key, port, both) {
    const value = JSON.parse(JSON.stringify(both, (k, v) => (ONLY_ONE_SIDE.has(k) ? undefined : v)));
    if (port === 8305) refs[key] = value;
    else assert.deepEqual(value, refs[key], `TS vs Rust mismatch for ${key}`);
}

for (const [port, home, file, query, isTs] of [
    [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'", true],
    [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth", false],
]) {
    assert(home.startsWith("/scratch/"));
    const db = new Database(home + "/" + file);
    const { token } = db.query(query).get();
    const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };

    async function call(path, body, method = body ? "POST" : "GET") {
        const res = await fetch("http://127.0.0.1:" + port + "/api/" + path, {
            headers,
            method,
            body: body ? JSON.stringify(body) : undefined,
        });
        const text = await res.text();
        try {
            return [res.status, JSON.parse(text)];
        } catch {
            throw new Error(`Non-JSON response on port=${port} ${method} /api/${path} status=${res.status}: ${text.slice(0, 300)}`);
        }
    }

    const key = "/scratch/tasks-alias-project-" + port;
    const mgrKey = "/scratch/tasks-alias-mgr-" + port;
    mkdirSync(key);
    mkdirSync(mgrKey);
    assert.equal((await call("projects", { name: "alias-project", path: key }))[0], 201);
    assert.equal((await call("projects", { name: "alias-mgr", path: mgrKey }))[0], 201);

    db.query("INSERT INTO task_projects(project_key,project_path,enabled,enabled_by) VALUES(?,?,1,'user')").run(key, key);
    db.query("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('st-open',?,'To do','not_started')").run(key);
    db.query("INSERT INTO task_projects(project_key,project_path,enabled,enabled_by) VALUES(?,?,1,'user')").run(mgrKey, mgrKey);
    db.query("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('st-mgr',?,'To do','not_started')").run(mgrKey);

    if (isTs) {
        // Migrated Codex session: orig-codex-1 -> thread-codex-1
        db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to,last_known_title) VALUES('orig-codex-1','alias-project',?,'codex','thread-codex-1',NULL)").run(key);
        db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to,last_known_title) VALUES('thread-codex-1','alias-project',?,'codex',NULL,'Codex migrated worker')").run(key);
        db.query("INSERT INTO session_titles(session_id,title) VALUES('thread-codex-1','Codex migrated worker')").run();

        // Migrated Antigravity session: orig-ag-1 -> acp-ag-1
        db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to,last_known_title) VALUES('orig-ag-1','alias-project',?,'antigravity','acp-ag-1',NULL)").run(key);
        db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to,last_known_title) VALUES('acp-ag-1','alias-project',?,'antigravity',NULL,'Antigravity migrated worker')").run(key);
        db.query("INSERT INTO session_titles(session_id,title) VALUES('acp-ag-1','Antigravity migrated worker')").run();

        // Migrated Antigravity manager chat: orig-ag-mgr -> acp-ag-mgr
        db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to,last_known_title) VALUES('orig-ag-mgr','alias-mgr',?,'antigravity','acp-ag-mgr',NULL)").run(mgrKey);
        db.query("INSERT INTO session_metadata(session_id,project_name,project_path,provider_id,migrated_to,last_known_title) VALUES('acp-ag-mgr','alias-mgr',?,'antigravity',NULL,'Antigravity manager')").run(mgrKey);
        db.query("INSERT INTO session_titles(session_id,title) VALUES('acp-ag-mgr','Antigravity manager')").run();
    } else {
        // Rust representation (identical to what import/chat_sessions.rs and runtime produce)
        db.query("INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-codex-1','alias-project','Codex migrated worker','2026-12-03T00:00:00.000Z')").run();
        db.query("INSERT INTO codex_sessions(id,thread_id) VALUES('orig-codex-1','thread-codex-1')").run();
        db.query("INSERT INTO session_titles(session_id,title) VALUES('thread-codex-1','Codex migrated worker')").run();

        db.query("INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-ag-1','alias-project','Antigravity migrated worker','2026-12-03T00:00:00.000Z')").run();
        db.query("INSERT INTO other_chat_providers(id,provider) VALUES('orig-ag-1','antigravity')").run();
        db.query("INSERT INTO antigravity_sessions(id,acp_id) VALUES('orig-ag-1','acp-ag-1')").run();
        db.query("INSERT INTO session_titles(session_id,title) VALUES('acp-ag-1','Antigravity migrated worker')").run();

        db.query("INSERT INTO chat_sessions(id,project,title,created) VALUES('orig-ag-mgr','alias-mgr','Antigravity manager','2026-12-03T00:00:00.000Z')").run();
        db.query("INSERT INTO other_chat_providers(id,provider) VALUES('orig-ag-mgr','antigravity')").run();
        db.query("INSERT INTO antigravity_sessions(id,acp_id) VALUES('orig-ag-mgr','acp-ag-mgr')").run();
        db.query("INSERT INTO session_titles(session_id,title) VALUES('acp-ag-mgr','Antigravity manager')").run();
    }

    const insTask = db.query("INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,working_session_id,handed_off_at,created_at,updated_at) VALUES(?,?,?,?,'st-open','today','must',?,1000,1000,1000)");
    insTask.run(CODEX_LIVE_TASK, key, 1, "Codex live id task", "thread-codex-1");
    insTask.run(AG_LIVE_TASK, key, 2, "Antigravity live id task", "acp-ag-1");
    insTask.run(CODEX_ORIG_TASK, key, 3, "Codex orig id task", "orig-codex-1");
    insTask.run(AG_ORIG_TASK, key, 4, "Antigravity orig id task", "orig-ag-1");

    // Child check stored under pre-migration alias for AG_LIVE_TASK: TS shows it, ppm-rs shows it on no task.
    db.query("INSERT INTO task_child_checks(task_id,session_id,state,checked_at,last_progress_at) VALUES(?,'orig-ag-1','running',2000,1500)").run(AG_LIVE_TASK);

    // Session links on AG_LIVE_TASK referencing migrated Codex and Antigravity sessions
    db.query("INSERT INTO task_links(task_id,kind,ref,label,position,added_at) VALUES(?,'session','acp-ag-1',NULL,0,1000)").run(AG_LIVE_TASK);
    db.query("INSERT INTO task_links(task_id,kind,ref,label,position,added_at) VALUES(?,'session','orig-codex-1',NULL,1,1001)").run(AG_LIVE_TASK);

    // Manager chat stored under pre-migration alias for alias-mgr project
    db.query("INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?,?,'orig-ag-mgr','antigravity','user',1000)").run(mgrKey, mgrKey);
    db.query("INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at) VALUES(?,?,1,'Manager fallback task','st-mgr','today','must',1000,1000)").run(MGR_TASK, mgrKey);

    const normTask = (t) => ({ ...t, projectKey: "<projectKey>" });
    const normLinkState = (l) => ({ ...l, checkedAt: l.checkedAt ? "<ts>" : null });

    // 1. GET /api/tasks?project=alias-project (all 4 tasks resolve aliases to live IDs, providerId, title, state, check)
    const [listStatus, listBody] = await call("tasks?project=alias-project");
    assert.equal(listStatus, 200);
    const listTasks = listBody.data.tasks.map(normTask);
    assert.deepEqual(listTasks.map((t) => t.id), [CODEX_LIVE_TASK, AG_LIVE_TASK, CODEX_ORIG_TASK, AG_ORIG_TASK]);
    assert.equal(listTasks[0].workingSessionId, "thread-codex-1");
    assert.deepEqual(listTasks[0].workingSession, {
        kind: "session",
        session: { sessionId: "thread-codex-1", title: "Codex migrated worker", providerId: "codex", state: "idle", check: null },
    });
    assert.equal(listTasks[1].workingSessionId, "acp-ag-1");
    assert.deepEqual(listTasks[1].workingSession, {
        kind: "session",
        session: {
            sessionId: "acp-ag-1",
            title: "Antigravity migrated worker",
            providerId: "antigravity",
            state: "idle",
            check: isTs ? { state: "running", since: 1500, lastProgressAt: 1500 } : null,
        },
    });
    assert.equal(listTasks[2].workingSessionId, "thread-codex-1");
    assert.equal(listTasks[2].workingSession.session.providerId, "codex");
    assert.equal(listTasks[2].workingSession.session.title, "Codex migrated worker");
    assert.equal(listTasks[3].workingSessionId, "acp-ag-1");
    assert.equal(listTasks[3].workingSession.session.providerId, "antigravity");
    assert.equal(listTasks[3].workingSession.session.title, "Antigravity migrated worker");
    recordOrCompare("list-alias-project", port, listTasks);

    // 2. Session filter works with both orig and live IDs for Codex and Antigravity
    for (const [label, q, expectedIds] of [
        ["filter-codex-orig", "orig-codex-1", [CODEX_LIVE_TASK, CODEX_ORIG_TASK]],
        ["filter-codex-live", "thread-codex-1", [CODEX_LIVE_TASK, CODEX_ORIG_TASK]],
        ["filter-ag-orig", "orig-ag-1", [AG_LIVE_TASK, AG_ORIG_TASK]],
        ["filter-ag-live", "acp-ag-1", [AG_LIVE_TASK, AG_ORIG_TASK]],
    ]) {
        const [st, body] = await call("tasks?project=alias-project&session=" + encodeURIComponent(q));
        assert.equal(st, 200);
        const ids = body.data.tasks.map((t) => t.id);
        assert.deepEqual(ids, expectedIds, `${label} port=${port}`);
        recordOrCompare(label, port, ids);
    }

    // 3. Task detail & session linkStates parity for migrated Codex & Antigravity tasks
    for (const tid of [CODEX_LIVE_TASK, AG_LIVE_TASK]) {
        const [st, body] = await call("tasks/" + tid);
        assert.equal(st, 200);
        const norm = {
            task: normTask(body.data.task),
            linkStates: body.data.linkStates.map(normLinkState),
        };
        recordOrCompare("detail-" + tid, port, norm);
    }

    // 4. Batched /api/tasks/link-states parity
    const [lsStatus, lsBody] = await call(
        "tasks/link-states?ids=" + [CODEX_LIVE_TASK, AG_LIVE_TASK, CODEX_ORIG_TASK, AG_ORIG_TASK].join(","),
    );
    assert.equal(lsStatus, 200);
    const normBatch = Object.fromEntries(
        Object.entries(lsBody.data.tasks).map(([k, v]) => [
            k,
            { workingSession: v.workingSession, linkStates: v.linkStates.map(normLinkState) },
        ]),
    );
    recordOrCompare("batch-link-states", port, normBatch);

    // 5. Migrated Antigravity manager chat fallback parity
    const [mgrStatus, mgrBody] = await call("tasks?project=alias-mgr");
    assert.equal(mgrStatus, 200);
    const mgrTasks = mgrBody.data.tasks.map(normTask);
    assert.equal(mgrTasks.length, 1);
    assert.deepEqual(mgrTasks[0].workingSession, {
        kind: "manager",
        label: "Manager",
        session: { sessionId: "acp-ag-mgr", title: "Antigravity manager", providerId: "antigravity", state: "idle", check: null },
    });
    recordOrCompare("list-alias-mgr", port, mgrTasks);

    // 6. PATCH workingSessionId accepts both orig and live IDs for Codex & Antigravity and canonicalizes to live_id
    const [p1Status, p1Body] = await call("tasks/" + CODEX_LIVE_TASK, { revision: 1, workingSessionId: "orig-ag-1" }, "PATCH");
    assert.equal(p1Status, 200, JSON.stringify(p1Body));
    assert.equal(p1Body.data.task.workingSessionId, "acp-ag-1");
    assert.equal(p1Body.data.task.workingSession.session.providerId, "antigravity");
    recordOrCompare("patch-to-orig-ag", port, {
        workingSessionId: p1Body.data.task.workingSessionId,
        workingSession: p1Body.data.task.workingSession,
    });

    const [p2Status, p2Body] = await call("tasks/" + CODEX_LIVE_TASK, { revision: 2, workingSessionId: "thread-codex-1" }, "PATCH");
    assert.equal(p2Status, 200, JSON.stringify(p2Body));
    assert.equal(p2Body.data.task.workingSessionId, "thread-codex-1");
    assert.equal(p2Body.data.task.workingSession.session.providerId, "codex");
    recordOrCompare("patch-to-live-codex", port, {
        workingSessionId: p2Body.data.task.workingSessionId,
        workingSession: p2Body.data.task.workingSession,
    });

    db.close();
    console.log("PASS migrated Codex and Antigravity task working-session alias parity", port);
}
