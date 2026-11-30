# API differences from the TypeScript reference

As in TS, the protected set guards PPM’s own file reads, writes, transfers, previews, downloads and uploads, including named raw working-tree files served directly by PPM. Commands the user runs, including native Git, have terminal filesystem authority.

Each intentional difference has a contract test that checks both servers. Preserve UI-visible behavior unless a change has been reviewed.

| Route | Request | TypeScript state after response | Rust state after response | Reason and test |
|---|---|---|---|---|
| `PATCH /api/settings/files` | `{"filesExclude":["**/partial"],"useIgnoreFiles":"no"}` with an initially empty `filesExclude` | Returns 400 and saves `filesExclude=["**/partial"]`. Other fields retain their previous values. | Returns the same 400 and preserves all previous settings. | A rejected edit must leave the previous settings intact. The file contract reads the full settings object after the rejection on each server. See [p2-files.mjs](../tests/contracts/p2-files.mjs). |
| `GET /api/project/{name}/files/read` and `PUT /api/project/{name}/files/write` | Open or save a project filename sharing the device and inode of a protected credential or backup. | The project file service checks the pathname. It has no protected-inode registry. | Returns 403 before reading or writing file contents, including after credential rotation. | A different filename must not grant access to protected bytes. Ordinary hard links retain Linux save semantics on both servers. The Rust-only refusal check uses a synthetic secret. See [p2-files.mjs](../tests/contracts/p2-files.mjs). |
| Both GET `docx-html` routes | Preview a DOCX larger than 50 MiB | Reads the whole file before conversion. | Returns HTTP 413 with `{"ok":false,"error":"File too large to preview."}` before starting Mammoth. | Bounds memory in the same way as the XLSX preview. The contract uses a disposable sparse file. |
| Project editor read, compare and bulk replace | Read a project file larger than 5 MiB into memory | The project reader has no cap. | Read and compare return 413. Bulk replace reports a per-file error before making edits. | Uses the reference OS editor's 5 MiB whole-file read limit. Raw downloads remain streamed. |
| Git file-blob and file-full-diff reads | Read a revision or a working-tree file larger than 5 MiB | Returns its bytes or the full-diff description. | Returns 413 with the file-size error envelope. | Uses the existing Git index-base limit. The contract checks both servers with a 5 MiB + 1 byte blob. |
