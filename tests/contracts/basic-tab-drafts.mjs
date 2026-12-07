// ppm/42: each new chat tab keeps its own draft, `__new__:<tabId>` (TS src/shared/new-chat-draft.ts), against
// the TypeScript fix ab4cd705c. Two new tabs used to share the project's one `__new__` row, so text typed in one
// appeared in the other. Covers the draft routes with tab ids (which hold ':' and '/'), `/chat/prepare` answering
// the asking tab's draft, and the clean-up after a bulk delete of old chats: the old `__new__` row goes, a tab's
// draft stays while its tab is in the saved layout or is recent, and goes once old with no tab.
import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { call, compare, check, finish, HOMES } from "/contracts/basic-lib.mjs";

const root = "/scratch/tab-drafts";
mkdirSync(root);
for (const side of ["ts", "rs"]) {
  check(side + " registers the project", (await call(side, "/api/projects", "POST", { name: "tab-drafts", path: root })).status === 201, side);
}
const P = "/api/project/tab-drafts";
const draft = (id) => P + "/chat/drafts/" + encodeURIComponent(id);
const TAB_A = "chat:default/tab-a", TAB_B = "chat:claude/tab-b";
const withoutTime = (v) => { if (v.body?.data?.updatedAt) v.body.data.updatedAt = "T"; return v; };

// Two new tabs, two drafts.
await compare("tab A saves", draft("__new__:" + TAB_A), "PUT", { content: "typed in A", attachments: "[]" });
await compare("tab B saves", draft("__new__:" + TAB_B), "PUT", { content: "typed in B", attachments: "[]" });
await compare("tab A reads its own", draft("__new__:" + TAB_A), "GET", undefined, { normalize: withoutTime, expectStatus: 200 });
await compare("tab B reads its own", draft("__new__:" + TAB_B), "GET", undefined, { normalize: withoutTime });
await compare("the old shared row is empty", draft("__new__"), "GET", undefined, { normalize: withoutTime });

// Prepare answers the asking tab's draft; with no tab, the old row.
const draftOnly = (v) => ({ status: v.status, draft: v.body?.data?.draft ? { ...v.body.data.draft, updatedAt: "T" } : v.body?.data?.draft, error: v.body?.error });
for (const [label, body] of [["tab A", { tabId: TAB_A }], ["tab B", { tabId: TAB_B }], ["a tab with no draft", { tabId: "chat:default/tab-c" }], ["no tab", {}], ["an empty tab id", { tabId: "" }], ["a tab id that is not a string", { tabId: 7 }]]) {
  await compare("prepare for " + label, P + "/chat/prepare", "POST", { providerId: "claude", skipPick: true, ...body }, { normalize: draftOnly, expectStatus: 200 });
}

// Closing tab A deletes its draft only.
await compare("tab A closes", draft("__new__:" + TAB_A), "DELETE");
await compare("tab A's draft is gone", draft("__new__:" + TAB_A), "GET", undefined, { normalize: withoutTime });
await compare("tab B's draft is kept", draft("__new__:" + TAB_B), "GET", undefined, { normalize: withoutTime });

// Clean-up after a bulk delete of old chats.
const layout = { panels: { p1: { id: "p1", tabs: [{ id: "chat:default/open-tab", type: "chat" }, { id: "chat:default/gone-tab-longer", type: "chat" }] } } };
await compare("layout saved", P + "/workspace", "PUT", { layout }, { normalize: (v) => ({ status: v.status, ok: v.body?.ok }) });
for (const id of ["__new__", "__new__:chat:default/open-tab", "__new__:chat:default/gone-tab", "__new__:chat:default/recent-tab"]) {
  await compare("seed " + id, draft(id), "PUT", { content: "seed " + id, attachments: "[]" });
}
// Age the open tab's and the gone tab's drafts past the 7-day grace, on both sides.
for (const [home, file] of [[HOMES.ts, "ppm.db"], [HOMES.rs, "ppm-rs.db"]]) {
  const db = new Database(join(home, file));
  try {
    db.query("UPDATE chat_drafts SET updated_at=datetime('now','-8 days') WHERE session_id IN ('__new__:chat:default/open-tab','__new__:chat:default/gone-tab')").run();
  } finally { db.close(); }
}
await compare("bulk delete of old chats", P + "/chat/sessions?olderThanDays=1", "DELETE", undefined, { expectStatus: 200 });
for (const id of ["__new__", "__new__:chat:default/open-tab", "__new__:chat:default/gone-tab", "__new__:chat:default/recent-tab", "__new__:" + TAB_B]) {
  await compare("after the clean-up: " + id, draft(id), "GET", undefined, { normalize: withoutTime });
}
for (const side of ["ts", "rs"]) {
  const left = (id) => call(side, draft(id)).then((r) => r.body?.data !== null);
  check(side + ": the old shared row and the gone tab's draft were removed, the rest kept",
    !(await left("__new__")) && !(await left("__new__:chat:default/gone-tab"))
    && (await left("__new__:chat:default/open-tab")) && (await left("__new__:chat:default/recent-tab")), side);
}
finish("basic-tab-drafts");
