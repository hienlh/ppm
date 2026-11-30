# API differences from the TypeScript reference

Each intentional difference has a contract test that checks both servers. Preserve UI-visible behavior unless a change has been reviewed.

| Route | Request | TypeScript state after response | Rust state after response | Reason and test |
|---|---|---|---|---|
| `PATCH /api/settings/files` | `{"filesExclude":["**/partial"],"useIgnoreFiles":"no"}` with an initially empty `filesExclude` | Returns 400 and saves `filesExclude=["**/partial"]`. Other fields retain their previous values. | Returns the same 400 and preserves all previous settings. | A rejected edit must leave the previous settings intact. The file contract reads the full settings object after the rejection on each server. See [p2-files.mjs](../tests/contracts/p2-files.mjs). |
