//! Spans (P0-03) and transport (the transport/repair boundary).
//!
//! A block span is a half-open scalar range `[start, end)` with a `NodeId`
//! and a kind. Its endpoints are `MarkRef`s: in Phase 0 a mark reference is
//! the scalar position itself (the gravity assignment of design section 2.2
//! is P0-07, a later lane, and attaches to these positions without changing
//! the value type).
//!
//! Transport vs. repair (editor-crew decision, 2026-12-20 23:55): transport
//! moves spans according to the transport law and does **not** repair
//! structure. If an edit deletes a block terminator, transport faithfully
//! produces a structure that the validator rejects; repairing it is a
//! separate commit-time normalization pass (P0-08 and later), never a side
//! effect of transport. The law suite is therefore two-layered: this module
//! tests transport only; transport+repair laws belong to the repair lane.

use super::coord::ScalarPos;
use super::node_id::NodeId;
use super::vocab::{BlockKind, InlineKind};

/// A reference to a mark: a scalar position in the document text.
pub type MarkRef = ScalarPos;

/// A block span: half-open `[start, end)` over the plain text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockSpan {
    pub node: NodeId,
    pub kind: BlockKind,
    pub start: MarkRef,
    pub end: MarkRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SpanError {
    InvertedRange { start: usize, end: usize },
}

impl BlockSpan {
    /// Constructs a block span, rejecting an inverted range. Only half-open
    /// ranges with `start <= end` exist.
    pub fn new(
        node: NodeId,
        kind: BlockKind,
        start: ScalarPos,
        end: ScalarPos,
    ) -> Result<Self, SpanError> {
        if start > end {
            return Err(SpanError::InvertedRange {
                start: start.offset(),
                end: end.offset(),
            });
        }
        Ok(Self {
            node,
            kind,
            start,
            end,
        })
    }

    pub fn len(&self) -> usize {
        self.end.offset() - self.start.offset()
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    /// True when `self` contains `other` (boundaries may coincide).
    pub fn contains(&self, other: &BlockSpan) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    /// True when the interiors overlap with positive length.
    pub fn interior_overlaps(&self, other: &BlockSpan) -> bool {
        self.start.offset().max(other.start.offset()) < self.end.offset().min(other.end.offset())
    }
}

/// An inline span: a half-open scalar range with a kind (and its sidecar,
/// carried inside the kind). Inline spans are one independent set per kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InlineSpan {
    pub kind: InlineKind,
    pub start: ScalarPos,
    pub end: ScalarPos,
}

impl InlineSpan {
    pub fn new(kind: InlineKind, start: ScalarPos, end: ScalarPos) -> Result<Self, SpanError> {
        if start > end {
            return Err(SpanError::InvertedRange {
                start: start.offset(),
                end: end.offset(),
            });
        }
        Ok(Self { kind, start, end })
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

/// A plain-text change in scalar coordinates: replace `[start, end)` with
/// text of `replacement_len` scalars. This is the transport layer's input;
/// it mirrors the shape of a zen `Change` without importing byte offsets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScalarChange {
    pub start: usize,
    pub end: usize,
    pub replacement_len: usize,
}

/// Transports one endpoint through a change.
///
/// - positions before the change are unchanged;
/// - positions after the change shift by the length delta;
/// - a start endpoint inside the replaced range clamps to the range start,
///   an end endpoint clamps to just after the replacement. This makes an
///   insertion exactly at a span start land outside-before (the span grows
///   to include it only via its end), matching start=left / end=right for
///   block spans; per-kind exceptions (link end) are P0-07's assignment
///   table, applied by callers, not hidden here.
pub fn transport_pos(pos: usize, change: &ScalarChange, is_end: bool) -> usize {
    if pos < change.start || (pos == change.start && !is_end) {
        pos
    } else if pos > change.end || (pos == change.end && is_end && change.start < change.end) {
        pos - (change.end - change.start) + change.replacement_len
    } else if is_end {
        change.start + change.replacement_len
    } else {
        change.start
    }
}

/// Transports a block span. Pure shifting only: no invariant is checked and
/// none is repaired.
pub fn transport_block_span(span: &BlockSpan, change: &ScalarChange) -> BlockSpan {
    BlockSpan {
        node: span.node,
        kind: span.kind.clone(),
        start: ScalarPos(transport_pos(span.start.offset(), change, false)),
        end: ScalarPos(transport_pos(span.end.offset(), change, true)),
    }
}

/// Transports an inline span. Pure shifting only, as above.
pub fn transport_inline_span(span: &InlineSpan, change: &ScalarChange) -> InlineSpan {
    InlineSpan {
        kind: span.kind.clone(),
        start: ScalarPos(transport_pos(span.start.offset(), change, false)),
        end: ScalarPos(transport_pos(span.end.offset(), change, true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::doc::value::{Doc, Meta, Structure};
    use crate::editor::doc::vocab::BlockKind;

    fn pos(n: usize) -> ScalarPos {
        ScalarPos(n)
    }

    #[test]
    fn inverted_spans_are_rejected() {
        assert!(BlockSpan::new(NodeId(1), BlockKind::Paragraph, pos(3), pos(2)).is_err());
        assert!(InlineSpan::new(InlineKind::Strong, pos(1), pos(0)).is_err());
        assert!(BlockSpan::new(NodeId(1), BlockKind::Rule, pos(2), pos(2)).is_ok());
    }

    #[test]
    fn transport_shifts_spans_after_the_change() {
        let span = BlockSpan::new(NodeId(1), BlockKind::Paragraph, pos(5), pos(8)).unwrap();
        let insert = ScalarChange {
            start: 0,
            end: 0,
            replacement_len: 2,
        };
        let moved = transport_block_span(&span, &insert);
        assert_eq!((moved.start, moved.end), (pos(7), pos(10)));
        let delete_before = ScalarChange {
            start: 1,
            end: 3,
            replacement_len: 0,
        };
        let moved = transport_block_span(&span, &delete_before);
        assert_eq!((moved.start, moved.end), (pos(3), pos(6)));
    }

    /// Layer 1 of the two-layer law suite (transport only): deleting a block
    /// terminator is transported faithfully and the result is *invalid* —
    /// transport does not repair the partition invariant. Repair is a
    /// separate pass with its own laws (later lane).
    #[test]
    fn transport_does_not_repair_a_deleted_terminator() {
        // "ab\ncd": two paragraphs, the '\n' at scalar 2 is block 1's
        // terminator.
        let doc = Doc::new(
            "ab\ncd".to_string(),
            Structure {
                blocks: vec![
                    BlockSpan::new(NodeId(1), BlockKind::Paragraph, pos(0), pos(2)).unwrap(),
                    BlockSpan::new(NodeId(2), BlockKind::Paragraph, pos(3), pos(5)).unwrap(),
                ],
                inlines: vec![],
            },
            Meta::default(),
        );
        assert!(doc.validate().is_ok());

        let delete_terminator = ScalarChange {
            start: 2,
            end: 3,
            replacement_len: 0,
        };
        let transported = Doc::new(
            "abcd".to_string(),
            Structure {
                blocks: doc
                    .structure
                    .blocks
                    .iter()
                    .map(|b| transport_block_span(b, &delete_terminator))
                    .collect(),
                inlines: vec![],
            },
            Meta::default(),
        );
        // Spans were shifted, nothing was merged or re-kinded...
        assert_eq!(transported.structure.blocks.len(), 2);
        assert_eq!(transported.structure.blocks[1].start, pos(2));
        // ...and the partition invariant is now violated, for a repair pass
        // (not transport) to resolve.
        assert!(transported.validate().is_err());
    }
}
