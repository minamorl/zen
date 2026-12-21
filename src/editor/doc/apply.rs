//! The DocOp compiler and the single commit entry point (design
//! section 4.1, Phase 1).
//!
//! The document layer has exactly one entry point:
//!
//! ```text
//! apply(state, Op) -> Result<(DocState', Transaction), DocError>
//! Op = TextEdit | DocOp
//! ```
//!
//! It takes *values only*. There is no entry point that accepts a
//! procedure (`editor.update(fn)`-style mutation access does not exist):
//! an operation the vocabulary cannot express is a vocabulary gap to be
//! added as a new `DocOp`, never a mutation back-door.
//!
//! Commits are plan-then-commit: the operation is compiled and executed
//! against a clone of the state, and the new state is returned only when
//! compilation, repair, normalization and validation all succeed. On any
//! error the input state is untouched (the function does not consume it).
//!
//! - A `DocOp` compiles to `(Edit, StructureDelta)`: a text replacement
//!   plus structural changes, committed as a *single* Transaction.
//! - A raw `TextEdit` is transported under the gravity table and then
//!   repaired (section 2.3) and normalized (section 4.3); the repair and
//!   normalization outcomes are part of the same Transaction.
//! - Every committed Transaction is recorded in the structure journal
//!   (section 4.2) with its delta, its inverse and its tombstones; the
//!   returned `Transaction` carries the same delta. The delta is derived
//!   by diffing the before/after documents, so the journal cannot
//!   disagree with the commit it describes.
//!
//! NodeId inheritance (P0-11, section 1.1) is fixed by the compiler:
//! splitting a block keeps the original NodeId on the first fragment and
//! allocates a fresh one for the second; merging keeps the preceding
//! block's NodeId and tombstones the following one.

use super::coord::{scalar_len, ScalarPos};
use super::delta::{apply_delta, diff_docs, splice_text, StructureDelta};
use super::gravity;
use super::history::{DocHistory, HistoryEntry};
use super::journal::{JournalTxnId, StructureJournal};
use super::node_id::{NodeId, NodeIdAllocator};
use super::normalize::normalize_structure;
use super::repair::{repair, RepairError};
use super::restriction::Restriction;
use super::selection::Selection;
use super::span::{BlockSpan, InlineSpan, ScalarChange};
use super::value::{Doc, InvariantViolation, Meta, Structure};
use super::vocab::{BlockKind, InlineKind};

/// A raw plain-text edit, in scalar coordinates: replace `[start, end)`
/// with `replacement`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
}

/// An attribute patch for [`DocOp::SetAttrs`]: the typed, per-kind
/// attribute surface of vocabulary v1.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AttrPatch {
    HeadingLevel(u8),
    List { ordered: bool, start: Option<u64> },
    ListItemLevel(u8),
    CodeLang(Option<String>),
}

/// A structural operation. The Phase 1 subset of section 4.1.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocOp {
    /// Split the leaf block containing scalar position `at` into two
    /// blocks of the same kind at that position.
    SplitBlock { at: usize },
    /// Merge the named block with its following sibling; the named
    /// (preceding) block's kind and NodeId survive.
    MergeBlocks { id: NodeId },
    /// Change a block's kind (including the kind's carried attributes).
    SetBlockKind { id: NodeId, kind: BlockKind },
    /// Patch a block's attributes without changing its kind family.
    SetAttrs { id: NodeId, attrs: AttrPatch },
    /// Insert a new non-container block. `after: None` inserts at the
    /// start of the top-level sequence; `Some(id)` inserts as the
    /// following sibling of that block, in its sequence.
    InsertNode {
        after: Option<NodeId>,
        kind: BlockKind,
        text: String,
    },
    /// Delete a block (and, for a container, its whole subtree).
    DeleteNode { id: NodeId },
    /// Add an inline span of `kind` over `[start, end)`.
    SetMark {
        kind: InlineKind,
        start: usize,
        end: usize,
    },
    /// Remove the parts of inline spans of `kind`'s kind-family that
    /// overlap `[start, end)`.
    ClearMark {
        kind: InlineKind,
        start: usize,
        end: usize,
    },
}

/// The single operation type of the commit entry point.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Op {
    TextEdit(TextEdit),
    DocOp(DocOp),
}

