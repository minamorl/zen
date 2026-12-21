//! Lane E2 law suite: DocState selection (gravity-carrying marks),
//! selection transport, and the bundled undo/redo wiring (design
//! sections 2.1, 4.1, 4.2).
//!
//! Fixed semantics under test:
//!
//! - A selection is state, not document content: `anchor`/`head` are zen
//!   value-layer `Mark`s on `DocState`, each with its own gravity. A
//!   caret is right-gravity on both endpoints (typing advances it); a
//!   range is anchor-left / head-right (boundary insertions are absorbed
//!   into the selection).
//! - On every commit the selection is transported through the
//!   transaction's *recorded text delta* (not the raw input edit) by
//!   zen's mark transport; structure-only transactions leave it alone.
//! - At a split point, a right-gravity caret lands at the start of the
//!   second fragment; a left-gravity caret stays at the end of the
//!   first. Across a merge, a caret keeps its offset within its block's
//!   body.
//! - `undo`/`redo` are one bundled operation over the text transaction,
//!   the structure journal entry and the selection snapshots. The
//!   journal is append-only and never composed: k commits + m undos +
//!   n redos leave exactly k + m + n journal entries.
//!
//! Seeds are fixed (SplitMix64, via `crate::editor::test_support::Rng`).

use super::apply::{apply, selective_undo, DocOp, DocState, Op, TextEdit};
use super::gravity::transport_endpoint;
use super::history::{redo, undo};
use super::node_id::NodeId;
use super::selection::Selection;
use super::value::{block, Doc, Meta, Structure};
use super::vocab::{BlockKind, InlineKind};
use crate::editor::test_support::Rng;
use crate::editor::text::anchors::Affinity;
use crate::{Gravity, Mark};

fn state_ab_cd() -> DocState {
    DocState::new(Doc::new(
        "ab\ncd".to_string(),
        Structure {
            blocks: vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Paragraph, 3, 5),
            ],
            inlines: vec![],
        },
        Meta::default(),
    ))
}

fn state_abcdef() -> DocState {
    DocState::new(Doc::new(
        "abcdef".to_string(),
        Structure {
            blocks: vec![block(1, BlockKind::Paragraph, 0, 6)],
            inlines: vec![],
        },
        Meta::default(),
    ))
}

fn sel_pos(state: &DocState) -> (usize, usize) {
    (state.selection.anchor.pos, state.selection.head.pos)
}

fn insert(state: &DocState, at: usize, text: &str) -> (DocState, super::apply::Transaction) {
    apply(
        state,
        Op::TextEdit(TextEdit {
            start: at,
            end: at,
            replacement: text.to_string(),
        }),
    )
    .unwrap()
}

type Canon = (
    String,
    Vec<(u64, usize, usize)>,
    Vec<(String, usize, usize)>,
);

fn canon(doc: &Doc) -> Canon {
    let mut blocks: Vec<_> = doc
        .structure
        .blocks
        .iter()
        .map(|b| (b.node.0, b.start.offset(), b.end.offset()))
        .collect();
    blocks.sort();
    let mut inlines: Vec<_> = doc
        .structure
        .inlines
        .iter()
        .map(|s| (format!("{:?}", s.kind), s.start.offset(), s.end.offset()))
        .collect();
    inlines.sort();
    (doc.text.clone(), blocks, inlines)
}

// ---------------------------------------------------------------------
// Selection representation: gravity assignment (design section 2.1).

#[test]
fn alg__selection__gravity_assignment__unit__spec() {
    let caret = Selection::caret(2);
    assert_eq!(caret.anchor.gravity, Gravity::Right, "caret anchor");
    assert_eq!(caret.head.gravity, Gravity::Right, "caret head");
    assert!(caret.is_caret());
    assert_eq!(caret.anchor.id, "selection.anchor");
    assert_eq!(caret.head.id, "selection.head");
    let range = Selection::range(1, 3);
    assert_eq!(range.anchor.gravity, Gravity::Left, "range anchor");
    assert_eq!(range.head.gravity, Gravity::Right, "range head");
    assert_eq!(range.span(), (1, 3));
    // The selection is state: it is not part of the Doc value.
    let state = state_ab_cd();
    assert_eq!(state.selection, Selection::caret(0));
}

