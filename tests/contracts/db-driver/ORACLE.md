# PostgreSQL / MySQL driver fixtures

Status: **fixtures only.** No Rust driver was ported. The harness records what the TypeScript server (pinned b22b8718)
does against a real PostgreSQL 17 and MySQL 8.4 and lists, step by step, where the current Rust server differs.

## Run it

```sh
PPM_RS_BINARY=$HOME/.cache/ppm-rs-p9h2-target/debug/ppm-server PPM_REFERENCE=<ppm checkout> \
  tests/contracts/run-p9-db-driver.sh <postgres|mysql> <suite|all> <oracle|paired|check>
```

- Suites (separate, one fresh pair of servers each): `connections introspection query-edit rollback exports audit mcp`.
- `oracle` records the TS transcript to `oracle/<engine>-<suite>.json` and the Rust differences to
  `oracle/<engine>-<suite>.pending.json`; exits non-zero only if the TS side does not do what the suite expects.
- `paired` is the gate for the Rust port: fails on any difference between the two servers.
- `check` compares the TS transcript with the committed golden, to prove the oracle is deterministic. All 12 suites
  were run twice; every transcript was identical (timestamps, durations, tickets, home paths, database names and
  the container password are normalised; object keys are sorted).

## How it is isolated

- One disposable container per run (`postgres:17-alpine`, `mysql:8.4`, images already local), started by
  `containers.sh`: tmpfs data dir (no Docker volume), 1 GiB / 2 CPU / 512 pids, random password, published on
  `127.0.0.1` on a scratch port taken after `ss`, labelled with the run id and removed **by its recorded id** (only
  if its label still matches) on every exit.
- Both servers run in the usual `bwrap --unshare-all` sandbox with **no network at all**. They reach the container
  through two relays (`relay.py`) over a unix socket, so neither server can see the host loopback or live PPM.
- Each server gets its own database in the container (`ppm_ts`, `ppm_rs`), dropped and re-seeded before every suite
  from `seed-<engine>.sql`, so neither can see the other's writes. Direct `postgres` / `mysql2` clients read each side's
  own database after every write (`dbCheck`): a transcript is checked against the truth, not against a status.
- The MySQL driver is installed the way PPM does (`db-drivers/mysql/driver.json` + one bundle of the pinned mysql2
  3.24.4) but bundled locally, because the sandbox has no network.
- Ports 8363 (Rust) and 8365 (TS); preflight (`preflight.sh`) before every run.

## TypeScript reference behaviour

Things the Rust port must reproduce (or take to the manager as a deliberate deviation). All observed on both engines
unless noted.

Saved connections
- Create answers 201 with the sanitised row; a name is trimmed; a duplicate name is 409 with `field: "name"`; an
  empty name 400; a bad type lists `postgres, mysql, mariadb, sqlite`; the URL of the other engine family, a file
  path, an empty URL, a bad password mode / isolation level / query timeout are each a 400 with their own message
  and `field`.
- `readonly` defaults to 1 and `ai_access` to 1 (a form that unticks one says so). The row lists `server`, `user`,
  `default_database`, `single_database`, `allowed_databases`, `password_mode`, `logged_in` and never a password.
- `PUT` pointing a connection at another server drops every saved secret and says so in `secretsCleared`.
  `keepPassword` only keeps it when the user and host stay the same.
- `export` needs PPM's password (the auth token) in `ppmPassword` (403 `Wrong PPM password` otherwise) and carries
  the decrypted config; `import` renames clashes (`Name (2)`), skips bad rows with a message and answers 201.
- `POST /test` and `/connections/:id/test` answer **200 with `ok:false`** for a wrong password or an unreachable server
  (details carry SQLSTATE / errno, server, user, SSL, host name); 428 `DB_LOGIN_REQUIRED` for `askUser`/`askPassword`
  until `/login` succeeds; the login is held until `/disconnect` (`keepLogin: true` keeps it).
- MySQL: with the driver uninstalled every use answers 424 `DB_DRIVER_MISSING`; `/api/db/drivers` lists mysql and ssh
  with `state: installed|missing`.

