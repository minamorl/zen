//! The document value type and its invariant validator (P0-04).
//!
//! Canonical form (design section 1.1): `Doc = (Text, Structure, Meta)`.
//! `Text` is zen plain text in scalar coordinates; the tree is never stored,
//! it is a derived view (see `super::project`).
//!
//! The partition invariant, stated precisely for nested blocks: consider
//! the sibling sequence at any level (the top level, or the children of one
//! container). The siblings' bodies, in order, joined by single `\n`
//! terminators reproduce exactly the text range the sequence covers. A
//! terminator is a real `\n` scalar in the text, owned by the preceding
//! sibling; the last sibling of a sequence has no terminator. A container's
//! span is exactly the range its children cover. Zero-width blocks occupy a
//! point on a sequence boundary and own no text and no terminator.

use super::coord::{scalar_len, ScalarPos};
use super::node_id::NodeId;
use super::span::{BlockSpan, InlineSpan};
use super::vocab::BlockKind;
use std::collections::HashSet;

/// Document metadata. Not part of the body text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Meta {
    pub title: Option<String>,
}

/// The structure half of a document: block spans and inline spans over the
/// plain text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Structure {
    pub blocks: Vec<BlockSpan>,
    pub inlines: Vec<InlineSpan>,
}

/// A document value. Construction is unchecked; [`Doc::validate`] is the
/// pure invariant check every law and the commit gate rely on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Doc {
    pub text: String,
    pub structure: Structure,
    pub meta: Meta,
}

/// One invariant violation. The validator returns the first violation found
/// in a deterministic check order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InvariantViolation {
    /// A span endpoint is inverted or past the end of the text.
    SpanOutOfBounds {
        node: Option<NodeId>,
    },
    DuplicateNodeId {
        node: NodeId,
    },
    InvalidHeadingLevel {
        node: NodeId,
        level: u8,
    },
    /// Zero-width kinds must have `start == end`, and no other block kind
    /// is distinguished by width — this fires when a zero-width kind has a
    /// positive width.
    ZeroWidthKindWithWidth {
        node: NodeId,
    },
    /// Two blocks partially overlap (neither disjoint nor nested).
    PartialBlockOverlap {
        a: NodeId,
        b: NodeId,
    },
    /// The sibling sequence does not exactly cover its range: a gap, an
    /// overlap of owned text, or a trailing terminator.
    PartitionMismatch {
        expected: usize,
        found: usize,
    },
    /// A non-final sibling is not followed by its `\n` terminator.
    MissingTerminator {
        node: NodeId,
    },
    ContainerWithoutChildren {
        node: NodeId,
    },
    ListChildNotItem {
        node: NodeId,
    },
    /// An inline span is not fully contained in one leaf block's body.
    InlineCrossesBlock {
        start: usize,
        end: usize,
    },
    /// An inline span sits inside a code block, which carries no inline
    /// structure.
    InlineInCodeBlock {
        start: usize,
        end: usize,
    },
    /// Two inline spans of the same kind overlap.
    InlineSameKindOverlap {
        start: usize,
        end: usize,
    },
}

impl Doc {
    pub fn new(text: String, structure: Structure, meta: Meta) -> Self {
        Self {
            text,
            structure,
            meta,
        }
    }

    pub fn scalar_len(&self) -> usize {
        scalar_len(&self.text)
    }

    fn char_at(&self, pos: usize) -> Option<char> {
        self.text.chars().nth(pos)
    }

    /// Parent relation derived from laminar nesting: `a` is a parent
    /// candidate for `b` when it contains `b` and is strictly "larger" —
    /// either a longer span, or, for equal spans, a container over a
    /// non-container (a quote wrapping exactly one paragraph).
    fn is_parent_candidate(a: &BlockSpan, b: &BlockSpan) -> bool {
        if a.node == b.node || !a.contains(b) {
            return false;
        }
        if b.kind.is_zero_width() {
            // A zero-width block sitting on another block's boundary belongs
            // to the sequence at that boundary, not to the block it touches:
            // it is parented only by a container it lies strictly inside
            // (or one it exactly spans).
            return a.kind.is_container()
                && ((a.start < b.start && b.end < a.end)
                    || (a.start == b.start && a.end == b.end));
        }
        a.len() > b.len() || (a.len() == b.len() && a.kind.is_container() && !b.kind.is_container())
    }

