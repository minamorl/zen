//! Gravity / affinity assignment table (P0-07, design section 2.2).
//!
//! This module is an *assignment of values* onto zen's existing annotation
//! mechanism ([`crate::editor::workspace::annotations::Annotation`] with its
//! per-endpoint `Affinity` and `CollapsePolicy`); it invents no new
//! transport machinery. The table:
//!
//! | boundary | gravity |
//! |---|---|
//! | block start | left (text typed at the head belongs to the block) |
//! | block end (just before the terminator) | right (text typed at the tail belongs to the block) |
//! | terminator | owned by the preceding block (not a span endpoint at all) |
//! | inline start | left |
//! | inline end | right, except `link`, whose end is left (typing at the end of a link does not extend it) |
//! | zero-width node (rule / embed / image) | a single point, gravity left, `CollapsePolicy::RetainEmpty` |
//!
//! The scalar transport functions here are the document layer's use of that
//! table; the workspace `AnnotationStore` transport is the same law over
//! byte spans, and [`block_annotation`] / [`inline_annotation`] build the
//! actual `Annotation` values the store carries.

use super::coord::{scalar_range_to_byte_span, ScalarPos};
use super::span::{BlockSpan, InlineSpan, ScalarChange};
use super::vocab::{BlockKind, InlineKind};
use crate::editor::edit::ids::{ActorId, BufferId};
use crate::editor::text::anchors::Affinity;
use crate::editor::text::span::SpanError;
use crate::editor::text::utf8::Text;
use crate::editor::workspace::annotations::{
    Annotation, AnnotationId, AnnotationKey, AnnotationLayer, CollapsePolicy, NamespaceId,
};

/// The gravity assignment of one span: one affinity per endpoint plus the
/// collapse behaviour when transport squeezes the span to a point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpanGravity {
    pub start: Affinity,
    pub end: Affinity,
    pub collapse: CollapsePolicy,
}

/// Block spans: start left, end right. Zero-width blocks are a single point
/// with gravity left, retained when transport collapses onto them.
pub fn block_gravity(kind: &BlockKind) -> SpanGravity {
    if kind.is_zero_width() {
        SpanGravity {
            start: Affinity::Left,
            end: Affinity::Left,
            collapse: CollapsePolicy::RetainEmpty,
        }
    } else {
        SpanGravity {
            start: Affinity::Left,
            end: Affinity::Right,
            collapse: CollapsePolicy::Evict,
        }
    }
}

/// Inline spans: start left, end right — except `link`, whose end is left so
/// typing at the end of a link does not extend the link.
pub fn inline_gravity(kind: &InlineKind) -> SpanGravity {
    let end = match kind {
        InlineKind::Link { .. } => Affinity::Left,
        _ => Affinity::Right,
    };
    SpanGravity {
        start: Affinity::Left,
        end,
        collapse: CollapsePolicy::Evict,
    }
}

/// Transports one endpoint through a change under one affinity.
///
/// - Insertions: a left endpoint stays before the inserted text, a right
///   endpoint moves after it.
/// - Replacements/deletions: an endpoint inside the replaced range clamps
///   to the range start (left) or to just after the replacement (right);
///   endpoints outside shift by the length delta.
pub fn transport_endpoint(pos: usize, change: &ScalarChange, affinity: Affinity) -> usize {
    if change.start == change.end {
        // Pure insertion.
        if pos < change.start {
            pos
        } else if pos > change.start {
            pos + change.replacement_len
        } else {
            match affinity {
                Affinity::Left => pos,
                Affinity::Right => pos + change.replacement_len,
            }
        }
    } else if pos < change.start {
        pos
    } else if pos > change.end {
        pos - (change.end - change.start) + change.replacement_len
    } else {
        match affinity {
            Affinity::Left => change.start,
            Affinity::Right => change.start + change.replacement_len,
        }
    }
}

/// Transports a span under a gravity assignment. Returns `None` when the
/// span collapses or inverts under `CollapsePolicy::Evict`; under
/// `RetainEmpty` a collapsed span stays as a point at its transported start.
pub fn transport_span(
    start: usize,
    end: usize,
    change: &ScalarChange,
    gravity: SpanGravity,
) -> Option<(usize, usize)> {
    let s = transport_endpoint(start, change, gravity.start);
    let e = transport_endpoint(end, change, gravity.end);
    if s <= e {
        Some((s, e))
    } else {
        match gravity.collapse {
            CollapsePolicy::Evict => None,
            CollapsePolicy::RetainEmpty => Some((s, s)),
        }
    }
}

