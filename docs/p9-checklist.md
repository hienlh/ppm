# P9 acceptance checklist

Each item stays open until the paired fixtures pass after rebasing on main. HEAD c5588a7 covers SQLite file browsing, paging, CSV/JSON export, typed query results, atomic changeset rollback, standalone design preview and invalid share pages.

- [x] Database cascade discovery and application
- [x] Changeset preview
- [x] SQLite file query and edit auditing (saved-connection auditing travels with each driver)
- [x] Database MCP tools and approval flow (SQLite plus fixture PostgreSQL/MySQL reads, query tabs, single-use approvals, refusal, audit and transactional rollback; MySQL implicit DDL commits checked against stored rows)
- [ ] Structure edit previews and application on SQLite, PostgreSQL and MySQL
- [ ] Database import/export uploads, jobs and downloads on each engine
- [ ] Design style, tweaks, undo, HTML and ZIP downloads, and the share address
- [ ] All mounted P9 routes pass the paired inventory in `docs/p9-route-coverage.md`
- [ ] Saved SQLite connections: route discovery, query, edit, grid and downloads by saved connection ID
- [ ] External database drivers (PostgreSQL, MySQL)
- [ ] SSH tunnel driver: install, password and key authentication, PostgreSQL and MySQL connections, failure and disconnect cleanup against a disposable sshd
- [x] Canvas preview and refresh
- [x] Canvas token hard-cap rotation tested
- [x] Print preview (page and slide HTML, CSP, refresh refusal)
- [x] Owner and guest preview design system aliases
- [x] Project design CRUD and listing (list, read, create, rename, delete, apps list/read; p9-design-crud)
- [x] Design system (app) writes: create, update, delete (+deleteFiles), stale (real git repo), showcase; 270 paired checks, no `design:list_changed` for apps
- [x] `Date.parse` parity for manifest dates: legacy forms and local time (jsdate.rs; 21,800 Bun answers in `date_corpus.json` over 8 zones, 333 paired checks in New York, Kolkata, Lord Howe and UTC). Known gap: tzdata history differs from Bun's copy (America/Sao_Paulo, Dec 1950)
- [x] Valid share links and guest scope
- [x] Owner and guest comments
- [x] Design snapshots and restore (history, pre-restore backup, undo, interrupted swap recovery, automatic turn snapshots and system builtFrom stamp)
- [x] Design MCP tools (session-bound canvas checks, scoped replies, findings and PNG results)
- [x] Design shots (authenticated PNG route, expiry, missing files, response headers and bytes)