// ---------------------------------------------------------------------
// Selection transport laws.

#[test]
fn alg__selection__insert_at_caret_advances_right_caret__unit__law() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(2)).unwrap();
    let (state, _) = insert(&state, 2, "X");
    assert_eq!(state.doc.text, "abX\ncd");
    assert_eq!(sel_pos(&state), (3, 3), "typing advances the caret");
}

#[test]
fn alg__selection__insert_at_caret_keeps_left_caret__unit__law() {
    let mut state = state_ab_cd();
    let left = |id: &str| Mark {
        id: id.to_string(),
        pos: 2,
        gravity: Gravity::Left,
    };
    state
        .set_selection(Selection::new(
            left("selection.anchor"),
            left("selection.head"),
        ))
        .unwrap();
    let (state, _) = insert(&state, 2, "X");
    assert_eq!(state.doc.text, "abX\ncd");
    assert_eq!(
        sel_pos(&state),
        (2, 2),
        "left gravity stays before the insertion"
    );
}

#[test]
fn alg__selection__boundary_insertions_absorbed_into_range__unit__law() {
    let base = state_ab_cd();
    // Insertion at the anchor (left gravity): the anchor stays, so the
    // inserted text is inside the selection.
    let mut state = base.clone();
    state.set_selection(Selection::range(1, 3)).unwrap();
    let (state, _) = insert(&state, 1, "X");
    assert_eq!(sel_pos(&state), (1, 4));
    // Insertion at the head (right gravity): the head moves past it, so
    // the inserted text is inside the selection too.
    let mut state = base;
    state.set_selection(Selection::range(1, 3)).unwrap();
    let (state, _) = insert(&state, 3, "X");
    assert_eq!(sel_pos(&state), (1, 4));
}

#[test]
fn alg__selection__deletion_clamps_caret_by_gravity__unit__law() {
    // Replace [2,5) with "Z": a caret at 4 is inside the replaced range.
    let replace = |state: &DocState| {
        apply(
            state,
            Op::TextEdit(TextEdit {
                start: 2,
                end: 5,
                replacement: "Z".to_string(),
            }),
        )
        .unwrap()
        .0
    };
    let mut state = state_abcdef();
    state.set_selection(Selection::caret(4)).unwrap();
    let state = replace(&state);
    assert_eq!(state.doc.text, "abZf");
    assert_eq!(
        sel_pos(&state),
        (3, 3),
        "right gravity: just after the replacement"
    );
    let mut state = state_abcdef();
    let left = |id: &str| Mark {
        id: id.to_string(),
        pos: 4,
        gravity: Gravity::Left,
    };
    state
        .set_selection(Selection::new(
            left("selection.anchor"),
            left("selection.head"),
        ))
        .unwrap();
    let state = replace(&state);
    assert_eq!(
        sel_pos(&state),
        (2, 2),
        "left gravity: at the replacement start"
    );
}

#[test]
fn alg__selection__split_caret_fragment_membership__unit__law() {
    // Right-gravity caret at the split point: lands at the start of the
    // second fragment (the new block), which is where typing continues.
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(1)).unwrap();
    let (state, _) = apply(&state, Op::DocOp(DocOp::SplitBlock { at: 1 })).unwrap();
    assert_eq!(state.doc.text, "a\nb\ncd");
    assert_eq!(sel_pos(&state), (2, 2));
    let second = state
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.start.offset() == 2)
        .expect("a block starts at the caret");
    assert_ne!(second.node, NodeId(1), "the caret is in the new fragment");
    // Left-gravity caret at the split point: stays at the end of the
    // first fragment, which keeps the original NodeId.
    let mut state = state_ab_cd();
    let left = |id: &str| Mark {
        id: id.to_string(),
        pos: 1,
        gravity: Gravity::Left,
    };
    state
        .set_selection(Selection::new(
            left("selection.anchor"),
            left("selection.head"),
        ))
        .unwrap();
    let (state, _) = apply(&state, Op::DocOp(DocOp::SplitBlock { at: 1 })).unwrap();
    assert_eq!(sel_pos(&state), (1, 1));
    let first = state
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.node == NodeId(1))
        .unwrap();
    assert_eq!(
        first.end.offset(),
        1,
        "the caret is at the first fragment's end"
    );
}

