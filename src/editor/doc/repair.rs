//! Structure repair (design section 2.3).
//!
//! A raw `TextEdit` is transported first (gravity table, section 2.2) and
//! *then* repaired: repair takes the transported structure — which may
//! violate the invariants — and returns a `StructureDelta` that restores
//! them. Repair is defined against the state **immediately after each
//! Transaction** (the section 2.4 L2 proviso): edit sequences are never
//! composed into a single `Edit` before repair runs.
//!
//! The rule set is deliberately small, total over the cases the design
//! enumerates, and each rule is explainable in one sentence of the form
//! "that edit did X to the structure". The full list (this is the kill
//! criterion material of section 6.3 — see the lane report):
//!
//! - R1 `MergeOnTerminatorLoss`: "Deleting the terminator fused the two
//!   blocks, so the following block was merged into the preceding one
//!   (preceding kind and NodeId survive; the following NodeId is
//!   tombstoned)."
//! - R2 `RemoveCollapsedBlock`: "The edit emptied this block's span, so
//!   the block was removed (its NodeId is tombstoned) — in exactly the
//!   cases where removing it keeps the partition intact (the edit took a
//!   terminator with the body); a collapsed block whose terminator still
//!   stands in the text is kept as an empty block, and a zero-width block
//!   is never removed this way (it is retained as a point)."
//! - R3 `SplitInlineAtBlockBoundary`: "The edit made this inline span
//!   cross a block boundary, so the span was split at the boundary (an
//!   inline span never crosses a block)."
//! - R4 `EvictSidecarSpan`: "The edit deleted the whole body of this
//!   sidecar-carrying span (link / wikilink / ruby), so the span and its
//!   sidecar were evicted together."
//!
//! Anything repair cannot restore with these four rules is reported as
//! [`RepairError::Unrepairable`] rather than silently inventing a fifth
//! rule — that is the section 6.3 stop condition, surfaced as a value.

use super::coord::ScalarPos;
use super::node_id::NodeId;
use super::span::{BlockSpan, InlineSpan};
use super::value::{Doc, InvariantViolation};
use super::vocab::InlineKind;

/// One repair rule. The complete set has four members; the kill criterion
/// (design section 6.3) stops the design if this ever needs to exceed 12.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum RepairRule {
    MergeOnTerminatorLoss,
    RemoveCollapsedBlock,
    SplitInlineAtBlockBoundary,
    EvictSidecarSpan,
}

impl RepairRule {
    /// One-sentence explanation of the rule, in the form the kill
    /// criterion requires: "that edit did X to the structure".
    pub fn explain(self) -> &'static str {
        match self {
            RepairRule::MergeOnTerminatorLoss => {
                "deleting the terminator fused two blocks, so the following block was merged into the preceding one"
            }
            RepairRule::RemoveCollapsedBlock => {
                "the edit emptied the block's span, so the block was removed and its NodeId tombstoned"
            }
            RepairRule::SplitInlineAtBlockBoundary => {
                "the edit made an inline span cross a block boundary, so the span was split at the boundary"
            }
            RepairRule::EvictSidecarSpan => {
                "the edit deleted the whole body of a sidecar-carrying span, so the span was evicted with its sidecar"
            }
        }
    }

    pub fn all() -> [RepairRule; 4] {
        [
            RepairRule::MergeOnTerminatorLoss,
            RepairRule::RemoveCollapsedBlock,
            RepairRule::SplitInlineAtBlockBoundary,
            RepairRule::EvictSidecarSpan,
        ]
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RepairError {
    /// The transported structure violates an invariant none of the four
    /// rules restores. Reported, never papered over with a new rule.
    Unrepairable(InvariantViolation),
}

fn char_at(doc: &Doc, pos: usize) -> Option<char> {
    doc.text.chars().nth(pos)
}

fn block_by_id(doc: &Doc, id: NodeId) -> Option<&BlockSpan> {
    doc.structure.blocks.iter().find(|b| b.node == id)
}

/// The container that parents `b`, if any: the smallest container block
/// containing it. (Repair cannot use `Doc::parent_of` here: that relation
/// also treats a longer *leaf* span as a parent candidate, which would
/// hide a collapsed empty block sitting on its neighbour's boundary from
/// every sibling sequence — exactly the blocks R2 must see.)
fn parent_container<'a>(doc: &'a Doc, b: &BlockSpan) -> Option<&'a BlockSpan> {
    doc.structure
        .blocks
        .iter()
        .filter(|a| {
            a.node != b.node
                && a.kind.is_container()
                && a.contains(b)
                && ((a.start < b.start && b.end < a.end) || (a.start == b.start && a.end == b.end))
        })
        .min_by_key(|a| a.len())
}