    fn parent_of<'a>(&'a self, block: &BlockSpan) -> Option<&'a BlockSpan> {
        self.structure
            .blocks
            .iter()
            .filter(|a| Self::is_parent_candidate(a, block))
            .min_by_key(|a| (a.len(), !a.kind.is_container()))
    }

    pub fn children_of<'a>(&'a self, block: &BlockSpan) -> Vec<&'a BlockSpan> {
        let mut children: Vec<&BlockSpan> = self
            .structure
            .blocks
            .iter()
            .filter(|b| self.parent_of(b).map(|p| p.node) == Some(block.node))
            .collect();
        children.sort_by_key(|b| (b.start, b.end));
        children
    }

    pub fn top_level_blocks(&self) -> Vec<&BlockSpan> {
        let mut tops: Vec<&BlockSpan> = self
            .structure
            .blocks
            .iter()
            .filter(|b| self.parent_of(b).is_none())
            .collect();
        tops.sort_by_key(|b| (b.start, b.end));
        tops
    }

    pub fn is_leaf_block(&self, block: &BlockSpan) -> bool {
        !self
            .structure
            .blocks
            .iter()
            .any(|b| Self::is_parent_candidate(block, b))
    }

    /// Checks all Phase 0 invariants: span bounds, NodeId uniqueness,
    /// heading levels, zero-width discipline, block laminarity, the
    /// partition invariant (recursively, per sibling sequence), container
    /// span agreement, and the inline rules (containment in one leaf block,
    /// no same-kind overlap, no inlines inside code blocks).
    pub fn validate(&self) -> Result<(), InvariantViolation> {
        let len = self.scalar_len();

        let mut seen: HashSet<NodeId> = HashSet::new();
        for block in &self.structure.blocks {
            if block.start > block.end || block.end.offset() > len {
                return Err(InvariantViolation::SpanOutOfBounds {
                    node: Some(block.node),
                });
            }
            if !seen.insert(block.node) {
                return Err(InvariantViolation::DuplicateNodeId { node: block.node });
            }
            if let BlockKind::Heading { level } = block.kind {
                if !(1..=6).contains(&level) {
                    return Err(InvariantViolation::InvalidHeadingLevel {
                        node: block.node,
                        level,
                    });
                }
            }
            if block.kind.is_zero_width() && !block.is_empty() {
                return Err(InvariantViolation::ZeroWidthKindWithWidth { node: block.node });
            }
        }

        // Laminarity: interior overlap only under containment.
        for (i, a) in self.structure.blocks.iter().enumerate() {
            for b in &self.structure.blocks[i + 1..] {
                if a.interior_overlaps(b) && !a.contains(b) && !b.contains(a) {
                    return Err(InvariantViolation::PartialBlockOverlap {
                        a: a.node,
                        b: b.node,
                    });
                }
            }
        }

        // Partition, recursively over sibling sequences.
        let tops: Vec<BlockSpan> = self.top_level_blocks().into_iter().cloned().collect();
        self.check_sequence(&tops, 0, len)?;

        // Inline rules.
        for span in &self.structure.inlines {
            if span.start > span.end || span.end.offset() > len {
                return Err(InvariantViolation::SpanOutOfBounds { node: None });
            }
            let host = self
                .structure
                .blocks
                .iter()
                .filter(|b| self.is_leaf_block(b))
                .find(|b| b.start <= span.start && span.end <= b.end);
            match host {
                None => {
                    return Err(InvariantViolation::InlineCrossesBlock {
                        start: span.start.offset(),
                        end: span.end.offset(),
                    })
                }
                Some(block) if matches!(block.kind, BlockKind::Code { .. }) => {
                    return Err(InvariantViolation::InlineInCodeBlock {
                        start: span.start.offset(),
                        end: span.end.offset(),
                    })
                }
                _ => {}
            }
        }
        for (i, a) in self.structure.inlines.iter().enumerate() {
            for b in &self.structure.inlines[i + 1..] {
                if a.kind.discriminant() == b.kind.discriminant()
                    && a.start.offset().max(b.start.offset()) < a.end.offset().min(b.end.offset())
                {
                    return Err(InvariantViolation::InlineSameKindOverlap {
                        start: b.start.offset(),
                        end: b.end.offset(),
                    });
                }
            }
        }
        Ok(())
    }

    fn check_sequence(
        &self,
        siblings: &[BlockSpan],
        lo: usize,
        hi: usize,
    ) -> Result<(), InvariantViolation> {
        if siblings.is_empty() {
            if lo != hi {
                return Err(InvariantViolation::PartitionMismatch {
                    expected: hi,
                    found: lo,
                });
            }
            return Ok(());
        }
        let mut cursor = lo;
        let last_index = siblings.len() - 1;
        for (i, sibling) in siblings.iter().enumerate() {
            let is_last = i == last_index;
            if sibling.kind.is_zero_width() {
                if sibling.start.offset() != cursor {
                    return Err(InvariantViolation::PartitionMismatch {
                        expected: cursor,
                        found: sibling.start.offset(),
                    });
                }
                continue;
            }
            if sibling.start.offset() != cursor {
                return Err(InvariantViolation::PartitionMismatch {
                    expected: cursor,
                    found: sibling.start.offset(),
                });
            }
            if sibling.kind.is_container() {
                let children: Vec<BlockSpan> =
                    self.children_of(sibling).into_iter().cloned().collect();
                if children.is_empty() {
                    return Err(InvariantViolation::ContainerWithoutChildren {
                        node: sibling.node,
                    });
                }
                if matches!(sibling.kind, BlockKind::List { .. })
                    && children
                        .iter()
                        .any(|c| !matches!(c.kind, BlockKind::ListItem { .. }))
                {
                    return Err(InvariantViolation::ListChildNotItem { node: sibling.node });
                }
                self.check_sequence(&children, sibling.start.offset(), sibling.end.offset())?;
            }
            if is_last {
                if sibling.end.offset() != hi {
                    return Err(InvariantViolation::PartitionMismatch {
                        expected: hi,
                        found: sibling.end.offset(),
                    });
                }
                cursor = sibling.end.offset();
            } else {
                if self.char_at(sibling.end.offset()) != Some('\n') {
                    return Err(InvariantViolation::MissingTerminator { node: sibling.node });
                }
                cursor = sibling.end.offset() + 1;
            }
        }
        if cursor != hi {
            return Err(InvariantViolation::PartitionMismatch {
                expected: hi,
                found: cursor,
            });
        }
        Ok(())
    }
}