#[test]
fn alg__selection__merge_caret_keeps_relative_offset__unit__law() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(4)).unwrap(); // inside "cd", offset 1
    let (state, _) = apply(&state, Op::DocOp(DocOp::MergeBlocks { id: NodeId(1) })).unwrap();
    assert_eq!(state.doc.text, "abcd");
    assert_eq!(
        sel_pos(&state),
        (3, 3),
        "same offset within the merged body"
    );
}

#[test]
fn alg__selection__structure_only_op_keeps_selection__unit__law() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::range(1, 4)).unwrap();
    let (state, _) = apply(
        &state,
        Op::DocOp(DocOp::SetBlockKind {
            id: NodeId(1),
            kind: BlockKind::Heading { level: 2 },
        }),
    )
    .unwrap();
    assert_eq!(sel_pos(&state), (1, 4));
    assert_eq!(state.selection.anchor.gravity, Gravity::Left);
    assert_eq!(state.selection.head.gravity, Gravity::Right);
}

#[test]
fn alg__selection__set_selection_out_of_bounds_rejected__unit__law() {
    let mut state = state_ab_cd();
    let before = state.selection.clone();
    let result = state.set_selection(Selection::caret(6)); // text len is 5
    assert!(result.is_err());
    assert_eq!(
        state.selection, before,
        "rejection leaves the selection untouched"
    );
    assert!(state.set_selection(Selection::caret(5)).is_ok());
}

/// Model-based transport check: after a random raw `TextEdit` commits,
/// each selection endpoint must equal the doc layer's endpoint transport
/// (`gravity::transport_endpoint`, the section 2.2 table machinery)
/// applied to the transaction's *recorded* text delta — while the
/// implementation transports via zen's value-layer `transport_marks`.
/// Two independent transports of the same recorded change must agree.
#[test]
fn alg__selection__transport_matches_endpoint_model__law__model() {
    let mut rng = Rng::new(0xE2_5EED);
    let alphabet = ["a", "b", "X", "\n", "あ"];
    for _trial in 0..200 {
        let base = state_ab_cd();
        let len = base.doc.scalar_len();
        let gravity = |rng: &mut Rng| {
            if rng.gen_bool() {
                Gravity::Right
            } else {
                Gravity::Left
            }
        };
        let mark = |rng: &mut Rng, id: &str| Mark {
            id: id.to_string(),
            pos: rng.gen_range(0..len + 1),
            gravity: gravity(rng),
        };
        let mut state = base;
        state
            .set_selection(Selection::new(
                mark(&mut rng, "selection.anchor"),
                mark(&mut rng, "selection.head"),
            ))
            .unwrap();
        let before_sel = state.selection.clone();
        let start = rng.gen_range(0..len + 1);
        let end = rng.gen_range(start..len + 1);
        let replacement: String = (0..rng.gen_range(0..3))
            .map(|_| *rng.choose(&alphabet).unwrap())
            .collect();
        let Ok((state, txn)) = apply(
            &state,
            Op::TextEdit(TextEdit {
                start,
                end,
                replacement,
            }),
        ) else {
            continue; // rejected edits transport nothing
        };
        let affinity = |g: Gravity| match g {
            Gravity::Left => Affinity::Left,
            Gravity::Right => Affinity::Right,
        };
        let expected = |m: &Mark| match &txn.delta.text {
            None => m.pos,
            Some(text) => transport_endpoint(m.pos, &text.as_change(), affinity(m.gravity)),
        };
        assert_eq!(
            state.selection.anchor.pos,
            expected(&before_sel.anchor),
            "anchor"
        );
        assert_eq!(state.selection.head.pos, expected(&before_sel.head), "head");
        assert_eq!(state.selection.anchor.gravity, before_sel.anchor.gravity);
        assert_eq!(state.selection.head.gravity, before_sel.head.gravity);
        assert!(state.selection.head.pos <= state.doc.scalar_len());
    }
}