/// Why an operation was rejected. Rejection is total: the state is
/// unchanged whenever `apply` returns `Err`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocError {
    UnknownNode(NodeId),
    /// A scalar range outside the text, or not a valid operation range.
    InvalidRange {
        start: usize,
        end: usize,
    },
    /// The operation does not apply to this node (wrong kind family, a
    /// container where a leaf is required, a split outside a block body…).
    NotApplicable(&'static str),
    /// The compiled result violates a document invariant.
    Invariant(InvariantViolation),
    /// Transport produced a structure none of the repair rules restores
    /// (the section 6.3 stop condition, surfaced as a value).
    Unrepairable(InvariantViolation),
    /// A journal inverse could not be applied (structural undo).
    Delta(super::delta::DeltaError),
    /// The operation's footprint reaches outside the state's active
    /// restriction (see [`super::restriction`]); the carried range is
    /// the offending footprint. Rejection is total.
    OutsideRestriction {
        start: usize,
        end: usize,
    },
    /// A restriction clear was attempted with a label that does not
    /// match the active restriction's label; the restriction stays
    /// in force.
    RestrictionLabelMismatch,
}

impl From<RepairError> for DocError {
    fn from(e: RepairError) -> Self {
        match e {
            RepairError::Unrepairable(v) => DocError::Unrepairable(v),
        }
    }
}

/// One committed transaction: its journal id and its structural delta
/// (whose inverse is in the journal).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transaction {
    pub id: JournalTxnId,
    pub delta: StructureDelta,
}

/// The document state the entry point operates on: the document value,
/// its NodeId allocator, the structure journal, the selection (state,
/// not document content — design section 2.1; see [`super::selection`])
/// and the undo/redo wiring (see [`super::history`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocState {
    pub doc: Doc,
    pub allocator: NodeIdAllocator,
    pub journal: StructureJournal,
    pub selection: Selection,
    pub history: DocHistory,
    /// The active editing restriction, if any (state, not document
    /// content — see [`super::restriction`]). While set, [`apply`]
    /// rejects every operation whose footprint reaches outside it.
    pub restriction: Option<Restriction>,
}

impl DocState {
    /// A state over an existing (valid) document; the allocator continues
    /// after the highest NodeId present. The selection starts as a caret
    /// at position 0 and the history is empty.
    pub fn new(doc: Doc) -> Self {
        let highest = doc
            .structure
            .blocks
            .iter()
            .map(|b| b.node.0)
            .max()
            .unwrap_or(0);
        Self {
            doc,
            allocator: NodeIdAllocator::after(highest),
            journal: StructureJournal::new(),
            selection: Selection::caret(0),
            history: DocHistory::new(),
            restriction: None,
        }
    }

    /// An empty document state.
    pub fn empty() -> Self {
        Self::new(Doc::new(
            String::new(),
            Structure::default(),
            Meta::default(),
        ))
    }

    /// Replaces the selection (a host action, not a transaction: it is
    /// not journalled and does not touch the undo/redo stacks). Both
    /// endpoints must lie within the current text.
    pub fn set_selection(&mut self, selection: Selection) -> Result<(), DocError> {
        let len = self.doc.scalar_len();
        for mark in [&selection.anchor, &selection.head] {
            if mark.pos > len {
                return Err(DocError::InvalidRange {
                    start: mark.pos,
                    end: mark.pos,
                });
            }
        }
        self.selection = selection;
        Ok(())
    }

    /// Sets (or replaces) the editing restriction (a host action,
    /// not a transaction: it is not journalled and does not touch
    /// the undo/redo stacks — the same standing as
    /// [`DocState::set_selection`]). Both endpoints must lie within
    /// the current text, start before end.
    pub fn set_restriction(&mut self, restriction: Restriction) -> Result<(), DocError> {
        let len = self.doc.scalar_len();
        let (start, end) = restriction.span();
        if start > end || end > len {
            return Err(DocError::InvalidRange { start, end });
        }
        self.restriction = Some(restriction);
        Ok(())
    }

    /// Clears the editing restriction. The caller must present the
    /// restriction's label (Emacs 29's labelled `without-restriction`
    /// rule): a mismatched label is rejected with
    /// [`DocError::RestrictionLabelMismatch`] and the restriction
    /// stays in force, as does clearing when none is set.
    pub fn clear_restriction(&mut self, label: &str) -> Result<(), DocError> {
        match &self.restriction {
            None => Err(DocError::NotApplicable("no restriction is set")),
            Some(restriction) if restriction.label != label => {
                Err(DocError::RestrictionLabelMismatch)
            }
            Some(_) => {
                self.restriction = None;
                Ok(())
            }
        }
    }
}

