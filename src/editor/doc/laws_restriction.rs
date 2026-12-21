//! Lane NARROW law suite: the editing restriction (Emacs narrowing
//! adapted as an edit scope — emacs-ideas-for-emerald.md section 7).
//!
//! Only *desirable* properties are pinned here (Shuji's spec rule,
//! 2026-12-21: pin the properties we want, never incidental current
//! behaviour). Each law carries its one-line rationale. The pinned
//! properties:
//!
//! - In-range edits commit as usual and the restriction's endpoints
//!   are transported as marks, so the range stays attached to its
//!   text. *Why: a boundary that blocks legitimate work, or drifts
//!   off the text it was granted over, is useless as a proposal
//!   scope.*
//! - An edit touching outside the range is rejected with the typed
//!   `OutsideRestriction` error and the state is entirely unchanged.
//!   *Why: the guarantee must be structural and atomic — a partially
//!   applied out-of-range edit is exactly the failure the restriction
//!   exists to prevent.*
//! - Clearing requires the restriction's label; a wrong label fails
//!   and the restriction stays in force. *Why: a boundary its subject
//!   can silently drop is not a boundary (Emacs 29's labelled
//!   `without-restriction` rule).*
//! - Export serializes the whole document regardless of the active
//!   restriction. *Why: the restriction bounds editing, not the
//!   document; Emacs likewise saves the whole buffer under
//!   narrowing, and a host must never lose text by exporting a
//!   restricted state.*
//! - Adversarial edits — crossing either endpoint, engulfing the
//!   range, deleting the terminator just outside it — never change
//!   text outside the range. *Why: the proposal guarantee must hold
//!   against boundary-shaped edits, not only honest interior ones.*
//! - The endpoints stay attached to their text across undo/redo.
//!   *Why: a boundary that drifts when the host undoes an in-range
//!   edit would silently retarget the grant.*

use super::apply::{apply, DocError, DocOp, DocState, Op, TextEdit};
use super::history::{redo, undo};
use super::markdown::to_markdown;
use super::node_id::NodeId;
use super::restriction::Restriction;
use super::value::{block, Doc, Meta, Structure};
use super::vocab::{BlockKind, InlineKind};
use crate::editor::test_support::Rng;

/// "ab\ncd\nef": blocks 1 = [0,2], 2 = [3,5], 3 = [6,8].
fn state_ab_cd_ef() -> DocState {
    DocState::new(Doc::new(
        "ab\ncd\nef".to_string(),
        Structure {
            blocks: vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Paragraph, 3, 5),
                block(3, BlockKind::Paragraph, 6, 8),
            ],
            inlines: vec![],
        },
        Meta::default(),
    ))
}

/// A single block "abcdefgh" = [0, 8].
fn state_abcdefgh() -> DocState {
    DocState::new(Doc::new(
        "abcdefgh".to_string(),
        Structure {
            blocks: vec![block(1, BlockKind::Paragraph, 0, 8)],
            inlines: vec![],
        },
        Meta::default(),
    ))
}

/// The state above with the restriction [3, 5] (block 2, "cd")
/// labelled "agent" active.
fn restricted_ab_cd_ef() -> DocState {
    let mut state = state_ab_cd_ef();
    state
        .set_restriction(Restriction::new(3, 5, "agent"))
        .unwrap();
    state
}

fn insert(state: &DocState, at: usize, text: &str) -> Result<DocState, DocError> {
    apply(
        state,
        Op::TextEdit(TextEdit {
            start: at,
            end: at,
            replacement: text.to_string(),
        }),
    )
    .map(|(state, _)| state)
}

fn replace(state: &DocState, start: usize, end: usize, text: &str) -> Result<DocState, DocError> {
    apply(
        state,
        Op::TextEdit(TextEdit {
            start,
            end,
            replacement: text.to_string(),
        }),
    )
    .map(|(state, _)| state)
}

#[test]
fn alg__restriction__inside_edit_commits_and_endpoints_transport__unit__law() {
    // Why: a restriction that blocks legitimate in-range work, or
    // loses track of the text it covers, is useless as a proposal
    // scope — in-range commits must be ordinary commits and the
    // endpoints must ride them as marks.
    let state = restricted_ab_cd_ef();

    // Interior insertion: commits, end endpoint rides the delta.
    let state = insert(&state, 4, "X").unwrap();
    assert_eq!(state.doc.text, "ab\ncXd\nef");
    assert_eq!(state.restriction.as_ref().unwrap().span(), (3, 6));

    // Insertion exactly at the start endpoint is absorbed into the
    // range (start gravity left), as with a range selection.
    let state = insert(&state, 3, "Y").unwrap();
    assert_eq!(state.doc.text, "ab\nYcXd\nef");
    assert_eq!(state.restriction.as_ref().unwrap().span(), (3, 7));

    // Insertion exactly at the end endpoint is absorbed too (end
    // gravity right).
    let state = insert(&state, 7, "Z").unwrap();
    assert_eq!(state.doc.text, "ab\nYcXdZ\nef");
    let restriction = state.restriction.as_ref().unwrap();
    assert_eq!(restriction.span(), (3, 8));
    assert_eq!(restriction.label, "agent");
    // The transported range still covers exactly the granted text,
    // now grown by the absorbed boundary insertions.
    let (lo, hi) = restriction.span();
    let covered: String = state.doc.text.chars().skip(lo).take(hi - lo).collect();
    assert_eq!(covered, "YcXdZ");

    // A structure-only op on a block inside the range commits and
    // leaves the endpoints untouched.
    let (state, _) = apply(
        &state,
        Op::DocOp(DocOp::SetBlockKind {
            id: NodeId(2),
            kind: BlockKind::Heading { level: 2 },
        }),
    )
    .unwrap();
    assert_eq!(state.restriction.as_ref().unwrap().span(), (3, 8));
}