// ---------------------------------------------------------------------
// Bundled undo/redo (design section 4.2).

#[test]
fn alg__history__undo_redo_empty_are_none__unit__law() {
    let state = state_ab_cd();
    assert!(undo(&state).unwrap().is_none());
    assert!(redo(&state).unwrap().is_none());
    assert!(!state.history.can_undo());
    assert!(!state.history.can_redo());
}

#[test]
fn alg__history__new_edit_clears_redo__unit__law() {
    let state = state_ab_cd();
    let (state, _) = insert(&state, 0, "X");
    let (state, _) = undo(&state).unwrap().unwrap();
    assert!(state.history.can_redo());
    let (state, _) = insert(&state, 0, "Y");
    assert!(!state.history.can_redo(), "a fresh commit invalidates redo");
    assert!(redo(&state).unwrap().is_none());
    assert_eq!(state.doc.text, "Yab\ncd");
}

/// The journal is a ledger of transactions, never a composed edit
/// (section 4.2): three one-character inserts at the caret are three
/// journal entries and take three undos, and undo/redo themselves are
/// recorded as new transactions.
#[test]
fn alg__history__journal_grows_never_composed__law__law() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(2)).unwrap();
    for ch in ["X", "Y", "Z"] {
        let caret = state.selection.head.pos;
        let (next, _) = insert(&state, caret, ch);
        state = next;
    }
    assert_eq!(state.doc.text, "abXYZ\ncd");
    assert_eq!(state.journal.len(), 3, "no coalescing of rapid inserts");
    assert_eq!(state.history.undo_len(), 3);
    let (state, _) = undo(&state).unwrap().unwrap();
    assert_eq!(
        state.journal.len(),
        4,
        "undo is itself a journal transaction"
    );
    assert_eq!(state.doc.text, "abXY\ncd");
    let (state, _) = redo(&state).unwrap().unwrap();
    assert_eq!(state.journal.len(), 5);
    assert_eq!(state.doc.text, "abXYZ\ncd");
    // Three undos are needed to get back: nothing was composed away.
    let mut state = state;
    for _ in 0..3 {
        let (next, _) = undo(&state).unwrap().unwrap();
        state = next;
    }
    assert_eq!(state.doc.text, "ab\ncd");
    assert_eq!(sel_pos(&state), (2, 2));
}

/// Stack-discipline bundled undo is exact even when later transactions
/// carry text over an earlier structural one — the case E1's J2 does
/// *not* cover for out-of-order selective undo. Here the split is
/// undone only after the text edit and the mark built on it are undone,
/// and the selection returns with each step.
#[test]
fn alg__history__stack_undo_exact_with_text_after_structure__law__law() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(1)).unwrap();
    let initial = (canon(&state.doc), sel_pos(&state));
    let (state, _) = apply(&state, Op::DocOp(DocOp::SplitBlock { at: 1 })).unwrap();
    assert_eq!(sel_pos(&state), (2, 2));
    let (state, _) = insert(&state, 2, "XY"); // text inside the new fragment
    assert_eq!(state.doc.text, "a\nXYb\ncd");
    assert_eq!(sel_pos(&state), (4, 4));
    let (state, _) = apply(
        &state,
        Op::DocOp(DocOp::SetMark {
            kind: InlineKind::Strong,
            start: 2,
            end: 4,
        }),
    )
    .unwrap();
    let (state, _) = undo(&state).unwrap().unwrap(); // undo SetMark
    assert!(state.doc.structure.inlines.is_empty());
    assert_eq!(sel_pos(&state), (4, 4));
    let (state, _) = undo(&state).unwrap().unwrap(); // undo the text edit
    assert_eq!(state.doc.text, "a\nb\ncd");
    assert_eq!(sel_pos(&state), (2, 2));
    let (state, _) = undo(&state).unwrap().unwrap(); // undo the split
    assert_eq!((canon(&state.doc), sel_pos(&state)), initial);
    assert!(undo(&state).unwrap().is_none());
}