/// The single commit entry point (design section 4.1). Plan-then-commit:
/// on `Err` the input state is untouched.
pub fn apply(state: &DocState, op: Op) -> Result<(DocState, Transaction), DocError> {
    // Restriction check (lane NARROW): the single gate, here at the
    // single entry point — never scattered into the individual
    // operations. The operation's footprint is computed against the
    // pre-commit document; a footprint reaching outside the active
    // restriction is rejected before anything is planned, so the
    // state is untouched.
    if let Some(restriction) = &state.restriction {
        let (start, end) = op_footprint(state, &op)?;
        if !restriction.contains(start, end) {
            return Err(DocError::OutsideRestriction { start, end });
        }
    }
    let mut planned = state.clone();
    let before = planned.doc.clone();
    match &op {
        Op::TextEdit(edit) => apply_text_edit(&mut planned, edit)?,
        Op::DocOp(doc_op) => compile_doc_op(&mut planned, doc_op)?,
    }
    // Every commit passes normalization inside the planner (section 4.3).
    let (structure, _) = normalize_structure(&planned.doc.structure);
    planned.doc.structure = structure;
    planned.doc.validate().map_err(DocError::Invariant)?;
    let delta = diff_docs(&before, &planned.doc);
    // Lane E2: the selection is transported through the transaction's
    // recorded text delta (structure-only transactions leave it alone),
    // and the commit is recorded as one bundled undoable step.
    let selection_before = state.selection.clone();
    planned.selection = match &delta.text {
        Some(text) => selection_before.transported(text),
        None => selection_before.clone(),
    };
    // Lane NARROW: the restriction's endpoints ride the same recorded
    // text delta, so the range stays attached to its text.
    planned.restriction = super::restriction::transport_opt(&state.restriction, &delta.text);
    let id = planned.journal.record(delta.clone());
    planned.history.record_commit(HistoryEntry {
        txn: id,
        selection_before,
        selection_after: planned.selection.clone(),
    });
    Ok((planned, Transaction { id, delta }))
}

/// Structural selective undo (section 4.2): applies the inverse delta of
/// transaction `txn` to the current state and commits the result as a
/// new transaction. Laws J1–J3 (see `journal`) are fixed in
/// `laws_phase1`. Note the precondition the laws state: exact selective
/// undo of a non-final transaction is guaranteed when all later
/// transactions are structurally disjoint from it (see
/// `StructureJournal::later_entries_disjoint`); this function applies the
/// inverse regardless and reports a `Delta` error when the recorded
/// spans no longer exist.
pub fn selective_undo(
    state: &DocState,
    txn: JournalTxnId,
) -> Result<(DocState, Transaction), DocError> {
    let entry = state
        .journal
        .get(txn)
        .ok_or(DocError::NotApplicable("unknown transaction"))?;
    let before = state.doc.clone();
    let undone = apply_delta(&before, &entry.inverse).map_err(DocError::Delta)?;
    let mut planned = state.clone();
    planned.doc = undone;
    let delta = diff_docs(&before, &planned.doc);
    planned.restriction = super::restriction::transport_opt(&state.restriction, &delta.text);
    let id = planned.journal.record(delta.clone());
    Ok((planned, Transaction { id, delta }))
}

// ---------------------------------------------------------------------
// Restriction footprints (lane NARROW).
//
// The footprint of an operation is the scalar range it reads-and-
// writes, computed against the pre-commit document with the *same*
// helpers the compilers use, so the check cannot drift from the
// operation's real reach: a raw text edit's own range; for a DocOp,
// the span of every block it names (a split or merge rewrites the
// whole block span it acts on), the text range a deletion removes
// (including the terminator it eats), and for an insertion both the
// anchor block and the range the inserted text lands in.

fn op_footprint(state: &DocState, op: &Op) -> Result<(usize, usize), DocError> {
    match op {
        Op::TextEdit(edit) => Ok((edit.start, edit.end)),
        Op::DocOp(doc_op) => doc_op_footprint(state, doc_op),
    }
}

fn doc_op_footprint(state: &DocState, op: &DocOp) -> Result<(usize, usize), DocError> {
    let doc = &state.doc;
    match op {
        DocOp::SplitBlock { at } => Ok(match split_target(doc, *at) {
            Some(target) => (target.start.offset(), target.end.offset()),
            None => (*at, *at),
        }),
        DocOp::MergeBlocks { id } => {
            let (first, second) = merge_pair(doc, *id)?;
            Ok(match second {
                Some(second) => (first.start.offset(), second.end.offset()),
                None => (first.start.offset(), first.end.offset()),
            })
        }
        DocOp::SetBlockKind { id, .. } | DocOp::SetAttrs { id, .. } => {
            let block = find_block(doc, *id)?;
            Ok((block.start.offset(), block.end.offset()))
        }
        DocOp::InsertNode { after, text, .. } => {
            let (insert_pos, needs_leading_term, span_start, needs_trailing_term) =
                insert_layout(doc, *after)?;
            let body_len = scalar_len(text);
            let new_span_start = if needs_leading_term {
                span_start + 1
            } else {
                span_start
            };
            let text_lo = if needs_leading_term {
                insert_pos
            } else {
                new_span_start
            };
            let text_hi = new_span_start + body_len + usize::from(needs_trailing_term);
            let (mut lo, mut hi) = (text_lo, text_hi);
            if let Some(anchor_id) = after {
                let anchor = find_block(doc, *anchor_id)?;
                lo = lo.min(anchor.start.offset());
                hi = hi.max(anchor.end.offset());
            }
            Ok((lo, hi))
        }
        DocOp::DeleteNode { id } => delete_range(doc, *id),
        DocOp::SetMark { start, end, .. } | DocOp::ClearMark { start, end, .. } => {
            Ok((*start, *end))
        }
    }
}