/// All sibling sequences of the document: the top-level sequence plus, for
/// each container, its children sequence (ids in document order).
fn sibling_sequences(doc: &Doc) -> Vec<Vec<NodeId>> {
    let mut tops: Vec<&BlockSpan> = doc
        .structure
        .blocks
        .iter()
        .filter(|b| parent_container(doc, b).is_none())
        .collect();
    tops.sort_by_key(|b| (b.start, b.end));
    let mut seqs = vec![tops.iter().map(|b| b.node).collect::<Vec<_>>()];
    for c in &doc.structure.blocks {
        if c.kind.is_container() {
            let mut children: Vec<&BlockSpan> = doc
                .structure
                .blocks
                .iter()
                .filter(|b| parent_container(doc, b).map(|p| p.node) == Some(c.node))
                .collect();
            children.sort_by_key(|b| (b.start, b.end));
            seqs.push(children.iter().map(|b| b.node).collect());
        }
    }
    seqs
}

/// Repairs the transported `after` document (whose text is already final),
/// given the `before` document the edit started from (needed to tell a
/// block the edit *collapsed* from one that was always empty). Returns
/// the repaired document and the set of rules that fired.
pub fn repair(before: &Doc, after: Doc) -> Result<(Doc, Vec<RepairRule>), RepairError> {
    let mut doc = after;
    let mut fired: Vec<RepairRule> = Vec::new();
    let mut note = |rule: RepairRule| {
        if !fired.contains(&rule) {
            fired.push(rule);
        }
    };

    // Block-level rules, iterated to a fixed point (a merge can expose a
    // collapsed block and vice versa; each step strictly reduces the
    // block count, so this terminates).
    loop {
        let mut progressed = false;

        // R1: terminator loss fuses siblings.
        for seq in sibling_sequences(&doc) {
            let mut i = 0;
            while i + 1 < seq.len() {
                let (a_id, b_id) = (seq[i], seq[i + 1]);
                let Some(a) = block_by_id(&doc, a_id).cloned() else {
                    break;
                };
                let Some(b) = block_by_id(&doc, b_id).cloned() else {
                    break;
                };
                let fused = !a.kind.is_zero_width()
                    && !b.kind.is_zero_width()
                    && !a.is_empty()
                    && !b.is_empty()
                    && !a.kind.is_container()
                    && !b.kind.is_container()
                    && b.start.offset() == a.end.offset()
                    && char_at(&doc, a.end.offset()) != Some('\n');
                if fused {
                    // Preceding kind and NodeId survive; following is
                    // tombstoned (it lands in blocks_removed of the delta).
                    let merged_end = b.end;
                    let a_slot = doc
                        .structure
                        .blocks
                        .iter_mut()
                        .find(|x| x.node == a_id)
                        .expect("a exists");
                    a_slot.end = merged_end;
                    doc.structure.blocks.retain(|x| x.node != b_id);
                    note(RepairRule::MergeOnTerminatorLoss);
                    progressed = true;
                    // Do not advance i: the merged block may fuse again.
                } else {
                    i += 1;
                }
            }
        }

        // R2: a block this edit collapsed to empty is removed — but only
        // when removing it preserves the partition. Removing a block
        // whose terminator still stands in the text would orphan that
        // terminator (a structure delta cannot delete text), so in that
        // case the block stays as an empty block, which is valid. The
        // removal cases are exactly those where the edit deleted the
        // block's body together with a terminator: the following block
        // then starts where this block started (modulo the preceding
        // terminator), or this block was last and ends at the sequence
        // end with the preceding block ending there too.
        for seq in sibling_sequences(&doc) {
            let hi = seq
                .last()
                .and_then(|id| block_by_id(&doc, *id))
                .map(|b| b.end.offset())
                .unwrap_or(0);
            for (idx, id) in seq.iter().enumerate() {
                let Some(b) = block_by_id(&doc, *id).cloned() else {
                    continue;
                };
                if b.kind.is_zero_width() || !b.is_empty() {
                    continue;
                }
                let was_nonempty = before
                    .structure
                    .blocks
                    .iter()
                    .find(|x| x.node == *id)
                    .map(|x| !x.is_empty())
                    .unwrap_or(false);
                if !was_nonempty {
                    continue;
                }
                let prev = if idx == 0 {
                    None
                } else {
                    block_by_id(&doc, seq[idx - 1]).cloned()
                };
                let next = seq
                    .get(idx + 1)
                    .and_then(|n| block_by_id(&doc, *n))
                    .cloned();
                let preserves = match (&prev, &next) {
                    (None, Some(n)) => n.start.offset() == b.start.offset(),
                    (None, None) => true,
                    (Some(p), Some(n)) => {
                        if p.kind.is_zero_width() {
                            n.start.offset() == p.start.offset()
                        } else {
                            char_at(&doc, p.end.offset()) == Some('\n')
                                && n.start.offset() == p.end.offset() + 1
                        }
                    }
                    (Some(p), None) => {
                        p.kind.is_zero_width() && p.start.offset() == hi
                            || !p.kind.is_zero_width() && p.end.offset() == hi
                    }
                };
                if preserves {
                    doc.structure.blocks.retain(|x| x.node != *id);
                    note(RepairRule::RemoveCollapsedBlock);
                    progressed = true;
                }
            }
        }

        if !progressed {
            break;
        }
    }

    // R4: a sidecar-carrying inline span whose whole body was deleted is
    // evicted with its sidecar. (Transport may already have evicted it;
    // this catches spans retained as empty points.)
    let sidecar = |k: &InlineKind| {
        matches!(
            k,
            InlineKind::Link { .. } | InlineKind::Wikilink { .. } | InlineKind::Ruby { .. }
        )
    };
    if doc
        .structure
        .inlines
        .iter()
        .any(|s| s.is_empty() && sidecar(&s.kind))
    {
        doc.structure
            .inlines
            .retain(|s| !(s.is_empty() && sidecar(&s.kind)));
        note(RepairRule::EvictSidecarSpan);
    }

    // R3: an inline span that crosses a block boundary is split at the
    // boundary. Leaf ranges are the non-container blocks; a piece is the
    // intersection of the span with one leaf range.
    let leaves: Vec<(usize, usize)> = doc
        .structure
        .blocks
        .iter()
        .filter(|b| !b.kind.is_container())
        .map(|b| (b.start.offset(), b.end.offset()))
        .collect();
    let mut split_inlines: Vec<InlineSpan> = Vec::new();
    let mut any_split = false;
    for s in &doc.structure.inlines {
        let pieces: Vec<(usize, usize)> = leaves
            .iter()
            .map(|&(ls, le)| (s.start.offset().max(ls), s.end.offset().min(le)))
            .filter(|&(ps, pe)| ps < pe)
            .collect();
        if pieces.len() == 1 && pieces[0] == (s.start.offset(), s.end.offset()) {
            split_inlines.push(s.clone());
        } else {
            if !pieces.is_empty() {
                any_split = true;
            }
            for (ps, pe) in pieces {
                split_inlines.push(InlineSpan {
                    kind: s.kind.clone(),
                    start: ScalarPos(ps),
                    end: ScalarPos(pe),
                });
            }
        }
    }
    if any_split {
        doc.structure.inlines = split_inlines;
        note(RepairRule::SplitInlineAtBlockBoundary);
    }

    doc.validate().map_err(RepairError::Unrepairable)?;
    Ok((doc, fired))
}