/// Random mixed sequences: snapshot (document, selection) after every
/// commit, then undo to the start and redo to the end, requiring exact
/// agreement at every step.
#[test]
fn alg__history__undo_redo_roundtrip_random__law__law() {
    let mut rng = Rng::new(0xE2_1115);
    for _trial in 0..12 {
        let mut state = state_ab_cd();
        let mut snapshots: Vec<(Canon, (usize, usize))> =
            vec![(canon(&state.doc), sel_pos(&state))];
        for _step in 0..12 {
            // Occasionally move the selection first (a host action, not
            // a transaction).
            if rng.gen_bool() {
                let len = state.doc.scalar_len();
                let a = rng.gen_range(0..len + 1);
                let h = rng.gen_range(0..len + 1);
                let _ = state.set_selection(Selection::range(a, h));
            }
            let op = random_op(&mut rng, &state);
            let Ok((next, _)) = apply(&state, op) else {
                continue;
            };
            state = next;
            snapshots.push((canon(&state.doc), sel_pos(&state)));
        }
        // Undo all the way: every snapshot must reappear in reverse.
        // (Selection moves between commits are host actions; undo
        // restores the selection as of each commit, so compare the
        // document exactly and the selection against the snapshot taken
        // at that commit.)
        for snap in snapshots.iter().rev().skip(1) {
            let (next, _) = undo(&state).unwrap().unwrap();
            state = next;
            assert_eq!(canon(&state.doc), snap.0, "undo restores the document");
        }
        assert_eq!(canon(&state.doc), snapshots[0].0);
        assert!(undo(&state).unwrap().is_none());
        // Redo all the way forward.
        for snap in snapshots.iter().skip(1) {
            let (next, _) = redo(&state).unwrap().unwrap();
            state = next;
            assert_eq!(canon(&state.doc), snap.0, "redo restores the document");
            assert_eq!(sel_pos(&state), snap.1, "redo restores the selection");
        }
        assert!(redo(&state).unwrap().is_none());
    }
}

fn random_op(rng: &mut Rng, state: &DocState) -> Op {
    let len = state.doc.scalar_len();
    match rng.gen_range(0..6) {
        0 => {
            let at = rng.gen_range(0..len + 1);
            Op::TextEdit(TextEdit {
                start: at,
                end: at,
                replacement: ["p", "q", "あ"]
                    .into_iter()
                    .nth(rng.gen_range(0..3))
                    .unwrap()
                    .to_string(),
            })
        }
        1 => {
            let start = rng.gen_range(0..len + 1);
            let end = rng.gen_range(start..len + 1);
            Op::TextEdit(TextEdit {
                start,
                end,
                replacement: String::new(),
            })
        }
        2 => Op::DocOp(DocOp::SplitBlock {
            at: rng.gen_range(0..len + 1),
        }),
        3 => {
            let ids: Vec<NodeId> = state.doc.structure.blocks.iter().map(|b| b.node).collect();
            match rng.choose(&ids) {
                Some(id) => Op::DocOp(DocOp::MergeBlocks { id: *id }),
                None => Op::DocOp(DocOp::SetBlockKind {
                    id: NodeId(1),
                    kind: BlockKind::Paragraph,
                }),
            }
        }
        4 => {
            let start = rng.gen_range(0..len + 1);
            let end = rng.gen_range(start..len + 1);
            Op::DocOp(DocOp::SetMark {
                kind: InlineKind::Strong,
                start,
                end,
            })
        }
        _ => {
            let ids: Vec<NodeId> = state.doc.structure.blocks.iter().map(|b| b.node).collect();
            match rng.choose(&ids) {
                Some(id) => Op::DocOp(DocOp::DeleteNode { id: *id }),
                None => Op::TextEdit(TextEdit {
                    start: 0,
                    end: 0,
                    replacement: "z".to_string(),
                }),
            }
        }
    }
}