/// The leaf block a split at `at` would act on (shared by the
/// compiler and the restriction footprint).
fn split_target(doc: &Doc, at: usize) -> Option<BlockSpan> {
    doc.structure
        .blocks
        .iter()
        .find(|b| {
            !b.kind.is_container()
                && !b.kind.is_zero_width()
                && b.start.offset() < at
                && at < b.end.offset()
        })
        .cloned()
}

/// The block a merge names and its following sibling, if any
/// (shared by the compiler and the restriction footprint).
fn merge_pair(doc: &Doc, id: NodeId) -> Result<(BlockSpan, Option<BlockSpan>), DocError> {
    let first = find_block(doc, id)?.clone();
    let seq = sequence_of(doc, id);
    let idx = seq.iter().position(|n| *n == id).expect("in its sequence");
    let second = match seq.get(idx + 1) {
        Some(next_id) => Some(find_block(doc, *next_id)?.clone()),
        None => None,
    };
    Ok((first, second))
}

/// The text range deleting `id` removes: the block's own range plus
/// one terminator — its following terminator when it is not last,
/// the preceding one when it is last-but-not-first, nothing extra
/// when it is alone (shared by the compiler and the restriction
/// footprint).
fn delete_range(doc: &Doc, id: NodeId) -> Result<(usize, usize), DocError> {
    let target = find_block(doc, id)?;
    let seq = sequence_of(doc, id);
    let idx = seq.iter().position(|n| *n == id).expect("in its sequence");
    Ok(if seq.len() == 1 {
        (target.start.offset(), target.end.offset())
    } else if idx + 1 < seq.len() {
        (target.start.offset(), target.end.offset() + 1)
    } else {
        (target.start.offset().saturating_sub(1), target.end.offset())
    })
}

/// Where an insertion lands: the insertion position, whether a
/// leading terminator must precede the new block, the new block's
/// span start before that adjustment, and whether a trailing
/// terminator must follow it (shared by the compiler and the
/// restriction footprint).
fn insert_layout(doc: &Doc, after: Option<NodeId>) -> Result<(usize, bool, usize, bool), DocError> {
    let (insert_pos, needs_leading_term, span_start) = match after {
        None => {
            // Start of the top-level sequence.
            let lo = doc
                .top_level_blocks()
                .first()
                .map(|b| b.start.offset())
                .unwrap_or(0);
            (lo, false, lo)
        }
        Some(anchor_id) => {
            let anchor = find_block(doc, anchor_id)?.clone();
            let seq = sequence_of(doc, anchor_id);
            let idx = seq
                .iter()
                .position(|n| *n == anchor_id)
                .expect("in its sequence");
            match seq.get(idx + 1) {
                Some(next_id) => {
                    let next = find_block(doc, *next_id)?;
                    (next.start.offset(), false, next.start.offset())
                }
                None => {
                    // Anchor is last: a terminator must be inserted
                    // before the new block unless the anchor is a
                    // zero-width block preceded only by zero-width blocks.
                    let needs = !anchor.kind.is_zero_width()
                        || seq[..idx].iter().any(|n| {
                            !find_block(doc, *n)
                                .map(|b| b.kind.is_zero_width())
                                .unwrap_or(true)
                        });
                    (anchor.end.offset(), needs, anchor.end.offset())
                }
            }
        }
    };
    // A trailing terminator is needed when a sibling follows the new
    // block: inserting at the start of a non-empty document, or after
    // an anchor that has a following sibling. At the very end (or in
    // an empty document, or after a zero-width-only prefix) none is.
    let needs_trailing_term = match after {
        None => !doc.structure.blocks.is_empty(),
        Some(_) => sequence_has_following(doc, after),
    };
    Ok((
        insert_pos,
        needs_leading_term,
        span_start,
        needs_trailing_term,
    ))
}

// ---------------------------------------------------------------------
// TextEdit path: transport, then repair.

