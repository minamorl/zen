## What

Lane E2 of the zen document layer, **stacked on PR #99** (branch `lane/doclayer-phase1-laneE1-20261221`, base of this PR). If #99 is revised in review, this branch will be rebased onto the revised E1 branch. Design: `design-zen-document-layer.md` §2.1 / §4.1 / §4.2; task: editor crew lane E2.

- **Selection on DocState** (`selection.rs`, `apply.rs`): the selection is state, not document content (§2.1). `DocState` now carries a `Selection` — an `anchor` and a `head`, each a zen value-layer `Mark` with its own gravity. Fixed gravity assignment: a caret is right-gravity on both endpoints (typing at the caret advances it past the inserted text); a range is anchor-left / head-right (insertions at either endpoint are absorbed into the selection). `set_selection` is a host action (not a transaction) and rejects out-of-bounds endpoints.
- **Selection transport laws**: on every commit, `apply` transports the selection through the transaction's *recorded text delta* — the journal's `TextDelta`, the same value undo/redo are built from, not the raw input edit — using zen's `transport_marks`. Structure-only transactions leave the selection untouched. Fragment membership is fixed by law: a right-gravity caret at a split point lands at the start of the *second* fragment; a left-gravity caret stays at the end of the first; a caret inside a merged block keeps its relative offset. The model-based law cross-checks zen's `transport_marks` against the doc layer's `gravity::transport_endpoint` over random edits and random gravities (200 trials, fixed seed) — two independent transports of the same recorded change must agree.
- **Bundled undo/redo** (`history.rs`): one undoable step bundles, under the journal transaction id, the text transaction (forward/inverse `TextDelta` in the journal entry), the structure journal entry, and the selection snapshots before/after the commit. `undo`/`redo` apply the journal inverse / forward delta and restore the selection, atomically (plan-then-commit). Each undo/redo is itself recorded in the journal as a new transaction: the ledger is append-only and **never composed** (§4.2) — three one-character inserts are three journal entries and take three undos (law-tested). Grouping is left to the display layer, per the design.
- **Driving scenario** (`laws_e2.rs`): a host-independent typing-shaped scenario over `DocState` — type, split at the caret, type into the new fragment, merge, undo twice, redo once — fixing the expected document *and* selection after every step.

### Bug found in E1's delta layer (fixed here, flagged for review)

E2's random undo round-trip law produced two counterexamples to E1's stated delta law ("applying the exact inverse delta restores the document exactly"), both in `apply_delta`'s gravity transport of *unrecorded survivor* spans:

1. Undoing the deletion of a following block re-inserts `"\ncd"` at the preceding block's end; right-gravity transport stretched the preceding block over the restored text, and the restored block landed inside it.
2. A text replacement spanning a block boundary (deleting `b\nc` from `ab\ncd`, fusing into `ad`) leaves the preceding block's span value unchanged, so the delta does not record it — yet undoing the fusion must hand the suffix character back to the restored block, and transport also *shrinks* survivors, orphaning covered text; a survivor inline can likewise be stretched across a restored block boundary.

Fix (`delta.rs`, all no-ops on candidates that already satisfy the invariants, so previously-correct applications are untouched): after the recorded values are set, (a) unrecorded blocks overlapping a recorded block yield to it (trimmed at its boundary, stepping over the sibling terminator); (b) gaps left by shrunken survivors are re-covered by extending the neighbouring leaf, and container spans are refitted to their children; (c) inline spans are split at restored block boundaries (repair rule R3's resolution) and the structure is normalized (§4.3), merging same-kind duplicates the split creates. Both counterexamples are pinned as regression tests in `delta.rs` (`alg__delta__undo_delete_of_following_block__law__law`, `alg__delta__undo_cross_boundary_fusion__law__law`).

### Selective undo: what advanced, what remains

- Advanced: stack-discipline bundled undo is exact for **every** committed transaction, including structural transactions with later text-carrying ones — the case E1 left outside J2 — because it is J1 applied at each step, now wired with selection restoration and redo (law-tested over random mixed sequences: 12 trials × 12 steps, exact document at every undo step, exact document + selection at every redo step).
- Also advanced (tested scope of J2): a later transaction that *carries text* can satisfy J2's disjointness precondition — a same-length replacement inside a different block transports no span of the undone transaction — and selective undo then equals replay-without (`alg__journal__selective_undo_with_disjoint_text_later_txn__law__model`).
- Remaining: out-of-order selective undo where later text-carrying transactions *do* transport the undone transaction's spans is still covered only by J1 (last-transaction undo); no general law is claimed. `selective_undo` does not restore the selection (selection snapshots live in the stack discipline), and mixing `selective_undo` with stack undo/redo is the caller's responsibility — both are stated in `history.rs` module docs.

## 未検証リスト (not verified / not done)

- No independent verification lane has run against this PR yet.
- The workspace-level zen `EditHistory` (catalog/revision based) is **not** wired in: the bundled text transaction is the journal's `TextDelta`, the document layer's projection of a text transaction. Unifying the journal id with the coordinator's `(actor, nonce)` `TxnId` was already left open by E1 and remains open; the workspace `EditHistory` operates on workspace snapshots/catalogs, which the document layer does not maintain per commit.
- Undo/redo grouping (typing coalescing etc.) is intentionally absent from the ledger (§4.2); no display-layer grouping is implemented in this lane.
- Performance on large documents is unmeasured (inherited open question, unchanged).

## Gate (measured, baseline compared)

Baseline at the stack point (E1 head `f6ff8b8`, PR #99), measured in this scratch clone before any change: `cargo test --lib` = **505 passed / 0 failed** (matches PR #99's recorded numbers).

Red-first record (alg layer, this lane): the law suite was written against stubs first. Initial red: **合計 14（欠落 11 / 未実装 3 / バグ 0）** of 17 new tests — selection transport 欠落 6, undo/redo wiring 欠落 4, scenario 欠落 1; gravity assignment / bounds validation / structure-only selection 未実装 3. The 3 initially-green tests were the empty-history definitions and the J2-extension check (E1 machinery, new condition). During implementation the random round-trip law caught the E1 delta bug above (alg/law/バグ ×1 class, two counterexamples), fixed in the implementation — no test was weakened.

After this change:

- `cargo test` — **lib 524 passed / 0 failed** (505 baseline + 19 new, existing tests unmodified), bin 3, zen-git-merge bin 1, help 4, integration 13 + 6, doc 1 — every non-lib suite identical to baseline.
- `cargo test --lib alg__` — 51 passed (32 from E1 + 19 new; the whole lane is selectable by the layer prefix).
- New tests (19): selection gravity assignment (spec); transport units (caret right/left insertion, range boundary absorption, deletion clamping by gravity, split fragment membership, merge relative offset, structure-only no-op, out-of-bounds rejection); transport model law vs the endpoint model (200 trials); history units/laws (empty undo/redo, redo invalidation, journal-never-composed growth 3→4→5, stack undo exactness with text-after-structure, random undo/redo round-trip 12×12); J2-extension selective-undo law; the typing/split/merge scenario; 2 delta regression laws for the bug above.
- `cargo clippy --all-targets -- -D warnings` — clean. `cargo fmt --check` — clean.

Not merged: awaiting Yui's review. Stacked on #99 — if #99 changes in review, this branch will be rebased.
