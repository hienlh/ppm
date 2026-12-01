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