fn apply_text_edit(state: &mut DocState, edit: &TextEdit) -> Result<(), DocError> {
    let len = state.doc.scalar_len();
    if edit.start > edit.end || edit.end > len {
        return Err(DocError::InvalidRange {
            start: edit.start,
            end: edit.end,
        });
    }
    let change = ScalarChange {
        start: edit.start,
        end: edit.end,
        replacement_len: scalar_len(&edit.replacement),
    };
    let before = state.doc.clone();
    let transported = Doc::new(
        splice_text(&state.doc.text, edit.start, edit.end, &edit.replacement),
        Structure {
            blocks: state
                .doc
                .structure
                .blocks
                .iter()
                .map(|b| gravity::transport_block(b, &change))
                .collect(),
            inlines: state
                .doc
                .structure
                .inlines
                .iter()
                .filter_map(|s| gravity::transport_inline(s, &change))
                .collect(),
        },
        state.doc.meta.clone(),
    );
    let (repaired, _fired) = repair(&before, transported)?;
    state.doc = repaired;
    Ok(())
}

// ---------------------------------------------------------------------
// DocOp compilation. Each arm produces the post-operation document
// directly (the compiled `(Edit, StructureDelta)` is recovered by the
// caller's diff); the shared post-pass in `apply` normalizes, validates
// and journals it as one Transaction.

fn find_block(doc: &Doc, id: NodeId) -> Result<&BlockSpan, DocError> {
    doc.structure
        .blocks
        .iter()
        .find(|b| b.node == id)
        .ok_or(DocError::UnknownNode(id))
}

/// The sibling sequence containing `id`, as NodeIds in document order,
/// plus the sequence's covered range.
fn sequence_of(doc: &Doc, id: NodeId) -> Vec<NodeId> {
    if let Some(parent) = doc
        .structure
        .blocks
        .iter()
        .find(|b| doc.children_of(b).iter().any(|c| c.node == id))
    {
        return doc.children_of(parent).iter().map(|c| c.node).collect();
    }
    doc.top_level_blocks().iter().map(|b| b.node).collect()
}

/// Transports every span of `doc` through `change` (used by the DocOp
/// arms that move text), under the gravity table.
fn transport_all(doc: &Doc, change: &ScalarChange) -> Structure {
    Structure {
        blocks: doc
            .structure
            .blocks
            .iter()
            .map(|b| gravity::transport_block(b, change))
            .collect(),
        inlines: doc
            .structure
            .inlines
            .iter()
            .filter_map(|s| gravity::transport_inline(s, change))
            .collect(),
    }
}

fn compile_doc_op(state: &mut DocState, op: &DocOp) -> Result<(), DocError> {
    match op {
        DocOp::SplitBlock { at } => split_block(state, *at),
        DocOp::MergeBlocks { id } => merge_blocks(state, *id),
        DocOp::SetBlockKind { id, kind } => {
            let doc = &mut state.doc;
            find_block(doc, *id)?;
            let slot = doc
                .structure
                .blocks
                .iter_mut()
                .find(|b| b.node == *id)
                .expect("checked above");
            slot.kind = kind.clone();
            Ok(())
        }
        DocOp::SetAttrs { id, attrs } => {
            let doc = &mut state.doc;
            let slot = doc
                .structure
                .blocks
                .iter_mut()
                .find(|b| b.node == *id)
                .ok_or(DocError::UnknownNode(*id))?;
            slot.kind = patch_attrs(&slot.kind, attrs)?;
            Ok(())
        }
        DocOp::InsertNode { after, kind, text } => insert_node(state, *after, kind, text),
        DocOp::DeleteNode { id } => delete_node(state, *id),
        DocOp::SetMark { kind, start, end } => set_mark(state, kind, *start, *end),
        DocOp::ClearMark { kind, start, end } => clear_mark(state, kind, *start, *end),
    }
}

fn patch_attrs(kind: &BlockKind, attrs: &AttrPatch) -> Result<BlockKind, DocError> {
    match (kind, attrs) {
        (BlockKind::Heading { .. }, AttrPatch::HeadingLevel(level)) => {
            Ok(BlockKind::Heading { level: *level })
        }
        (BlockKind::List { .. }, AttrPatch::List { ordered, start }) => Ok(BlockKind::List {
            ordered: *ordered,
            start: *start,
        }),
        (BlockKind::ListItem { .. }, AttrPatch::ListItemLevel(level)) => {
            Ok(BlockKind::ListItem { level: *level })
        }
        (BlockKind::Code { .. }, AttrPatch::CodeLang(lang)) => {
            Ok(BlockKind::Code { lang: lang.clone() })
        }
        _ => Err(DocError::NotApplicable(
            "attribute patch does not match the block kind",
        )),
    }
}