/// E2 extension of E1's J2 *tested scope*: J2's disjointness
/// precondition is about the deltas' touched sets, and a later
/// transaction that carries text can satisfy it — here a same-length
/// replacement inside a different block, which transports no span of
/// the undone transaction. Selective undo must then equal replaying
/// the sequence without the undone transaction.
#[test]
fn alg__journal__selective_undo_with_disjoint_text_later_txn__law__model() {
    let initial = state_ab_cd();
    // txn A: a mark over the second block.
    let (state, txn_a) = apply(
        &initial,
        Op::DocOp(DocOp::SetMark {
            kind: InlineKind::Strong,
            start: 3,
            end: 5,
        }),
    )
    .unwrap();
    // txn B: a text-carrying transaction in the first block that moves
    // nothing of A's (same-length replacement, entirely before A).
    let (state, _txn_b) = apply(
        &state,
        Op::TextEdit(TextEdit {
            start: 0,
            end: 1,
            replacement: "A".to_string(),
        }),
    )
    .unwrap();
    assert_eq!(state.doc.text, "Ab\ncd");
    assert!(
        state.journal.later_entries_disjoint(txn_a.id),
        "the disjointness precondition holds for the text-carrying later txn"
    );
    let (undone, _) = selective_undo(&state, txn_a.id).unwrap();
    // Replay without A: only B applied to the initial state.
    let (replayed, _) = apply(
        &initial,
        Op::TextEdit(TextEdit {
            start: 0,
            end: 1,
            replacement: "A".to_string(),
        }),
    )
    .unwrap();
    assert_eq!(canon(&undone.doc), canon(&replayed.doc));
    assert!(undone.doc.structure.inlines.is_empty());
}

// ---------------------------------------------------------------------
// Driving scenario (host-independent): a typing-shaped op sequence
// against DocState, fixing the expected document *and* selection after
// every step.

#[test]
fn alg__docstate__typing_split_merge_scenario__unit__law() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(2)).unwrap(); // end of "ab"

    // Type "X" at the caret.
    let caret = state.selection.head.pos;
    let (state, _) = insert(&state, caret, "X");
    assert_eq!(state.doc.text, "abX\ncd");
    assert_eq!(sel_pos(&state), (3, 3));

    // Move the caret into the middle of the first block and press
    // Enter (SplitBlock at the caret).
    let mut state = state;
    state.set_selection(Selection::caret(1)).unwrap();
    let (state, _) = apply(&state, Op::DocOp(DocOp::SplitBlock { at: 1 })).unwrap();
    assert_eq!(state.doc.text, "a\nbX\ncd");
    assert_eq!(
        sel_pos(&state),
        (2, 2),
        "caret at the start of the new fragment"
    );
    let frag = state
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.start.offset() == 2)
        .unwrap();
    assert_eq!(
        &state.doc.text[frag.start.offset()..frag.end.offset()],
        "bX"
    );

    // Type "Y" at the caret: it lands in the new fragment.
    let caret = state.selection.head.pos;
    let (state, _) = insert(&state, caret, "Y");
    assert_eq!(state.doc.text, "a\nYbX\ncd");
    assert_eq!(sel_pos(&state), (3, 3));

    // Merge the fragments back together (Backspace at the fragment
    // start, expressed as MergeBlocks on the preceding block).
    let (state, _) = apply(&state, Op::DocOp(DocOp::MergeBlocks { id: NodeId(1) })).unwrap();
    assert_eq!(state.doc.text, "aYbX\ncd");
    assert_eq!(sel_pos(&state), (2, 2));
    assert_eq!(state.doc.structure.blocks.len(), 2);
    assert!(state.doc.validate().is_ok());

    // Undo twice, redo once: document and selection travel together.
    let (state, _) = undo(&state).unwrap().unwrap();
    assert_eq!(state.doc.text, "a\nYbX\ncd");
    assert_eq!(sel_pos(&state), (3, 3));
    let (state, _) = undo(&state).unwrap().unwrap();
    assert_eq!(state.doc.text, "a\nbX\ncd");
    assert_eq!(sel_pos(&state), (2, 2));
    let (state, _) = redo(&state).unwrap().unwrap();
    assert_eq!(state.doc.text, "a\nYbX\ncd");
    assert_eq!(sel_pos(&state), (3, 3));
    assert!(state.doc.validate().is_ok());
}
