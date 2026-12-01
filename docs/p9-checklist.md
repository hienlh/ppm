# P9 acceptance checklist

Acceptance ran on `main` baseline `80079d6` against TypeScript `b22b8718`. All 108 mounted route/method pairs matched, and each inventory entry names its behavioral fixture. The database suites matched on SQLite (832 steps), PostgreSQL (614) and MySQL (606). Direct TLS matched in 125 PostgreSQL and 135 MySQL cases. `cargo test -p ppm-server` passed all 333 tests.

- [x] Database cascade discovery and application
- [x] Changeset preview
- [x] SQLite file query and edit auditing (saved-connection auditing travels with each driver)
- [x] Database MCP tools and approval flow (SQLite plus fixture PostgreSQL/MySQL reads, query tabs, single-use approvals, refusal, audit and transactional rollback; MySQL implicit DDL commits checked against stored rows)
- [x] Structure edit previews and application on SQLite, PostgreSQL and MySQL
- [x] Database import/export uploads, jobs and downloads on each engine
- [x] Design style, tweaks, undo, HTML and ZIP downloads, and the share address
- [x] All mounted P9 routes pass the paired inventory in `docs/p9-route-coverage.md`
- [x] Saved SQLite connections: route discovery, query, edit, grid and downloads by saved connection ID
- [x] External database drivers (PostgreSQL, MySQL)
- [x] SSH tunnel driver: 424 before install, install, password, key file (ed25519, RSA, passphrase), agent and bastion logins, host-key trust and change refusal, failures, teardown on disconnect, delete and driver removal, `GET /api/db/ssh/agent`; PostgreSQL and MySQL against a disposable sshd (`tests/contracts/run-p9-db-ssh.sh`: 83 steps per engine including TLS through the tunnel, paired with the TypeScript oracle, 0 differences)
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