fn split_block(state: &mut DocState, at: usize) -> Result<(), DocError> {
    let doc = state.doc.clone();
    let target = split_target(&doc, at).ok_or(DocError::NotApplicable(
        "split point is not strictly inside a leaf block",
    ))?;
    // Compile: insert the terminator at `at`; the first fragment keeps
    // the NodeId, the second gets a fresh one (P0-11).
    let change = ScalarChange {
        start: at,
        end: at,
        replacement_len: 1,
    };
    let mut structure = transport_all(&doc, &change);
    // transport_all moved the target as one span; re-split it.
    let fresh = state.allocator.allocate();
    let first = BlockSpan {
        node: target.node,
        kind: target.kind.clone(),
        start: target.start,
        end: ScalarPos(at),
    };
    let second = BlockSpan {
        node: fresh,
        kind: target.kind.clone(),
        start: ScalarPos(at + 1),
        end: ScalarPos(target.end.offset() + 1),
    };
    structure.blocks.retain(|b| b.node != target.node);
    structure.blocks.push(first);
    structure.blocks.push(second);
    state.doc = Doc::new(
        splice_text(&doc.text, at, at, "\n"),
        structure,
        doc.meta.clone(),
    );
    // An inline span covering the split point now crosses a block
    // boundary; the repair pass (R3) splits it. Repair is defined for
    // this post-transaction state as for a TextEdit commit.
    let (repaired, _) = repair(&doc, state.doc.clone())?;
    state.doc = repaired;
    Ok(())
}

fn merge_blocks(state: &mut DocState, id: NodeId) -> Result<(), DocError> {
    let doc = state.doc.clone();
    let (first, second) = merge_pair(&doc, id)?;
    if first.kind.is_container() || first.kind.is_zero_width() {
        return Err(DocError::NotApplicable("merge target is not a leaf block"));
    }
    let second = second.ok_or(DocError::NotApplicable(
        "no following sibling to merge with",
    ))?;
    let second_id = second.node;
    if second.kind.is_container() || second.kind.is_zero_width() {
        return Err(DocError::NotApplicable(
            "following sibling is not a leaf block",
        ));
    }
    // Compile: delete the terminator between the two blocks. The
    // preceding block's kind and NodeId survive; the following block's
    // NodeId is tombstoned (it lands in the delta's blocks_removed).
    let change = ScalarChange {
        start: first.end.offset(),
        end: first.end.offset() + 1,
        replacement_len: 0,
    };
    let mut structure = transport_all(&doc, &change);
    structure.blocks.retain(|b| b.node != second_id);
    let slot = structure
        .blocks
        .iter_mut()
        .find(|b| b.node == id)
        .expect("first block survives transport");
    slot.end = ScalarPos(second.end.offset() - 1);
    state.doc = Doc::new(
        splice_text(&doc.text, change.start, change.end, ""),
        structure,
        doc.meta.clone(),
    );
    Ok(())
}

fn insert_node(
    state: &mut DocState,
    after: Option<NodeId>,
    kind: &BlockKind,
    text: &str,
) -> Result<(), DocError> {
    if kind.is_container() {
        return Err(DocError::NotApplicable(
            "InsertNode creates non-container blocks in Phase 1",
        ));
    }
    let body_len = scalar_len(text);
    if kind.is_zero_width() && body_len != 0 {
        return Err(DocError::InvalidRange {
            start: 0,
            end: body_len,
        });
    }
    let doc = state.doc.clone();
    let (insert_pos, needs_leading_term, span_start, needs_trailing_term) =
        insert_layout(&doc, after)?;
    let inserted = if needs_leading_term {
        format!("\n{text}")
    } else if needs_trailing_term {
        format!("{text}\n")
    } else {
        text.to_string()
    };
    let new_span_start = if needs_leading_term {
        span_start + 1
    } else {
        span_start
    };
    // NOTE: this insertion is *structural*, not typing at a boundary, so
    // the gravity transport (which would attribute text inserted at a
    // block's start to that block) is the wrong tool: every span starting
    // at or after the insertion point shifts by the full inserted
    // length, and every span ending at or before it stays.
    let shift = scalar_len(&inserted);
    let shift_from = |pos: usize| {
        if pos >= insert_pos {
            pos + shift
        } else {
            pos
        }
    };
    let mut structure = Structure {
        blocks: doc
            .structure
            .blocks
            .iter()
            .map(|b| BlockSpan {
                node: b.node,
                kind: b.kind.clone(),
                start: ScalarPos(shift_from(b.start.offset())),
                end: ScalarPos(
                    if b.start.offset() >= insert_pos || b.end.offset() > insert_pos {
                        b.end.offset() + shift
                    } else {
                        b.end.offset()
                    },
                ),
            })
            .collect(),
        inlines: doc
            .structure
            .inlines
            .iter()
            .map(|s| InlineSpan {
                kind: s.kind.clone(),
                start: ScalarPos(shift_from(s.start.offset())),
                end: ScalarPos(
                    if s.start.offset() >= insert_pos || s.end.offset() > insert_pos {
                        s.end.offset() + shift
                    } else {
                        s.end.offset()
                    },
                ),
            })
            .collect(),
    };
    let fresh = state.allocator.allocate();
    structure.blocks.push(BlockSpan {
        node: fresh,
        kind: kind.clone(),
        start: ScalarPos(new_span_start),
        end: ScalarPos(new_span_start + body_len),
    });
    state.doc = Doc::new(
        splice_text(&doc.text, insert_pos, insert_pos, &inserted),
        structure,
        doc.meta.clone(),
    );
    Ok(())
}