/// Transports a block span under the block gravity table. Block spans are
/// never dropped by transport itself: a collapsed block is retained as an
/// empty span and the repair pass (not transport) decides its fate.
pub fn transport_block(span: &BlockSpan, change: &ScalarChange) -> BlockSpan {
    let gravity = block_gravity(&span.kind);
    let (s, e) = transport_span(span.start.offset(), span.end.offset(), change, gravity)
        .unwrap_or_else(|| {
            let s = transport_endpoint(span.start.offset(), change, gravity.start);
            (s, s)
        });
    BlockSpan {
        node: span.node,
        kind: span.kind.clone(),
        start: ScalarPos(s),
        end: ScalarPos(e),
    }
}

/// Transports an inline span under the inline gravity table; `None` means
/// the span was evicted by collapse.
pub fn transport_inline(span: &InlineSpan, change: &ScalarChange) -> Option<InlineSpan> {
    let gravity = inline_gravity(&span.kind);
    transport_span(span.start.offset(), span.end.offset(), change, gravity).map(|(s, e)| {
        InlineSpan {
            kind: span.kind.clone(),
            start: ScalarPos(s),
            end: ScalarPos(e),
        }
    })
}

#[allow(clippy::too_many_arguments)] // one parameter per Annotation field group; internal helper
fn build_annotation(
    text: &Text,
    buffer: BufferId,
    namespace: NamespaceId,
    id: AnnotationId,
    owner: ActorId,
    start: ScalarPos,
    end: ScalarPos,
    gravity: SpanGravity,
    label: String,
) -> Result<Annotation, SpanError> {
    Ok(Annotation {
        layer: AnnotationLayer::Content,
        key: AnnotationKey {
            buffer,
            namespace,
            id,
        },
        owner,
        span: scalar_range_to_byte_span(text, start, end)?,
        start_affinity: gravity.start,
        end_affinity: gravity.end,
        priority: 0,
        collapse: gravity.collapse,
        label,
    })
}

/// The existing-mechanism assignment for a block span: an `Annotation`
/// carrying the block table's affinities and collapse policy.
pub fn block_annotation(
    text: &Text,
    buffer: BufferId,
    namespace: NamespaceId,
    id: AnnotationId,
    owner: ActorId,
    span: &BlockSpan,
) -> Result<Annotation, SpanError> {
    build_annotation(
        text,
        buffer,
        namespace,
        id,
        owner,
        span.start,
        span.end,
        block_gravity(&span.kind),
        format!("block:{}", span.node),
    )
}

/// The existing-mechanism assignment for an inline span.
pub fn inline_annotation(
    text: &Text,
    buffer: BufferId,
    namespace: NamespaceId,
    id: AnnotationId,
    owner: ActorId,
    span: &InlineSpan,
) -> Result<Annotation, SpanError> {
    build_annotation(
        text,
        buffer,
        namespace,
        id,
        owner,
        span.start,
        span.end,
        inline_gravity(&span.kind),
        "inline".to_string(),
    )
}