#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod tests {
    use super::*;
    use crate::editor::doc::gravity;
    use crate::editor::doc::span::ScalarChange;
    use crate::editor::doc::value::{block, Meta, Structure};
    use crate::editor::doc::vocab::BlockKind;

    fn transported(doc: &Doc, change: ScalarChange, new_text: &str) -> Doc {
        Doc::new(
            new_text.to_string(),
            Structure {
                blocks: doc
                    .structure
                    .blocks
                    .iter()
                    .map(|b| gravity::transport_block(b, &change))
                    .collect(),
                inlines: doc
                    .structure
                    .inlines
                    .iter()
                    .filter_map(|s| gravity::transport_inline(s, &change))
                    .collect(),
            },
            Meta::default(),
        )
    }

    fn two_paras() -> Doc {
        Doc::new(
            "ab\ncd".to_string(),
            Structure {
                blocks: vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(2, BlockKind::Paragraph, 3, 5),
                ],
                inlines: vec![],
            },
            Meta::default(),
        )
    }

    #[test]
    fn alg__repair__terminator_loss_merges__unit__law() {
        let before = two_paras();
        let change = ScalarChange {
            start: 2,
            end: 3,
            replacement_len: 0,
        };
        let moved = transported(&before, change, "abcd");
        let (fixed, fired) = repair(&before, moved).unwrap();
        assert!(fired.contains(&RepairRule::MergeOnTerminatorLoss));
        assert_eq!(fixed.structure.blocks.len(), 1);
        assert_eq!(fixed.structure.blocks[0].node, NodeId(1));
        assert_eq!(
            (
                fixed.structure.blocks[0].start.offset(),
                fixed.structure.blocks[0].end.offset()
            ),
            (0, 4)
        );
        assert!(fixed.validate().is_ok());
    }

    #[test]
    fn alg__repair__collapsed_block_removed__unit__law() {
        let before = two_paras();
        // Delete "\ncd" (scalars 2..5): block 2's body together with the
        // terminator that separated it from block 1. Block 2 collapses to
        // an empty span at the end of the text and R2 removes it (the
        // preceding block then ends exactly at the text end).
        let change = ScalarChange {
            start: 2,
            end: 5,
            replacement_len: 0,
        };
        let moved = transported(&before, change, "ab");
        let (fixed, fired) = repair(&before, moved).unwrap();
        assert!(fired.contains(&RepairRule::RemoveCollapsedBlock));
        assert_eq!(fixed.structure.blocks.len(), 1);
        assert_eq!(fixed.structure.blocks[0].node, NodeId(1));
        assert!(fixed.validate().is_ok());
    }

    #[test]
    fn alg__repair__body_only_deletion_keeps_empty_block__unit__law() {
        let before = two_paras();
        // Delete only "cd" (scalars 3..5): block 2's terminator context
        // (the '\n' before it) still stands, and removing the block would
        // orphan it, so the block stays as a valid empty block.
        let change = ScalarChange {
            start: 3,
            end: 5,
            replacement_len: 0,
        };
        let moved = transported(&before, change, "ab\n");
        let (fixed, fired) = repair(&before, moved).unwrap();
        assert!(!fired.contains(&RepairRule::RemoveCollapsedBlock));
        assert_eq!(fixed.structure.blocks.len(), 2);
        assert!(fixed.validate().is_ok());
    }

    #[test]
    fn alg__repair__inline_crossing_split__unit__law() {
        // "ab\ncd" with a strong span that (after a terminator deletion is
        // *not* repaired by merging because we construct the crossing
        // directly) — instead: insert text so a span comes to straddle.
        // Direct construction: strong over [1,4) crosses the boundary.
        let before = Doc::new(
            "ab\ncd".to_string(),
            Structure {
                blocks: vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(2, BlockKind::Paragraph, 3, 5),
                ],
                inlines: vec![InlineSpan {
                    kind: InlineKind::Strong,
                    start: ScalarPos(1),
                    end: ScalarPos(4),
                }],
            },
            Meta::default(),
        );
        let (fixed, fired) = repair(&before, before.clone()).unwrap();
        assert!(fired.contains(&RepairRule::SplitInlineAtBlockBoundary));
        assert_eq!(fixed.structure.inlines.len(), 2);
        assert!(fixed.validate().is_ok());
    }

    #[test]
    fn alg__repair__sidecar_span_evicted__unit__law() {
        let before = Doc::new(
            "ab\ncd".to_string(),
            Structure {
                blocks: vec![
                    block(1, BlockKind::Paragraph, 0, 2),
                    block(2, BlockKind::Paragraph, 3, 5),
                ],
                inlines: vec![InlineSpan {
                    kind: InlineKind::Link {
                        href: "https://example.invalid".into(),
                    },
                    start: ScalarPos(0),
                    end: ScalarPos(2),
                }],
            },
            Meta::default(),
        );
        // Delete "ab": the link span collapses to an empty point at 0.
        let change = ScalarChange {
            start: 0,
            end: 2,
            replacement_len: 0,
        };
        let moved = transported(&before, change, "\ncd");
        // Block 1 also collapsed but is the first sibling: kept empty.
        let (fixed, fired) = repair(&before, moved).unwrap();
        assert!(fired.contains(&RepairRule::EvictSidecarSpan));
        assert!(fixed.structure.inlines.is_empty());
        assert!(fixed.validate().is_ok());
    }

    #[test]
    fn alg__repair__rules_explainable_and_within_budget__unit__spec() {
        for rule in RepairRule::all() {
            let text = rule.explain();
            assert!(!text.is_empty());
            assert!(!text.contains('.'), "one sentence, no periods: {text}");
        }
        assert_eq!(RepairRule::all().len(), 4, "kill criterion budget is 12");
    }
}