fn sequence_has_following(doc: &Doc, after: Option<NodeId>) -> bool {
    // True when some block starts at or after `pos` other than the anchor
    // itself — i.e. the new block is not last and needs its terminator.
    match after {
        None => false,
        Some(anchor) => {
            let seq = sequence_of(doc, anchor);
            let idx = seq.iter().position(|n| *n == anchor).unwrap_or(0);
            idx + 1 < seq.len()
        }
    }
}

fn delete_node(state: &mut DocState, id: NodeId) -> Result<(), DocError> {
    let doc = state.doc.clone();
    let target = find_block(&doc, id)?.clone();
    // The removed set: the target plus every block it contains.
    let removed: Vec<NodeId> = doc
        .structure
        .blocks
        .iter()
        .filter(|b| {
            b.node == id
                || (target.contains(b) && target.kind.is_container())
                || (target.kind.is_container()
                    && b.start >= target.start
                    && b.end <= target.end
                    && b.node != id)
        })
        .map(|b| b.node)
        .collect();
    // Text removal range: the block's own range plus one terminator
    // (see `delete_range`).
    let (del_start, del_end) = delete_range(&doc, id)?;
    let change = ScalarChange {
        start: del_start,
        end: del_end,
        replacement_len: 0,
    };
    let mut structure = transport_all(&doc, &change);
    structure.blocks.retain(|b| !removed.contains(&b.node));
    state.doc = Doc::new(
        splice_text(&doc.text, del_start, del_end, ""),
        structure,
        doc.meta.clone(),
    );
    Ok(())
}

fn set_mark(
    state: &mut DocState,
    kind: &InlineKind,
    start: usize,
    end: usize,
) -> Result<(), DocError> {
    if start >= end || end > state.doc.scalar_len() {
        return Err(DocError::InvalidRange { start, end });
    }
    let doc = &mut state.doc;
    doc.structure.inlines.push(InlineSpan {
        kind: kind.clone(),
        start: ScalarPos(start),
        end: ScalarPos(end),
    });
    // Containment in one non-code leaf block is enforced by the shared
    // validation in `apply`; normalization (also in `apply`) resolves
    // same-kind overlaps.
    Ok(())
}

fn clear_mark(
    state: &mut DocState,
    kind: &InlineKind,
    start: usize,
    end: usize,
) -> Result<(), DocError> {
    if start > end || end > state.doc.scalar_len() {
        return Err(DocError::InvalidRange { start, end });
    }
    let disc = kind.discriminant();
    let doc = &mut state.doc;
    let mut out = Vec::new();
    for s in doc.structure.inlines.drain(..) {
        if s.kind.discriminant() != disc || s.end.offset() <= start || s.start.offset() >= end {
            out.push(s);
            continue;
        }
        if s.start.offset() < start {
            out.push(InlineSpan {
                kind: s.kind.clone(),
                start: s.start,
                end: ScalarPos(start),
            });
        }
        if s.end.offset() > end {
            out.push(InlineSpan {
                kind: s.kind.clone(),
                start: ScalarPos(end),
                end: s.end,
            });
        }
    }
    doc.structure.inlines = out;
    Ok(())
}

