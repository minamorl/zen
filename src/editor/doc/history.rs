//! Undo/redo wiring for the document layer (lane E2, design section 4.2).
//!
//! One undoable step of a [`DocState`] bundles three things under the
//! transaction's journal id:
//!
//! - the text transaction (the forward/inverse `TextDelta` recorded in
//!   the structure journal entry — the document layer's projection of
//!   zen's text `Transaction`);
//! - the structural delta and its inverse (E1's structure journal);
//! - the selection before and after the commit (this module's
//!   [`HistoryEntry`]), so undo restores the caret/selection together
//!   with the document.
//!
//! [`undo`] / [`redo`] are the single bundled operation: they apply the
//! journal inverse / forward delta to the document and restore the
//! recorded selection, atomically (plan-then-commit, like
//! [`super::apply::apply`]). Each undo/redo is itself recorded in the
//! structure journal as a new transaction: the journal is an append-only
//! ledger of transactions and is **never composed away** (section 4.2 /
//! section 2.4). Grouping rapid edits into one user-visible undo step is
//! a display-layer concern and is deliberately not done here.
//!
//! Scope note: stack-discipline undo (strictly reverse order) is exact
//! for every committed transaction — it is J1 applied at each step, plus
//! selection restoration. Out-of-order *selective* undo remains governed
//! by E1's laws J1–J3: exactness is guaranteed under the structural
//! disjointness precondition (`StructureJournal::later_entries_disjoint`),
//! and `selective_undo` does not restore the selection. Mixing
//! `selective_undo` with stack undo/redo is therefore the caller's
//! responsibility; the bundled operation here is the stack discipline.

use super::apply::{DocError, DocState, Transaction};
use super::delta::{apply_delta, diff_docs};
use super::journal::JournalTxnId;
use super::selection::Selection;

/// One undoable step: the journal transaction it undoes/redoes, and the
/// selection snapshots on both sides of its commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    pub txn: JournalTxnId,
    pub selection_before: Selection,
    pub selection_after: Selection,
}

/// The undo/redo stacks of a [`DocState`]. Entries are never merged or
/// composed: one committed transaction is one entry, always.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DocHistory {
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
}

impl DocHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a fresh commit. A fresh commit invalidates the redo stack.
    pub fn record_commit(&mut self, entry: HistoryEntry) {
        self.undo_stack.push(entry);
        self.redo_stack.clear();
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }
}

/// Undoes the most recent committed transaction as one bundled
/// operation: the document is restored by the transaction's journal
/// inverse (text + structure together) and the selection returns to its
/// pre-commit snapshot. The undo itself is recorded in the structure
/// journal as a new transaction. Returns `Ok(None)` when there is
/// nothing to undo.
pub fn undo(state: &DocState) -> Result<Option<(DocState, Transaction)>, DocError> {
    let Some(entry) = state.history.undo_stack.last().cloned() else {
        return Ok(None);
    };
    let journal_entry = state.journal.get(entry.txn).ok_or(DocError::NotApplicable(
        "history entry without a journal record",
    ))?;
    let before = state.doc.clone();
    let undone = apply_delta(&before, &journal_entry.inverse).map_err(DocError::Delta)?;
    let mut planned = state.clone();
    planned.doc = undone;
    planned.selection = entry.selection_before.clone();
    let delta = diff_docs(&before, &planned.doc);
    // Lane NARROW: the restriction's endpoints ride the undo's text
    // delta, so the range stays attached to its text (undo/redo are
    // host operations and are not themselves restriction-checked;
    // the check gates `apply` commits).
    planned.restriction = super::restriction::transport_opt(&state.restriction, &delta.text);
    let id = planned.journal.record(delta.clone());
    planned.history.undo_stack.pop();
    planned.history.redo_stack.push(entry);
    Ok(Some((planned, Transaction { id, delta })))
}

/// Redoes the most recently undone transaction as one bundled
/// operation: the transaction's forward delta is re-applied and the
/// selection returns to its post-commit snapshot. Returns `Ok(None)`
/// when there is nothing to redo.
pub fn redo(state: &DocState) -> Result<Option<(DocState, Transaction)>, DocError> {
    let Some(entry) = state.history.redo_stack.last().cloned() else {
        return Ok(None);
    };
    let journal_entry = state.journal.get(entry.txn).ok_or(DocError::NotApplicable(
        "history entry without a journal record",
    ))?;
    let before = state.doc.clone();
    let redone = apply_delta(&before, &journal_entry.delta).map_err(DocError::Delta)?;
    let mut planned = state.clone();
    planned.doc = redone;
    planned.selection = entry.selection_after.clone();
    let delta = diff_docs(&before, &planned.doc);
    planned.restriction = super::restriction::transport_opt(&state.restriction, &delta.text);
    let id = planned.journal.record(delta.clone());
    planned.history.redo_stack.pop();
    planned.history.undo_stack.push(entry);
    Ok(Some((planned, Transaction { id, delta })))
}