#[test]
fn alg__restriction__outside_edit_rejected_atomically__unit__law() {
    // Why: rejection must be total — a typed error and a state that
    // is entirely unchanged — or the "guarantee" is a hint the
    // caller can partially bypass.
    let state = restricted_ab_cd_ef();
    let outside_ops: Vec<Op> = vec![
        // Typing in block 1, before the range.
        Op::TextEdit(TextEdit {
            start: 0,
            end: 0,
            replacement: "x".to_string(),
        }),
        // A replacement that starts inside and crosses the end.
        Op::TextEdit(TextEdit {
            start: 4,
            end: 7,
            replacement: "x".to_string(),
        }),
        // A mark entirely in block 3, after the range.
        Op::DocOp(DocOp::SetMark {
            kind: InlineKind::Strong,
            start: 6,
            end: 8,
        }),
        // Splitting a block before the range.
        Op::DocOp(DocOp::SplitBlock { at: 1 }),
        // Deleting a block after the range.
        Op::DocOp(DocOp::DeleteNode { id: NodeId(3) }),
        // Restyling a block before the range.
        Op::DocOp(DocOp::SetBlockKind {
            id: NodeId(1),
            kind: BlockKind::Heading { level: 1 },
        }),
    ];
    for op in outside_ops {
        let result = apply(&state, op);
        assert!(
            matches!(result, Err(DocError::OutsideRestriction { .. })),
            "expected OutsideRestriction, got {result:?}"
        );
        // Nothing was recorded and nothing moved.
        assert_eq!(state.doc.text, "ab\ncd\nef");
        assert_eq!(state.journal.len(), 0);
        assert_eq!(state.restriction.as_ref().unwrap().span(), (3, 5));
    }
    // The restriction itself is unharmed: an in-range edit still
    // commits afterwards.
    let state = insert(&state, 4, "q").unwrap();
    assert_eq!(state.doc.text, "ab\ncqd\nef");
}

#[test]
fn alg__restriction__clear_requires_matching_label__unit__law() {
    // Why: the label is what makes the boundary hold against its own
    // subject — a proposal acting under label "agent" must not be
    // able to lift the restriction by guessing, and a failed clear
    // must never silently drop it.
    let mut state = restricted_ab_cd_ef();

    // Setting validates the range against the current text.
    let mut fresh = state_ab_cd_ef();
    assert!(matches!(
        fresh.set_restriction(Restriction::new(5, 3, "agent")),
        Err(DocError::InvalidRange { .. })
    ));
    assert!(matches!(
        fresh.set_restriction(Restriction::new(0, 99, "agent")),
        Err(DocError::InvalidRange { .. })
    ));
    assert!(fresh.restriction.is_none());

    // A wrong label cannot clear, and the restriction stays in
    // force (an outside edit is still rejected afterwards).
    assert_eq!(
        state.clear_restriction("other"),
        Err(DocError::RestrictionLabelMismatch)
    );
    assert!(state.restriction.is_some());
    assert!(matches!(
        insert(&state, 0, "x"),
        Err(DocError::OutsideRestriction { .. })
    ));

    // The matching label clears; the previously rejected edit now
    // commits.
    state.clear_restriction("agent").unwrap();
    assert!(state.restriction.is_none());
    let state = insert(&state, 0, "x").unwrap();
    assert_eq!(state.doc.text, "xab\ncd\nef");

    // Clearing with no restriction active is an error, not a no-op
    // success: the caller learns its picture of the state is wrong.
    let mut state = state_ab_cd_ef();
    assert!(matches!(
        state.clear_restriction("agent"),
        Err(DocError::NotApplicable(_))
    ));
}

#[test]
fn alg__restriction__export_ignores_restriction__unit__law() {
    // Why: the restriction bounds *editing*, not the document. The
    // host's serialization of a restricted state must be the whole
    // document — losing the outside text on export would make the
    // safety boundary a data-loss hazard (Emacs saves the whole
    // buffer under narrowing).
    let unrestricted = state_ab_cd_ef();
    let restricted = restricted_ab_cd_ef();
    assert_eq!(to_markdown(&restricted.doc), to_markdown(&unrestricted.doc));
    let exported = to_markdown(&restricted.doc);
    for outside_text in ["ab", "ef"] {
        assert!(
            exported.contains(outside_text),
            "export lost out-of-range text {outside_text:?}: {exported:?}"
        );
    }
}

