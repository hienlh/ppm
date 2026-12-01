# Local patch to html5ever 0.39.0

Upstream calls `TreeSink::pop` only from `pop()`, `remove_from_stack()` and `end()`. The other
ways the tree builder drops an element from the stack of open elements (`pop_until`,
`pop_until_current`, truncating to a formatting element, truncating for "any other end tag" and
the adoption agency's inner-loop removals) never tell the sink. parse5 reports every one of
them to `onItemPop`, which is where its source locations get their end offsets, so the design
comments' element ranges need them.

Every changed line is marked `PPM-PATCH` in `src/tree_builder/mod.rs`; nothing else differs from
the published crate (tests, benches and examples are left out). Also `rules.rs` (frameset in body, foreign end tags). Remove this directory and the
`[patch.crates-io]` entry once upstream reports every pop.

## Provenance and license

- Upstream: html5ever 0.39.0 from crates.io (https://github.com/servo/html5ever), `.crate` sha256 `46a1761807faccc9a19e86944bbf40610014066306f96edcdedc2fb714bcb7b8`.
- License: MIT OR Apache-2.0, unchanged. `LICENSE-MIT` and `LICENSE-APACHE` are kept, and every one of the 15 files under `src/` still carries its original "Licensed under the Apache License … or the MIT license" header. Modified lines are marked `PPM-PATCH`.
- Reproduce the patch: `diff -ru ~/.cargo/registry/src/*/html5ever-0.39.0/src vendor/html5ever/src`. The manifest is identical to the published one, so its `[[bench]]`/`[[example]]` entries name files that are not vendored; Cargo does not build those for a dependency.