#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod tests {
    use super::*;
    use crate::editor::doc::node_id::NodeId;
    use crate::editor::doc::vocab::{EmbedKind, EmbedSidecar};

    fn insert_at(pos: usize, len: usize) -> ScalarChange {
        ScalarChange {
            start: pos,
            end: pos,
            replacement_len: len,
        }
    }

    #[test]
    fn alg__gravity__table_matches_design__unit__spec() {
        let block = block_gravity(&BlockKind::Paragraph);
        assert_eq!(block.start, Affinity::Left);
        assert_eq!(block.end, Affinity::Right);
        let strong = inline_gravity(&InlineKind::Strong);
        assert_eq!(strong.start, Affinity::Left);
        assert_eq!(strong.end, Affinity::Right);
        let link = inline_gravity(&InlineKind::Link {
            href: "https://example.invalid".into(),
        });
        assert_eq!(
            link.end,
            Affinity::Left,
            "link is the end-gravity exception"
        );
        let rule = block_gravity(&BlockKind::Rule);
        assert_eq!(rule.start, Affinity::Left);
        assert_eq!(rule.collapse, CollapsePolicy::RetainEmpty);
        let embed = block_gravity(&BlockKind::Embed {
            sidecar: EmbedSidecar {
                url: "https://example.invalid/x".into(),
                kind: EmbedKind::Image,
                alt: "x".into(),
            },
        });
        assert_eq!(embed.collapse, CollapsePolicy::RetainEmpty);
    }

    #[test]
    fn alg__gravity__block_start_insertion_belongs__unit__spec() {
        // Span [2,5); typing at 2 grows the span to include the new text:
        // the start stays, the end shifts.
        let span =
            BlockSpan::new(NodeId(1), BlockKind::Paragraph, ScalarPos(2), ScalarPos(5)).unwrap();
        let moved = transport_block(&span, &insert_at(2, 1));
        assert_eq!((moved.start.offset(), moved.end.offset()), (2, 6));
    }

    #[test]
    fn alg__gravity__block_end_insertion_belongs__unit__spec() {
        let span =
            BlockSpan::new(NodeId(1), BlockKind::Paragraph, ScalarPos(2), ScalarPos(5)).unwrap();
        let moved = transport_block(&span, &insert_at(5, 1));
        assert_eq!((moved.start.offset(), moved.end.offset()), (2, 6));
    }

    #[test]
    fn alg__gravity__inline_boundary_insertion_and_link_exception__unit__spec() {
        let strong = InlineSpan::new(InlineKind::Strong, ScalarPos(2), ScalarPos(5)).unwrap();
        let moved = transport_inline(&strong, &insert_at(2, 1)).unwrap();
        assert_eq!((moved.start.offset(), moved.end.offset()), (2, 6));
        let moved = transport_inline(&strong, &insert_at(5, 1)).unwrap();
        assert_eq!((moved.start.offset(), moved.end.offset()), (2, 6));
        // Link end = left: typing at the end does not extend the link.
        let link = InlineSpan::new(
            InlineKind::Link {
                href: "https://example.invalid".into(),
            },
            ScalarPos(2),
            ScalarPos(5),
        )
        .unwrap();
        let moved = transport_inline(&link, &insert_at(5, 1)).unwrap();
        assert_eq!((moved.start.offset(), moved.end.offset()), (2, 5));
        // ...but typing at its start does extend it (start = left).
        let moved = transport_inline(&link, &insert_at(2, 1)).unwrap();
        assert_eq!((moved.start.offset(), moved.end.offset()), (2, 6));
    }

    #[test]
    fn alg__gravity__zero_width_retained_as_point__unit__spec() {
        let rule = BlockSpan::new(NodeId(1), BlockKind::Rule, ScalarPos(3), ScalarPos(3)).unwrap();
        // Deletion covering the point: retained at the deletion start.
        let delete = ScalarChange {
            start: 1,
            end: 5,
            replacement_len: 0,
        };
        let moved = transport_block(&rule, &delete);
        assert_eq!((moved.start.offset(), moved.end.offset()), (1, 1));
        // Insertion at the point: gravity left keeps the point before it.
        let moved = transport_block(&rule, &insert_at(3, 2));
        assert_eq!((moved.start.offset(), moved.end.offset()), (3, 3));
    }

    #[test]
    fn alg__gravity__annotation_assignment_values__unit__spec() {
        let text = Text::from_str("ab界");
        let buffer = BufferId::new(1);
        let owner = ActorId::new(1);
        let span =
            BlockSpan::new(NodeId(7), BlockKind::Paragraph, ScalarPos(0), ScalarPos(3)).unwrap();
        let ann = block_annotation(
            &text,
            buffer,
            NamespaceId::new(1),
            AnnotationId::new(1),
            owner,
            &span,
        )
        .unwrap();
        assert_eq!(ann.start_affinity, Affinity::Left);
        assert_eq!(ann.end_affinity, Affinity::Right);
        assert_eq!(ann.collapse, CollapsePolicy::Evict);
        // Scalar [0,3) over "ab界" is bytes [0, 1+1+3).
        assert_eq!(ann.span.end().as_usize(), 5);
    }
}
