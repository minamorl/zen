//! Editing restriction for the document layer (lane NARROW: Emacs
//! narrowing adapted as an *edit scope*, not a display filter —
//! emacs-ideas-for-emerald.md section 7, verdict "adapt and adopt").
//!
//! A [`Restriction`] is a value held on
//! [`super::apply::DocState`]: a scalar range bracketed by two zen
//! value-layer [`Mark`]s plus a label. While a restriction is active,
//! the single commit entry point ([`super::apply::apply`]) rejects any
//! `Op` whose footprint reaches outside the range with the typed error
//! [`super::apply::DocError::OutsideRestriction`]; rejection is total
//! (plan-then-commit, so the state is unchanged). This is the
//! structural guarantee an agent proposal needs: a proposal committed
//! through `apply` under a restriction labelled for it *cannot* touch
//! text outside the range — the guarantee lives in the law suite
//! (`laws_restriction`), not in each caller's discipline.
//!
//! Fixed choices:
//!
//! - Endpoint gravities mirror [`super::selection::Selection::range`]:
//!   start `Left`, end `Right`, so an insertion exactly at either
//!   endpoint is absorbed *into* the restricted range (and the check
//!   admits endpoint insertions for the same reason). Transport on
//!   every commit — and on undo/redo/selective undo — goes through the
//!   transaction's recorded text delta, exactly like the selection.
//! - The restriction is *state*, not document content (same line as
//!   the selection, design section 2.1): it is not part of the `Doc`
//!   value and is never serialized with it. Export
//!   ([`super::markdown::to_markdown`]) takes a `Doc` and is therefore
//!   structurally unaffected by an active restriction — Emacs likewise
//!   saves the whole buffer under narrowing.
//! - Setting and clearing are host actions, not transactions (the
//!   same standing as `DocState::set_selection`): they are not
//!   journalled and do not touch the undo/redo stacks. No `Op` can set
//!   or clear a restriction, so the checked path cannot remove its own
//!   boundary. Clearing additionally requires the restriction's label
//!   (Emacs 29's labelled `without-restriction` rule): a caller that
//!   does not know the label cannot silently drop the boundary, and a
//!   failed clear leaves the restriction in force.

use super::delta::TextDelta;
use super::selection::Selection;
use crate::{Gravity, Mark};

/// Mark id of the restriction's start endpoint.
pub const START_ID: &str = "restriction.start";
/// Mark id of the restriction's end endpoint.
pub const END_ID: &str = "restriction.end";

/// A labelled editing restriction: only the scalar range
/// `[start.pos, end.pos]` may be edited while it is active on a
/// [`super::apply::DocState`]. The endpoints are marks, so the range
/// stays attached to its text as transactions commit around and
/// inside it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Restriction {
    pub start: Mark,
    pub end: Mark,
    pub label: String,
}

impl Restriction {
    /// A restriction over `[start, end]` with the fixed endpoint
    /// gravities (start left / end right: boundary insertions are
    /// absorbed into the range).
    pub fn new(start: usize, end: usize, label: impl Into<String>) -> Self {
        Self {
            start: Mark {
                id: START_ID.to_string(),
                pos: start,
                gravity: Gravity::Left,
            },
            end: Mark {
                id: END_ID.to_string(),
                pos: end,
                gravity: Gravity::Right,
            },
            label: label.into(),
        }
    }

    /// The covered scalar range `(start, end)`.
    pub fn span(&self) -> (usize, usize) {
        (self.start.pos, self.end.pos)
    }

    /// True when the range `[start, end]` lies entirely inside the
    /// restriction. Endpoints are inclusive for a zero-width range, so
    /// an insertion at either endpoint is inside.
    pub fn contains(&self, start: usize, end: usize) -> bool {
        self.start.pos <= start && end <= self.end.pos
    }

    /// Transports both endpoints through one committed text
    /// replacement, honouring each mark's own gravity (zen's
    /// value-layer transport, via the selection's delta-to-edit
    /// projection).
    pub fn transported(&self, text: &TextDelta) -> Restriction {
        let edit = Selection::edit_of(text);
        let moved = crate::transport_marks(&[self.start.clone(), self.end.clone()], &edit);
        let mut marks = moved.into_iter();
        Restriction {
            start: marks.next().expect("two marks in, two marks out"),
            end: marks.next().expect("two marks in, two marks out"),
            label: self.label.clone(),
        }
    }
}

/// Transports an optional restriction through an optional recorded
/// text delta: a structure-only change (or no restriction) leaves it
/// untouched. Shared by `apply`, `selective_undo` and the bundled
/// undo/redo so every path that moves the document keeps the
/// restriction attached to its text.
pub(crate) fn transport_opt(
    restriction: &Option<Restriction>,
    text: &Option<TextDelta>,
) -> Option<Restriction> {
    match (restriction, text) {
        (Some(r), Some(t)) => Some(r.transported(t)),
        (other, _) => other.clone(),
    }
}