Introspection
- A connection with a database in its URL is single-database: `?database=` naming any other database is a 400
  (`This connection uses only database "<db>"`). A server connection (`singleDatabase:false`, no database in the URL)
  takes `?database=` for a name on its allow-list and refuses any other with 400
  (`"x" is not one of this connection's allowed databases.`); with no `?database=` it uses the server's default.
  `/databases` lists the databases the account can see (the two scratch databases of this harness show up in both).
- Missing table: structure/grid/changeset 404 (`Table "public.nope" not found`, MySQL without the schema); `schema`
  answers 200 `[]`; `data` answers 500 with the driver's own message. An injected order column or table name is
  quoted, never run.
- `data` clamps `limit` to 1..1000; grid `limit` over 10000 is a 400. `rowKey` is the primary key, empty for a table
  with none (the grid is then read-only).

Typed query / edit
- In `/query` rows `bigint` (also a `bigserial` id) and `numeric`/`decimal` are JSON **strings**, `int` and floats are
  numbers, timestamps are the text the database prints, bytes are `{"$binary": base64, "size"}`; a PostgreSQL boolean is
  `true`/`false`, a MySQL `tinyint(1)` is `0`/`1`.
- Readonly connections refuse anything that is not a plain read (also `WITH … DELETE` and `SELECT … FOR UPDATE`)
  with 403 `Connection is readonly — …`.
- `/query/script` streams NDJSON (`start`, `running`, `statement`, `message`, `done`); a failing statement stops the
  run unless `continueOnError`; rows past `maxRows` set `truncated` (`maxRows` defaults to 1,000 and is clamped to
  1..100,000, any whole number in between is kept as given); cancelling by run id marks the statement `stopped: "user"`; an unknown run id answers
  `stopped:false`, not an error.
- A changeset is one transaction: a failing statement answers 400 (`Statement N of M failed … Nothing was saved.`),
  a row not found / changed since it was loaded answers 409, and the same delete key twice is one delete.
- MySQL rejects an ISO `…T…Z` timestamp (400); PostgreSQL accepts it. The old one-row endpoints run as changesets
  (409 when no row has the key).

Rollback
- After every failing changeset, bulk delete and legacy write the database holds exactly what it held before.
- Scripts run in autocommit: earlier statements of a stopped script **stay**; `BEGIN…ROLLBACK` and `BEGIN…COMMIT`
  work; a transaction left open is rolled back with an `error` message event; a session setting does not leak into the next
  run. PostgreSQL DDL is transactional; MySQL DDL commits implicitly.
- `writeOnce` needs PPM's password (403 `Wrong password`), writes once and the connection stays readonly.

Exports
- `/export` (CSV/JSON, limit capped at 10,000) and `/grid/export` for json, jsonl, sql, csv, csvSemicolon, csvExcel,
  tsv, xlsx, xml. The export returns a one-use ticket; the download is 404 the second time. At most 8 exports hold a
  slot at once (429 otherwise); a slot is held until the ticket is read.
- csvExcel is UTF-16LE with a BOM and a `sep=;` first line; sql writes dialect literals (`TRUE`, `'\xff00ab'` on
  PostgreSQL); xml writes `<cover>0xFF00AB</cover>`.
- **TS quirks the port has to decide on** (recorded in the goldens, not endorsed): the old `/export` CSV writes
  `[object Object]` for a JSON column and the binary value as raw bytes; `/export` of a missing table is a 500.

Auditing
- `/history` lists only what the editor and the AI ran (`/query`, `/query/script`), newest first, 50 per page, with
  `retentionDays: 30` and `maxSizeMb: 500`; grid filters, changesets, legacy writes and exports are audited but not
  listed there. Blocked statements are audited under the connection they were refused on. The SQL text is stored as
  typed. Offsets are clamped (negative → 0), `search` filters on the SQL text.

## Direct connection coverage

Run each engine in `paired` mode to compare the current binaries. The saved `.pending.json` files describe the Rust binary used when that particular oracle was recorded. Several were recorded before the driver port.