#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod tests {
    use super::*;
    use crate::editor::doc::value::block;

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

    #[test]
    fn alg__docop__split_inherits_id__unit__law() {
        let state = state_ab_cd();
        let (state, txn) = apply(&state, Op::DocOp(DocOp::SplitBlock { at: 1 })).unwrap();
        assert_eq!(state.doc.text, "a\nb\ncd");
        let mut blocks: Vec<_> = state
            .doc
            .structure
            .blocks
            .iter()
            .map(|b| (b.node.0, b.start.offset(), b.end.offset()))
            .collect();
        blocks.sort();
        assert_eq!(blocks, vec![(1, 0, 1), (2, 4, 6), (3, 2, 3)]);
        assert!(txn.delta.blocks_removed.is_empty());
        assert_eq!(txn.delta.blocks_added.len(), 1);
        assert_eq!(txn.delta.blocks_added[0].node, NodeId(3));
        assert!(state.doc.validate().is_ok());
    }

    #[test]
    fn alg__docop__merge_keeps_preceding_tombstones_following__unit__law() {
        let state = state_ab_cd();
        let (state, txn) = apply(&state, Op::DocOp(DocOp::MergeBlocks { id: NodeId(1) })).unwrap();
        assert_eq!(state.doc.text, "abcd");
        assert_eq!(state.doc.structure.blocks.len(), 1);
        assert_eq!(state.doc.structure.blocks[0].node, NodeId(1));
        assert_eq!(txn.delta.tombstones(), vec![NodeId(2)]);
        assert!(state.doc.validate().is_ok());
    }

    #[test]
    fn alg__apply__rejection_is_atomic__unit__law() {
        let state = state_ab_cd();
        let result = apply(&state, Op::DocOp(DocOp::MergeBlocks { id: NodeId(2) }));
        assert!(result.is_err());
        assert_eq!(state.doc.text, "ab\ncd");
        assert_eq!(state.journal.len(), 0);
    }

    #[test]
    fn alg__apply__text_edit_repair_single_transaction__unit__law() {
        let state = state_ab_cd();
        // Delete the terminator: one Transaction whose delta records the
        // text change *and* the structural merge.
        let (state, txn) = apply(
            &state,
            Op::TextEdit(TextEdit {
                start: 2,
                end: 3,
                replacement: String::new(),
            }),
        )
        .unwrap();
        assert_eq!(state.doc.text, "abcd");
        assert_eq!(state.doc.structure.blocks.len(), 1);
        assert_eq!(txn.delta.tombstones(), vec![NodeId(2)]);
        assert!(txn.delta.text.is_some());
    }

    #[test]
    fn alg__docop__insert_and_delete_node__unit__law() {
        let state = state_ab_cd();
        let (state, _) = apply(
            &state,
            Op::DocOp(DocOp::InsertNode {
                after: Some(NodeId(1)),
                kind: BlockKind::Paragraph,
                text: "xy".to_string(),
            }),
        )
        .unwrap();
        assert_eq!(state.doc.text, "ab\nxy\ncd");
        assert!(state.doc.validate().is_ok());
        // The following block keeps its own span: the inserted block is a
        // sibling, not a part of it.
        let cd = state
            .doc
            .structure
            .blocks
            .iter()
            .find(|b| b.node == NodeId(2))
            .unwrap();
        assert_eq!((cd.start.offset(), cd.end.offset()), (6, 8));
        let new_id = state
            .doc
            .structure
            .blocks
            .iter()
            .map(|b| b.node)
            .max()
            .unwrap();
        let (state, txn) = apply(&state, Op::DocOp(DocOp::DeleteNode { id: new_id })).unwrap();
        assert_eq!(state.doc.text, "ab\ncd");
        assert_eq!(txn.delta.tombstones(), vec![new_id]);
        assert!(state.doc.validate().is_ok());
    }

    #[test]
    fn alg__docop__set_block_kind_and_attrs__unit__law() {
        let state = state_ab_cd();
        let (state, _) = apply(
            &state,
            Op::DocOp(DocOp::SetBlockKind {
                id: NodeId(1),
                kind: BlockKind::Heading { level: 1 },
            }),
        )
        .unwrap();
        let (state, _) = apply(
            &state,
            Op::DocOp(DocOp::SetAttrs {
                id: NodeId(1),
                attrs: AttrPatch::HeadingLevel(4),
            }),
        )
        .unwrap();
        let b = state
            .doc
            .structure
            .blocks
            .iter()
            .find(|b| b.node == NodeId(1))
            .unwrap();
        assert_eq!(b.kind, BlockKind::Heading { level: 4 });
        // A mismatched patch is rejected, state unchanged.
        let result = apply(
            &state,
            Op::DocOp(DocOp::SetAttrs {
                id: NodeId(2),
                attrs: AttrPatch::HeadingLevel(2),
            }),
        );
        assert!(matches!(result, Err(DocError::NotApplicable(_))));
    }

    #[test]
    fn alg__docop__set_and_clear_mark__unit__law() {
        let state = state_ab_cd();
        let (state, _) = apply(
            &state,
            Op::DocOp(DocOp::SetMark {
                kind: InlineKind::Strong,
                start: 0,
                end: 2,
            }),
        )
        .unwrap();
        assert_eq!(state.doc.structure.inlines.len(), 1);
        let (state, _) = apply(
            &state,
            Op::DocOp(DocOp::ClearMark {
                kind: InlineKind::Strong,
                start: 1,
                end: 2,
            }),
        )
        .unwrap();
        assert_eq!(state.doc.structure.inlines.len(), 1);
        assert_eq!(
            (
                state.doc.structure.inlines[0].start.offset(),
                state.doc.structure.inlines[0].end.offset()
            ),
            (0, 1)
        );
    }
}
