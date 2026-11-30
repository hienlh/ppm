# API differences from the TypeScript reference

Each intentional difference has a contract test that checks both servers. Preserve UI-visible behavior unless a change has been reviewed.

| Route | Request | TypeScript state after response | Rust state after response | Reason and test |
|---|---|---|---|---|
| `PATCH /api/settings/files` | `{"filesExclude":["**/partial"],"useIgnoreFiles":"no"}` with an initially empty `filesExclude` | Returns 400 and saves `filesExclude=["**/partial"]`. Other fields retain their previous values. | Returns the same 400 and preserves all previous settings. | A rejected edit must leave the previous settings intact. The file contract reads the full settings object after the rejection on each server. See [p2-files.mjs](../tests/contracts/p2-files.mjs). |
| `GET /api/project/{name}/files/read` and `PUT /api/project/{name}/files/write` | Open or save a project filename sharing the device and inode of a protected credential or backup. | The project file service checks the pathname. It has no protected-inode registry. | Returns 403 before reading or writing file contents, including after credential rotation. | A different filename must not grant access to protected bytes. Ordinary hard links retain Linux save semantics on both servers. The Rust-only refusal check uses a synthetic secret. See [p2-files.mjs](../tests/contracts/p2-files.mjs). |
| Both GET `docx-html` routes | Preview a DOCX larger than 50 MiB | Reads the whole file before conversion. | Returns HTTP 413 with `{"ok":false,"error":"File too large to preview."}` before starting Mammoth. | Bounds memory in the same way as the XLSX preview. The contract uses a disposable sparse file. |