| Paired suite | PostgreSQL checks | MySQL checks |
| --- | ---: | ---: |
| connections | 81 | 86 |
| introspection | 71 | 64 |
| query-edit | 103 | 100 |
| rollback | 65 | 65 |
| exports and cell downloads | 78 | 75 |
| audit and saved history | 104 | 104 |
| DB MCP and approvals | 14 | 14 |

The separate TLS runner checks connection results, diagnostics and evidence of encryption on the wire. See `tests/contracts/run-p9-db-tls.sh`.

## Where the exports suite compares less than bytes, and why

- **`.xlsx` is compared by its unzipped files, not by its bytes.** The suite reads the zip's central directory and
  compares each entry's name, method, size, CRC and text. The container's compressed bytes (and so its total size)
  differ by a few bytes because the oracle runs under Bun, whose zlib deflates the same XML to different bytes than
  every Rust deflate tried (system zlib, miniz_oxide and zlib-rs all give 493 bytes for the books sheet where Bun gives
  488). Neither side's compressed bytes are reproducible by the other, and no consumer reads them; the decompressed
  entries are identical, which is the stricter check of the two.
- Every other export format (json, jsonl, sql, csv, csvSemicolon, csvExcel, tsv, xml) and Save cell to file (hex of
  the bytes) is compared byte for byte.
- A zip's time stamp (DOS date/time, now) is not compared either; it differs between any two runs of the oracle itself.

## What these fixtures do **not** cover (say so before relying on them)

- MariaDB (`type: "mariadb"`): no MariaDB image was used.
- SSH tunnels with a driver other than PostgreSQL/MySQL (see the SSH section below), `isolationLevel` effects, a standby/read-only server, long-running
  timeouts (`queryTimeoutSec`), more than one concurrent export beyond the slot limit.
- Structure editing (`/structure/preview`, `/structure/apply`) and the import/export jobs (`/impexp/*`).
- `?database=` on a server connection is exercised only on the allowed database and the refusals.

## SSH tunnels (`tests/contracts/run-p9-db-ssh.sh <postgres|mysql> <ssh-driver|ssh-agent|ssh-tls|all> [oracle|paired|check]`)

One disposable sshd container with the database container in its network namespace (the database has no address of its own),
scratch keys, password and passphrase made per run, a private ssh-agent started and stopped by saved PID. `ssh-driver`: 424
before install, install, password and key logins, bastion, host-key trust, failures, and teardown counted at the sshd per
server (Disconnect, Delete, removing the driver). `ssh-agent`: the agent method and `GET /api/db/ssh/agent`. `all` runs those two.

`ssh-tls` runs alone, against a database that serves TLS with a certificate naming only `db.fixture.test` (the sshd resolves
it to itself). A recorder inside the sshd container (`final-leg-relay.py`) reads the last leg, the SSH server's own plain-TCP
connection to the database. Cases: verify-full with the right name, a name and an address the certificate lacks, another CA,
verify-ca (name ignored), require, disable, no mode. Wire checks per side: the last leg is TLS (no marker in clear) for
verify-full / verify-ca / require, plain for disable / no mode, and the database password is never on it in clear text
(MySQL's password cache is flushed first, so authentication is the full one). Both sides verify against the database's host
name as written in the connection, not the tunnel's `127.0.0.1`.

Rust MySQL cannot be handed a stream, so it dials a unix socket in a private 0700 directory (socket 0600, peer uid checked on
accept, directory removed after the first accepted connection) that bridges into the tunnel. The vendored mysql_async is told
the socket is forwarded (`OptsBuilder::socket_forwarded(true)`, PPM-PATCH): it then negotiates TLS over it and never sends the
`caching_sha2` password as is, because the last leg is plain TCP. A real local socket (flag unset) behaves as before. The TLS
verification name is the connection's own host. Mutation checks, each of which makes `paired` fail: the flag not set, and
verifying against the loopback address instead of the database host. (A loopback TCP bridge was tried first and dropped: the
first peer to connect would own the forwarded transport, and mysql_async may reconnect through the server's `@@socket` path.)