/// Convenience constructor used by tests and the Markdown core: positions
/// are raw scalar offsets.
pub fn block(node: u64, kind: BlockKind, start: usize, end: usize) -> BlockSpan {
    BlockSpan {
        node: NodeId(node),
        kind,
        start: ScalarPos(start),
        end: ScalarPos(end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::doc::vocab::{EmbedKind, EmbedSidecar, InlineKind};

    fn doc(text: &str, blocks: Vec<BlockSpan>, inlines: Vec<InlineSpan>) -> Doc {
        Doc::new(
            text.to_string(),
            Structure { blocks, inlines },
            Meta::default(),
        )
    }

    fn inline(kind: InlineKind, start: usize, end: usize) -> InlineSpan {
        InlineSpan {
            kind,
            start: ScalarPos(start),
            end: ScalarPos(end),
        }
    }

    #[test]
    fn valid_corpus_passes() {
        // Two paragraphs.
        assert!(doc(
            "ab\ncd",
            vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Paragraph, 3, 5),
            ],
            vec![],
        )
        .validate()
        .is_ok());
        // Quote containing a paragraph (equal spans, container is parent).
        assert!(doc(
            "quoted",
            vec![
                block(1, BlockKind::Quote, 0, 6),
                block(2, BlockKind::Paragraph, 0, 6),
            ],
            vec![],
        )
        .validate()
        .is_ok());
        // List with level-nested items: "a\nb\nc", items at levels 0,1,0.
        assert!(doc(
            "a\nb\nc",
            vec![
                block(
                    1,
                    BlockKind::List {
                        ordered: false,
                        start: None
                    },
                    0,
                    5
                ),
                block(2, BlockKind::ListItem { level: 0 }, 0, 1),
                block(3, BlockKind::ListItem { level: 1 }, 2, 3),
                block(4, BlockKind::ListItem { level: 0 }, 4, 5),
            ],
            vec![],
        )
        .validate()
        .is_ok());
        // Partial overlap of *different* inline kinds is legitimate.
        assert!(doc(
            "abcde",
            vec![block(1, BlockKind::Paragraph, 0, 5)],
            vec![
                inline(InlineKind::Strong, 0, 3),
                inline(InlineKind::Emphasis, 2, 5),
            ],
        )
        .validate()
        .is_ok());
        // Zero-width rule and embed on a block boundary.
        assert!(doc(
            "ab\ncd",
            vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Rule, 3, 3),
                block(
                    3,
                    BlockKind::Embed {
                        sidecar: EmbedSidecar {
                            url: "https://example.invalid/x.png".into(),
                            kind: EmbedKind::Image,
                            alt: "x".into(),
                        },
                    },
                    3,
                    3,
                ),
                block(4, BlockKind::Paragraph, 3, 5),
            ],
            vec![],
        )
        .validate()
        .is_ok());
        // Empty document and empty paragraph.
        assert!(doc("", vec![], vec![]).validate().is_ok());
        assert!(doc("", vec![block(1, BlockKind::Paragraph, 0, 0)], vec![])
            .validate()
            .is_ok());
    }

    #[test]
    fn violation_corpus_is_detected() {
        // Partial block overlap.
        assert_eq!(
            doc(
                "abcdef",
                vec![
                    block(1, BlockKind::Paragraph, 0, 4),
                    block(2, BlockKind::Paragraph, 2, 6),
                ],
                vec![],
            )
            .validate(),
            Err(InvariantViolation::PartialBlockOverlap {
                a: NodeId(1),
                b: NodeId(2)
            })
        );
        // A character owned by no block (gap at scalar 2..3 is the
        // terminator of block 1; shifting block 2 leaves 'x' unowned).
        assert!(matches!(
            doc(
                "ab\nxcd",
                vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(2, BlockKind::Paragraph, 4, 6),
                ],
                vec![],
            )
            .validate(),
            Err(InvariantViolation::PartitionMismatch { .. })
        ));
        // A character owned twice: block 2 starts before block 1's
        // terminator.
        assert!(doc(
            "ab\ncd",
            vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Paragraph, 2, 5),
            ],
            vec![],
        )
        .validate()
        .is_err());
        // Terminator deleted: the following block is not preceded by '\n'.
        assert_eq!(
            doc(
                "abcd",
                vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(2, BlockKind::Paragraph, 2, 4),
                ],
                vec![],
            )
            .validate(),
            Err(InvariantViolation::MissingTerminator { node: NodeId(1) })
        );
        // Inline crossing a block boundary.
        assert!(matches!(
            doc(
                "ab\ncd",
                vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(2, BlockKind::Paragraph, 3, 5),
                ],
                vec![inline(InlineKind::Strong, 1, 4)],
            )
            .validate(),
            Err(InvariantViolation::InlineCrossesBlock { .. })
        ));
        // Same-kind inline overlap.
        assert!(matches!(
            doc(
                "abcde",
                vec![block(1, BlockKind::Paragraph, 0, 5)],
                vec![
                    inline(InlineKind::Strong, 0, 3),
                    inline(InlineKind::Strong, 2, 4),
                ],
            )
            .validate(),
            Err(InvariantViolation::InlineSameKindOverlap { .. })
        ));
        // Duplicate NodeId, bad heading level, zero-width kind with width.
        assert!(matches!(
            doc(
                "ab",
                vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(1, BlockKind::Paragraph, 0, 2),
                ],
                vec![],
            )
            .validate(),
            Err(InvariantViolation::DuplicateNodeId { .. })
        ));
        assert!(matches!(
            doc(
                "ab",
                vec![block(1, BlockKind::Heading { level: 7 }, 0, 2)],
                vec![],
            )
            .validate(),
            Err(InvariantViolation::InvalidHeadingLevel { .. })
        ));
        assert!(matches!(
            doc("ab", vec![block(1, BlockKind::Rule, 0, 1)], vec![],).validate(),
            Err(InvariantViolation::ZeroWidthKindWithWidth { .. })
        ));
    }
}
