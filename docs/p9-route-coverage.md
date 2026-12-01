# P9 route coverage

At local merge `b1677c3`, the paired sweep on ports 8303/8305 matched all 108 route statuses against TypeScript. The tested Rust binary had SHA-256 `f7c18d220ad9bacc6d42dd5de1b86157a01efaf905a7d171d18272a204e19165`.

The fixture enumerates the Hono routes mounted by the TypeScript reference at `b22b8718`. It sends each method to both servers with a scratch project, disposable design, empty request bodies and unknown record IDs. The MCP endpoints use POST and the guest catch-all uses GET. A matching refusal checks routing. Successful operations have separate contract suites.

| Route | Method | Rust HTTP | TS HTTP | Fixture |
| --- | --- | ---: | ---: | --- |
| `/api/db-tools-mcp` | ALL | 401 | 401 | p9-db-mcp, mcp |
| `/api/db/ai-approvals/:requestId` | POST | 404 | 404 | p9-db-mcp, mcp |
| `/api/db/connections` | GET | 200 | 200 | connections |
| `/api/db/connections` | POST | 400 | 400 | connections |
| `/api/db/connections/:id` | DELETE | 404 | 404 | connections |
| `/api/db/connections/:id` | GET | 404 | 404 | connections |
| `/api/db/connections/:id` | PUT | 404 | 404 | connections |
| `/api/db/connections/:id/cell` | PUT | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/changeset/apply` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/changeset/preview` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/columns` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/config` | GET | 404 | 404 | connections |
| `/api/db/connections/:id/data` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/databases` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/disconnect` | POST | 404 | 404 | connections |
| `/api/db/connections/:id/duplicate` | POST | 404 | 404 | connections |
| `/api/db/connections/:id/export` | GET | 404 | 404 | exports |
| `/api/db/connections/:id/grid` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/grid/cell` | POST | 404 | 404 | exports |
| `/api/db/connections/:id/grid/count` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/grid/export` | POST | 404 | 404 | exports |
| `/api/db/connections/:id/grid/values` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/history` | GET | 404 | 404 | audit |
| `/api/db/connections/:id/impexp/export` | POST | 404 | 404 | job-exports, p9-impexp |
| `/api/db/connections/:id/impexp/import` | POST | 404 | 404 | job-imports, p9-impexp |
| `/api/db/connections/:id/login` | POST | 404 | 404 | connections |
| `/api/db/connections/:id/object-sql` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/objects` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/query` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/query/cancel` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/query/script` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/row` | DELETE | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/row` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/rows/delete` | POST | 404 | 404 | query-edit, sqlite-query-edit |
| `/api/db/connections/:id/schema` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/structure` | GET | 404 | 404 | introspection, sqlite-structure |
| `/api/db/connections/:id/structure/apply` | POST | 404 | 404 | structure-edit, structure-commands |
| `/api/db/connections/:id/structure/preview` | POST | 404 | 404 | structure-edit, structure-commands |
| `/api/db/connections/:id/tables` | GET | 404 | 404 | connections |
| `/api/db/connections/:id/test` | POST | 404 | 404 | connections |
| `/api/db/connections/export` | POST | 403 | 403 | connections |
| `/api/db/connections/folder` | POST | 400 | 400 | connections |
| `/api/db/connections/import` | POST | 400 | 400 | connections |
| `/api/db/drivers` | GET | 200 | 200 | connections |
| `/api/db/drivers/:id` | DELETE | 404 | 404 | connections |
| `/api/db/drivers/:id/install` | POST | 404 | 404 | connections |
| `/api/db/grid-export/:ticket` | GET | 404 | 404 | exports |
| `/api/db/impexp/jobs/:id` | GET | 404 | 404 | job-imports, job-exports |
| `/api/db/impexp/jobs/:id/download` | POST | 404 | 404 | job-exports, p9-impexp |
| `/api/db/impexp/jobs/:id/stop` | POST | 404 | 404 | job-imports, p9-impexp |
| `/api/db/impexp/uploads` | PUT | 400 | 400 | p9-impexp |
| `/api/db/impexp/uploads/:id` | DELETE | 200 | 200 | p9-impexp |
| `/api/db/impexp/uploads/:id/preview` | POST | 400 | 400 | p9-impexp |
| `/api/db/search` | GET | 200 | 200 | connections |
| `/api/db/ssh/agent` | GET | 200 | 200 | ssh-agent |
| `/api/db/test` | POST | 400 | 400 | connections |
| `/api/design-mcp` | ALL | 401 | 401 | p9-design-mcp |
| `/api/design-preview` | POST | 400 | 400 | p9-preview |
| `/api/design-preview/content/:token/*` | GET | 404 | 404 | p9-preview |
| `/api/design-shares/address` | GET | 200 | 200 | p9-guest |
| `/api/design-shots/:file` | GET | 404 | 404 | p9-shots |
| `/api/project/:name/designs` | GET | 200 | 200 | p9-design-crud |
| `/api/project/:name/designs` | POST | 400 | 400 | p9-design-crud |
| `/api/project/:name/designs/:slug` | DELETE | 400 | 400 | p9-design-crud |
| `/api/project/:name/designs/:slug` | GET | 200 | 200 | p9-design-crud |
| `/api/project/:name/designs/:slug` | PATCH | 400 | 400 | p9-design-crud |
| `/api/project/:name/designs/:slug/check/:requestId` | POST | 400 | 400 | p9-design-mcp |
| `/api/project/:name/designs/:slug/comments` | GET | 200 | 200 | p9-comments |
| `/api/project/:name/designs/:slug/comments` | POST | 400 | 400 | p9-comments |
| `/api/project/:name/designs/:slug/comments/:id` | DELETE | 404 | 404 | p9-comments |
| `/api/project/:name/designs/:slug/comments/:id` | PATCH | 404 | 404 | p9-comments |
| `/api/project/:name/designs/:slug/comments/:id/replies` | POST | 404 | 404 | p9-comments |
| `/api/project/:name/designs/:slug/comments/:id/replies/:replyId` | DELETE | 404 | 404 | p9-comments |
| `/api/project/:name/designs/:slug/comments/:id/replies/:replyId` | PATCH | 404 | 404 | p9-comments |
| `/api/project/:name/designs/:slug/comments/context` | POST | 400 | 400 | p9-comments |
| `/api/project/:name/designs/:slug/export/html` | GET | 404 | 404 | p9-design-export |
| `/api/project/:name/designs/:slug/export/zip` | GET | 200 | 200 | p9-design-export |
| `/api/project/:name/designs/:slug/history` | GET | 200 | 200 | p9-comments |
| `/api/project/:name/designs/:slug/history/:id/restore` | POST | 400 | 400 | p9-comments |
| `/api/project/:name/designs/:slug/shares` | GET | 200 | 200 | p9-guest |
| `/api/project/:name/designs/:slug/shares` | POST | 400 | 400 | p9-guest |
| `/api/project/:name/designs/:slug/shares/:id` | DELETE | 404 | 404 | p9-guest |
| `/api/project/:name/designs/:slug/shares/:id` | PATCH | 404 | 404 | p9-guest |
| `/api/project/:name/designs/:slug/shares/:id/changes` | GET | 404 | 404 | p9-comments, p9-route-coverage |
| `/api/project/:name/designs/:slug/shares/:id/comments` | DELETE | 404 | 404 | p9-comments, p9-route-coverage |
| `/api/project/:name/designs/:slug/style` | POST | 400 | 400 | p9-design-edit |
| `/api/project/:name/designs/:slug/tweaks` | GET | 200 | 200 | p9-design-tweaks |
| `/api/project/:name/designs/:slug/tweaks` | POST | 400 | 400 | p9-design-tweaks |
| `/api/project/:name/designs/:slug/undo` | POST | 404 | 404 | p9-design-edit |
| `/api/project/:name/designs/systems` | GET | 200 | 200 | p9-design-crud |
| `/api/project/:name/designs/systems` | POST | 400 | 400 | p9-design-crud |
| `/api/project/:name/designs/systems/:id` | DELETE | 400 | 400 | p9-design-crud |
| `/api/project/:name/designs/systems/:id` | GET | 404 | 404 | p9-design-crud |
| `/api/project/:name/designs/systems/:id` | PATCH | 404 | 404 | p9-design-crud |
| `/api/project/:name/designs/systems/:id/showcase` | POST | 404 | 404 | p9-design-crud |
| `/api/project/:name/designs/systems/:id/stale` | GET | 404 | 404 | p9-design-crud |
| `/s` | ALL | 404 | 404 | p9-guest |
| `/s/:code` | GET | 404 | 404 | p9-guest |
| `/s/:code/comments` | GET | 404 | 404 | p9-comments, p9-route-coverage |
| `/s/:code/comments` | POST | 403 | 403 | p9-comments, p9-route-coverage |
| `/s/:code/comments/:id` | DELETE | 403 | 403 | p9-comments, p9-route-coverage |
| `/s/:code/comments/:id` | PATCH | 403 | 403 | p9-comments, p9-route-coverage |
| `/s/:code/comments/:id/replies` | POST | 403 | 403 | p9-comments, p9-route-coverage |
| `/s/:code/comments/:id/replies/:replyId` | DELETE | 403 | 403 | p9-comments, p9-route-coverage |
| `/s/:code/comments/:id/replies/:replyId` | PATCH | 403 | 403 | p9-comments, p9-route-coverage |
| `/s/:code/f/*` | GET | 404 | 404 | p9-guest |
| `/s/:code/info` | GET | 404 | 404 | p9-guest |
| `/s/*` | ALL | 404 | 404 | p9-guest |
