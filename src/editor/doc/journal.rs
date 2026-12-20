//! The structure journal (design section 4.2).
//!
//! zen's `EditHistory` is the ledger for text transactions. In parallel,
//! keyed by the same transaction id, this journal records for every
//! committed transaction its `StructureDelta`, the delta's inverse, and
//! the NodeIds the transaction tombstoned. Structural selective undo is
//! built from these records — and its laws are *new* laws of this layer
//! (section 4.2 is explicit that they are not a corollary of zen's text
//! selective-undo laws). The laws, fixed in `laws_phase1`:
//!
//! - J1 (last-transaction undo): applying the inverse delta of the most
//!   recent transaction to the current document restores the document
//!   exactly as it was before that transaction.
//! - J2 (selective undo under disjointness): if every transaction after
//!   transaction `t` is structurally disjoint from `t` (they share no
//!   block NodeId and no inline span value with `t`'s delta or its
//!   inverse), then applying `t`'s inverse delta to the current document
//!   yields exactly the document obtained by replaying the whole sequence
//!   with `t` omitted.
//! - J3 (tombstone resurrection): a NodeId tombstoned by `t` is absent
//!   after `t`, and present again — with its original span and kind —
//!   after undoing `t`, provided no later transaction reused the id
//!   (ids are never reused: the allocator is monotonic).

use super::delta::StructureDelta;
use super::node_id::NodeId;

/// Identifies one committed transaction in the structure journal. (zen's
/// own `TxnId` is `(actor, nonce)`-based for the coordinator ledger; the
/// document layer's journal is a per-document monotonic sequence, which
/// is the key the design's section 4.2 calls for.)
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct JournalTxnId(pub u64);

/// One journal record: a transaction's structural delta, its inverse, and
/// the NodeIds it tombstoned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JournalEntry {
    pub txn: JournalTxnId,
    pub delta: StructureDelta,
    pub inverse: StructureDelta,
    pub tombstones: Vec<NodeId>,
}

/// The structure journal: an append-only ledger parallel to the text
/// history. Entries are never composed away (section 2.4: history is a
/// sequence of transactions, not a composed edit).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StructureJournal {
    entries: Vec<JournalEntry>,
    next: u64,
}

impl StructureJournal {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            next: 1,
        }
    }

    /// Records a committed transaction's delta and returns its id. The
    /// inverse and tombstones are derived from the delta itself.
    pub fn record(&mut self, delta: StructureDelta) -> JournalTxnId {
        let txn = JournalTxnId(self.next);
        self.next += 1;
        let entry = JournalEntry {
            txn,
            inverse: delta.inverse(),
            tombstones: delta.tombstones(),
            delta,
        };
        self.entries.push(entry);
        txn
    }

    pub fn get(&self, txn: JournalTxnId) -> Option<&JournalEntry> {
        self.entries.iter().find(|e| e.txn == txn)
    }

    pub fn entries(&self) -> &[JournalEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True when the journal entry for `txn` is structurally disjoint
    /// from every later entry: the precondition of law J2. Two deltas are
    /// disjoint when they touch no common block NodeId and no common
    /// inline span value, in either direction.
    pub fn later_entries_disjoint(&self, txn: JournalTxnId) -> bool {
        let Some(entry) = self.get(txn) else {
            return false;
        };
        let mine = touched(entry);
        self.entries.iter().filter(|e| e.txn > txn).all(|e| {
            let theirs = touched(e);
            mine.0.is_disjoint(&theirs.0) && mine.1.is_disjoint(&theirs.1)
        })
    }
}

fn touched(
    entry: &JournalEntry,
) -> (
    std::collections::HashSet<NodeId>,
    std::collections::HashSet<(u8, usize, usize)>,
) {
    let mut blocks = std::collections::HashSet::new();
    let mut inlines = std::collections::HashSet::new();
    for d in [&entry.delta, &entry.inverse] {
        for b in d.blocks_added.iter().chain(d.blocks_removed.iter()) {
            blocks.insert(b.node);
        }
        for (a, b) in &d.blocks_changed {
            blocks.insert(a.node);
            blocks.insert(b.node);
        }
        for s in d.inlines_added.iter().chain(d.inlines_removed.iter()) {
            inlines.insert((s.kind.discriminant(), s.start.offset(), s.end.offset()));
        }
    }
    (blocks, inlines)
}

#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod tests {
    use super::*;
    use crate::editor::doc::delta::TextDelta;

    #[test]
    fn alg__journal__record_derives_inverse_and_tombstones__unit__law() {
        let mut journal = StructureJournal::new();
        let delta = StructureDelta {
            text: Some(TextDelta {
                start: 2,
                removed: String::new(),
                inserted: "\n".to_string(),
            }),
            ..Default::default()
        };
        let id = journal.record(delta.clone());
        let entry = journal.get(id).unwrap();
        assert_eq!(entry.delta, delta);
        assert_eq!(entry.inverse, delta.inverse());
        assert!(entry.tombstones.is_empty());
        assert_eq!(journal.len(), 1);
    }
}
