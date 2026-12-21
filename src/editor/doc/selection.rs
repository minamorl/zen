//! Selection state for the document layer (lane E2, design section 2.1).
//!
//! A selection is *state*, not document content: it is not part of the
//! canonical `Doc` value and is never serialized with it. It lives on
//! [`super::apply::DocState`] as a pair of zen value-layer [`Mark`]s —
//! `anchor` and `head` — each carrying its own [`Gravity`]. Persistent
//! references into the document remain `NodeId` or `Mark` (section 2.1);
//! the selection is the per-revision view built from two such marks.
//!
//! Gravity assignment (this lane's fixed choice):
//!
//! - a caret (collapsed selection) has gravity `Right` on both endpoints:
//!   text inserted at the caret lands *before* the caret, i.e. typing
//!   advances the caret past the inserted text;
//! - a range selection has anchor gravity `Left` and head gravity
//!   `Right`: text inserted at either endpoint is absorbed *into* the
//!   selection.
//!
//! Any other assignment is expressible by constructing the marks
//! directly; transport honours each mark's own gravity.
//!
//! Transport: when a transaction commits, the selection is transported
//! through the transaction's *recorded text delta* (the journal's
//! `TextDelta`, the same value undo/redo are built from — not the raw
//! input edit, whose minimal diff window may differ) by zen's value-layer
//! mark transport ([`crate::transport_marks`]). A transaction with no
//! text delta (a purely structural `DocOp`) leaves the selection
//! untouched. The transport laws are fixed in `laws_e2`, including the
//! split/merge fragment-membership choices: a right-gravity caret at a
//! split point lands at the start of the *second* fragment; a
//! left-gravity caret stays at the end of the first.

use super::delta::TextDelta;
use crate::{Change, Edit, Gravity, Mark};

/// Mark id of the selection's anchor endpoint.
pub const ANCHOR_ID: &str = "selection.anchor";
/// Mark id of the selection's head endpoint.
pub const HEAD_ID: &str = "selection.head";

/// A selection: an anchor mark and a head mark, each with its gravity.
/// `anchor == head` positionally is a caret (collapsed selection).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selection {
    pub anchor: Mark,
    pub head: Mark,
}

impl Selection {
    /// A selection from two explicit marks (gravity is the caller's
    /// choice; transport honours it per endpoint).
    pub fn new(anchor: Mark, head: Mark) -> Self {
        Self { anchor, head }
    }

    /// A caret at `pos`: both endpoints at `pos`, gravity right, so
    /// typing at the caret advances it past the inserted text.
    pub fn caret(pos: usize) -> Self {
        Self {
            anchor: Mark {
                id: ANCHOR_ID.to_string(),
                pos,
                gravity: Gravity::Right,
            },
            head: Mark {
                id: HEAD_ID.to_string(),
                pos,
                gravity: Gravity::Right,
            },
        }
    }

    /// A range selection from `anchor` to `head`: anchor gravity left,
    /// head gravity right, so insertions at either endpoint are absorbed
    /// into the selection.
    pub fn range(anchor: usize, head: usize) -> Self {
        Self {
            anchor: Mark {
                id: ANCHOR_ID.to_string(),
                pos: anchor,
                gravity: Gravity::Left,
            },
            head: Mark {
                id: HEAD_ID.to_string(),
                pos: head,
                gravity: Gravity::Right,
            },
        }
    }

    /// True when both endpoints sit at the same position.
    pub fn is_caret(&self) -> bool {
        self.anchor.pos == self.head.pos
    }

    /// The covered range `(min, max)` of the two endpoints.
    pub fn span(&self) -> (usize, usize) {
        let (a, h) = (self.anchor.pos, self.head.pos);
        (a.min(h), a.max(h))
    }

    /// Transports both endpoints through one committed text replacement,
    /// honouring each mark's own gravity (zen's value-layer transport).
    pub fn transported(&self, text: &TextDelta) -> Selection {
        let edit = Self::edit_of(text);
        let moved = crate::transport_marks(&[self.anchor.clone(), self.head.clone()], &edit);
        let mut marks = moved.into_iter();
        Selection {
            anchor: marks.next().expect("two marks in, two marks out"),
            head: marks.next().expect("two marks in, two marks out"),
        }
    }

    /// The zen `Edit` value of one recorded text delta, for transport.
    pub(crate) fn edit_of(text: &TextDelta) -> Edit {
        Edit {
            changes: vec![Change {
                start: text.start,
                end: text.start + text.removed_len(),
                text: text.inserted.clone(),
            }],
        }
    }
}
