# Basic routes: P1-P7 gaps closed with paired fixtures

Branch `p1-p7-basic-routes`, started from `7a4f695`. Owner list: PLAN.md "P1-P7 gaps" (98 pairs) plus the 14 "Mounted methods returning 405" rows assigned to Basic routes (cb30959). Six Clawbot pairs and `PUT /api/settings/clawbot` belong to P8 Telegram; account credential pairs belong to P10.

Every row names the suite that exercises the route against the pinned TypeScript server (`b22b8718`) and ppm-rs in one private namespace (ports 8383 Rust / 8385 TS, scratch `PPM_HOME` and `PPM_RS_HOME`), through `tests/contracts/run-on-private-ports.sh <suite>`. Suites compare status, content type and body after normalising generated values, and the files each server leaves behind.

## Run record

| Item | Value |
|---|---|
| Web build (copied, read-only, git-excluded `dist/web`) | tree sha256 `23b6fdbe513b01961a934836005bec6bd835ee8e8e8eae6c8560df8de92a34cf`, from the main checkout's build |
| Runner | `tests/contracts/run-on-private-ports.sh`, `PORT_RUST=8383 PORT_REFERENCE=8385`, `CARGO_TARGET_DIR=~/.cache/ppm-rs-basic-routes-target`, binary copied by `scripts/locked-cargo.sh build ~/.cache/ppm-rs-basic-routes-fixture` |
| Isolation | `bwrap --unshare-all --clearenv --die-with-parent` inside `systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0`; only the scratch directory is writable |
| Before each build | `/home` unallocated >= 10 GiB, `/tmp` free >= 4 GiB, netconsole loaded, `freeze-watch` active (all checked by `locked-cargo.sh`) |

## Batches

| Batch | Suite (sha256) | Binary (sha256) | Result |
|---|---|---|---|
| 1. Projects | `basic-projects.mjs` `01ef2e74ba78...` + `basic-lib.mjs` `3caa3638a7b4...` | `9517789c7890...` (tree `1dd7188bd31e...` + batch edits) | 95 pass, 0 fail |

### Batch 1 pairs

| Method | Route | Fixture cases |
|---|---|---|
| PATCH | `/api/projects/:name` | rename, trim, blank name, reserved names, duplicate name/path, missing folder, move with dotted path, move+rename, refused rename leaves path, unknown project, invalid JSON, workspace after rename |
| DELETE | `/api/projects/:name` | by name, by absolute path, unknown, twice, login required, avatar file removed when unreferenced |
| PATCH | `/api/projects/:name/color` | set, clear with null and empty string, unknown project, invalid JSON, no content type, list shows colour |
| GET, POST, DELETE | `/api/projects/:name/image` | before upload, upload, bytes + cache headers, shared file between projects, replace, delete, not multipart, missing file, text part, 2,000,001 bytes, 2,000,000 bytes, unknown project |
| GET | `/api/projects/last-clone-dir` | empty, raw target after clone, `~` kept |
| PATCH | `/api/projects/reorder` | order, unknown and duplicate names, empty, not an array, missing field, invalid JSON, login |
| GET | `/api/projects/suggest-dirs` | nested repos, skip list, hidden, symlink, depth limit, `q` by name and path, repo root, missing folder, file, five-minute cache, default home |

Also covered: the `projects:changed` push on `/ws/global` after a write; project list now carries `color`.
