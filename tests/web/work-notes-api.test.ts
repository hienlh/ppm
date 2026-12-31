import { afterAll, expect, test } from "bun:test";
import { api } from "../../src/web/lib/api-client";
import { workNotesApi } from "../../src/web/lib/api-work-notes";

const real = { get: api.get, post: api.post, put: api.put };
const calls: string[] = [];
const record = (method: string) => (async (path: string) => { calls.push(`${method} ${path}`); return {}; }) as never;
Object.assign(api, { get: record("GET"), post: record("POST"), put: record("PUT") });
afterAll(() => { Object.assign(api, real); });

test("the Work notes block calls the project's work-notes routes", async () => {
  await workNotesApi.list("my app", "spec", "login page");
  await workNotesApi.announce("my app", "task", "t1", "hello");
  await workNotesApi.setOn("my app", true);
  expect(calls).toEqual([
    "GET /api/project/my%20app/work-notes?work_kind=spec&work_ref=login%20page",
    "POST /api/project/my%20app/work-notes",
    "PUT /api/project/my%20app/work-notes/switch",
  ]);
});