#[test]
fn alg__restriction__adversarial_edits_never_touch_outside_text__unit__law() {
    // Why: the proposal guarantee is only worth having if it holds
    // against boundary-shaped edits — crossing an endpoint, engulfing
    // the range, or eating the terminator that sits just outside it.
    let state = restricted_ab_cd_ef();
    let adversarial: Vec<Op> = vec![
        // Crosses the start endpoint (deletes into the terminator
        // before the range).
        Op::TextEdit(TextEdit {
            start: 2,
            end: 4,
            replacement: String::new(),
        }),
        // Crosses the end endpoint.
        Op::TextEdit(TextEdit {
            start: 4,
            end: 6,
            replacement: String::new(),
        }),
        // Engulfs the whole range from outside.
        Op::TextEdit(TextEdit {
            start: 0,
            end: 8,
            replacement: "all".to_string(),
        }),
        // Exactly the range plus the terminator after it: the
        // terminator is text outside the range and must survive.
        Op::TextEdit(TextEdit {
            start: 3,
            end: 6,
            replacement: String::new(),
        }),
        // Insertions one position outside either endpoint.
        Op::TextEdit(TextEdit {
            start: 2,
            end: 2,
            replacement: "x".to_string(),
        }),
        Op::TextEdit(TextEdit {
            start: 6,
            end: 6,
            replacement: "x".to_string(),
        }),
        // Merging block 1 into the range, or the range into block 3,
        // rewrites structure (and a terminator) outside the range.
        Op::DocOp(DocOp::MergeBlocks { id: NodeId(1) }),
        Op::DocOp(DocOp::MergeBlocks { id: NodeId(2) }),
        // Deleting the restricted block itself also deletes its
        // following terminator — text outside the range.
        Op::DocOp(DocOp::DeleteNode { id: NodeId(2) }),
        // A mark that starts inside and crosses the end endpoint.
        Op::DocOp(DocOp::SetMark {
            kind: InlineKind::Strong,
            start: 3,
            end: 6,
        }),
        // Inserting a node after a block outside the range.
        Op::DocOp(DocOp::InsertNode {
            after: Some(NodeId(1)),
            kind: BlockKind::Paragraph,
            text: "zz".to_string(),
        }),
    ];
    for op in adversarial {
        let result = apply(&state, op);
        assert!(
            matches!(result, Err(DocError::OutsideRestriction { .. })),
            "expected OutsideRestriction, got {result:?}"
        );
        assert_eq!(state.doc.text, "ab\ncd\nef");
        assert_eq!(state.journal.len(), 0);
    }

    // Property form, fixed seed: for random text edits over one
    // block under restriction [2, 6], every committed edit leaves
    // the text before the range and after the range byte-identical,
    // and every rejected edit is the typed restriction error.
    let mut rng = Rng::new(0x5eed_2026_1221);
    let mut state = state_abcdefgh();
    state
        .set_restriction(Restriction::new(2, 6, "agent"))
        .unwrap();
    for _ in 0..200 {
        let a = rng.gen_range(0..9);
        let b = rng.gen_range(0..9);
        let (start, end) = (a.min(b), a.max(b));
        let replacement = ["", "x", "YZ", "\n"][rng.gen_range(0..4)].to_string();
        match replace(&state, start, end, &replacement) {
            Ok(next) => {
                let text = &next.doc.text;
                assert!(text.starts_with("ab"), "prefix changed: {text:?}");
                assert!(text.ends_with("gh"), "suffix changed: {text:?}");
                state = next;
            }
            Err(error) => {
                assert!(
                    matches!(error, DocError::OutsideRestriction { .. }),
                    "unexpected error: {error:?}"
                );
            }
        }
    }
}

#[test]
fn alg__restriction__endpoints_track_text_across_undo_redo__unit__law() {
    // Why: undo/redo are host operations over the same ledger; if
    // the restriction did not ride them, undoing an in-range edit
    // would leave the endpoints pointing at different text and the
    // grant would silently retarget.
    let state = restricted_ab_cd_ef();
    let state = insert(&state, 4, "XY").unwrap();
    assert_eq!(state.doc.text, "ab\ncXYd\nef");
    assert_eq!(state.restriction.as_ref().unwrap().span(), (3, 7));

    let (state, _) = undo(&state).unwrap().unwrap();
    assert_eq!(state.doc.text, "ab\ncd\nef");
    assert_eq!(state.restriction.as_ref().unwrap().span(), (3, 5));

    let (state, _) = redo(&state).unwrap().unwrap();
    assert_eq!(state.doc.text, "ab\ncXYd\nef");
    let restriction = state.restriction.as_ref().unwrap();
    assert_eq!(restriction.span(), (3, 7));
    assert_eq!(restriction.label, "agent");
}
