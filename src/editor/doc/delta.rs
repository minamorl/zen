//! `StructureDelta`: the structural difference between two document
//! values, and its application.
//!
//! A delta is a *value* (design section 4.1: the entry points take values,
//! never procedures). It records:
//! - at most one text replacement (the minimal window between the common
//!   prefix and the common suffix of the two texts), with both the removed
//!   and the inserted text, so the delta is invertible from itself alone;
//! - block spans added / removed / changed (matched by `NodeId`);
//! - inline spans added / removed (matched as a multiset of values).
//!
//! [`diff_docs`] computes the delta of any two documents, which is how the
//! DocOp compiler and the repair pass describe their results without
//! hand-tracking bookkeeping: the delta is *derived from the outcome*, so
//! it cannot disagree with the commit it describes. [`apply_delta`]
//! applies a delta to a document — the operation structural undo is built
//! from — by removing recorded spans, transporting the survivors through
//! the delta's (inverse) text replacement under the gravity table, and
//! then setting the recorded spans to their recorded values.

use super::coord::scalar_len;
use super::gravity;
use super::node_id::NodeId;
use super::span::{BlockSpan, InlineSpan, ScalarChange};
use super::value::{Doc, InvariantViolation};

/// One text replacement in scalar coordinates: replace the scalars of
/// `removed` starting at `start` with `inserted`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextDelta {
    pub start: usize,
    pub removed: String,
    pub inserted: String,
}

impl TextDelta {
    pub fn removed_len(&self) -> usize {
        scalar_len(&self.removed)
    }
    pub fn inserted_len(&self) -> usize {
        scalar_len(&self.inserted)
    }
    /// The `ScalarChange` this delta performs on the text it is applied to.
    pub fn as_change(&self) -> ScalarChange {
        ScalarChange {
            start: self.start,
            end: self.start + self.removed_len(),
            replacement_len: self.inserted_len(),
        }
    }
    pub fn inverse(&self) -> TextDelta {
        TextDelta {
            start: self.start,
            removed: self.inserted.clone(),
            inserted: self.removed.clone(),
        }
    }
}

/// The structural difference between two documents.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StructureDelta {
    pub text: Option<TextDelta>,
    pub blocks_added: Vec<BlockSpan>,
    pub blocks_removed: Vec<BlockSpan>,
    /// `(before, after)` pairs for spans that kept their `NodeId`.
    pub blocks_changed: Vec<(BlockSpan, BlockSpan)>,
    pub inlines_added: Vec<InlineSpan>,
    pub inlines_removed: Vec<InlineSpan>,
}

impl StructureDelta {
    pub fn is_empty(&self) -> bool {
        self.text.is_none()
            && self.blocks_added.is_empty()
            && self.blocks_removed.is_empty()
            && self.blocks_changed.is_empty()
            && self.inlines_added.is_empty()
            && self.inlines_removed.is_empty()
    }

    /// NodeIds retired by this delta (they become tombstones in the
    /// structure journal).
    pub fn tombstones(&self) -> Vec<NodeId> {
        self.blocks_removed.iter().map(|b| b.node).collect()
    }

    /// The exact inverse delta: applying it to the `after` document yields
    /// the `before` document.
    pub fn inverse(&self) -> StructureDelta {
        StructureDelta {
            text: self.text.as_ref().map(TextDelta::inverse),
            blocks_added: self.blocks_removed.clone(),
            blocks_removed: self.blocks_added.clone(),
            blocks_changed: self
                .blocks_changed
                .iter()
                .map(|(a, b)| (b.clone(), a.clone()))
                .collect(),
            inlines_added: self.inlines_removed.clone(),
            inlines_removed: self.inlines_added.clone(),
        }
    }
}

fn text_delta(before: &str, after: &str) -> Option<TextDelta> {
    if before == after {
        return None;
    }
    let b: Vec<char> = before.chars().collect();
    let a: Vec<char> = after.chars().collect();
    let mut prefix = 0;
    while prefix < b.len().min(a.len()) && b[prefix] == a[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (b.len() - prefix).min(a.len() - prefix)
        && b[b.len() - 1 - suffix] == a[a.len() - 1 - suffix]
    {
        suffix += 1;
    }
    Some(TextDelta {
        start: prefix,
        removed: b[prefix..b.len() - suffix].iter().collect(),
        inserted: a[prefix..a.len() - suffix].iter().collect(),
    })
}

fn multiset_diff<T: Clone + Eq>(before: &[T], after: &[T]) -> (Vec<T>, Vec<T>) {
    let mut remaining: Vec<T> = after.to_vec();
    let mut removed = Vec::new();
    for item in before {
        if let Some(pos) = remaining.iter().position(|x| x == item) {
            remaining.remove(pos);
        } else {
            removed.push(item.clone());
        }
    }
    (removed, remaining)
}

/// Computes the delta that turns `before` into `after`.
pub fn diff_docs(before: &Doc, after: &Doc) -> StructureDelta {
    let mut delta = StructureDelta {
        text: text_delta(&before.text, &after.text),
        ..Default::default()
    };
    for b in &before.structure.blocks {
        match after.structure.blocks.iter().find(|x| x.node == b.node) {
            None => delta.blocks_removed.push(b.clone()),
            Some(a) if a != b => delta.blocks_changed.push((b.clone(), a.clone())),
            _ => {}
        }
    }
    for a in &after.structure.blocks {
        if !before.structure.blocks.iter().any(|x| x.node == a.node) {
            delta.blocks_added.push(a.clone());
        }
    }
    let (removed, added) = multiset_diff(&before.structure.inlines, &after.structure.inlines);
    delta.inlines_removed = removed;
    delta.inlines_added = added;
    delta
}

/// Recorded spans are authoritative (lane E2 correction to step 2's
/// transport): gravity transport is a *typing* rule, and it can stretch
/// an unrecorded survivor over text that the delta's own recorded spans
/// claim. Two counterexamples, both from undoing deletions:
///
/// - deleting a following block and undoing it re-inserts `"\ncd"` at
///   the preceding block's end; right-gravity transport stretched the
///   preceding block over the restored text and the restored block
///   landed inside it;
/// - a text replacement spanning a block boundary (deleting `b\nc`
///   from `ab\ncd`, fusing the blocks into `ad`) leaves the preceding
///   block's span value unchanged, so the delta does not record it —
///   yet undoing the fusion must hand the suffix character back to the
///   restored block, which pure transport cannot know.
///
/// So after the recorded values are set (step 3), any *unrecorded* block
/// that overlaps a recorded block yields: it is trimmed to the recorded
/// block's boundary, stepping over the single terminator between
/// sibling blocks when there is one. A container survivor that wholly
/// contains the recorded block is not trimmed (the recorded block is
/// its child, legitimately inside it). Inline spans are not clamped:
/// they form no partition, so overlap is not by itself an error.
fn clamp_survivors_to_recorded(out: &mut Doc, delta: &StructureDelta) {
    let recorded: Vec<BlockSpan> = delta
        .blocks_added
        .iter()
        .cloned()
        .chain(delta.blocks_changed.iter().map(|(_, new)| new.clone()))
        .collect();
    if recorded.is_empty() {
        return;
    }
    let recorded_nodes: Vec<NodeId> = recorded.iter().map(|b| b.node).collect();
    let text: Vec<char> = out.text.chars().collect();
    // A few passes: trimming one survivor can only shrink it, so this
    // converges immediately in practice; the bound is a safeguard.
    for _ in 0..4 {
        let mut changed = false;
        for i in 0..out.structure.blocks.len() {
            let b = out.structure.blocks[i].clone();
            if recorded_nodes.contains(&b.node) {
                continue;
            }
            for r in &recorded {
                let overlaps =
                    b.start.offset() < r.end.offset() && r.start.offset() < b.end.offset();
                if !overlaps {
                    continue;
                }
                let contained_by_container = b.kind.is_container()
                    && b.start.offset() <= r.start.offset()
                    && r.end.offset() <= b.end.offset();
                if contained_by_container {
                    continue;
                }
                let mut nb = b.clone();
                if b.start.offset() <= r.start.offset() && b.end.offset() > r.start.offset() {
                    // Survivor reaches into the recorded block from the
                    // left: end it at the recorded block's start, minus
                    // the terminator that separates the two siblings.
                    let mut end = r.start.offset();
                    if end > b.start.offset() && end >= 1 && text.get(end - 1) == Some(&'\n') {
                        end -= 1;
                    }
                    nb.end = super::coord::ScalarPos(end);
                }
                if b.start.offset() >= r.start.offset() && b.start.offset() < r.end.offset() {
                    // Survivor starts inside the recorded block: start
                    // it after the recorded block, plus its terminator.
                    let mut start = r.end.offset();
                    if text.get(start) == Some(&'\n') {
                        start += 1;
                    }
                    nb.start = super::coord::ScalarPos(start);
                }
                if nb.start <= nb.end && nb != b {
                    out.structure.blocks[i] = nb;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// Gap filling (the second half of the lane E2 correction): gravity
/// transport can also *shrink* an unrecorded survivor so that text it
/// must own is left uncovered — deleting `b\nc` from `ab\ncd` clamps
/// the fused block's end to the deletion start, orphaning the suffix
/// character the fusion assigns to it. After the overlap clamp, walk
/// the leaf blocks in document order (containers add no characters of
/// their own, so the leaves plus their single terminators tile the
/// text in any valid document) and close every gap: a gap after a leaf
/// extends that leaf over the gap (up to the next leaf's terminator);
/// a gap before the first leaf pulls its start back. Container spans
/// are then refitted to their children. Both corrections are no-ops on
/// any candidate that already satisfies the partition invariant, so
/// they only ever move spans that transport left in an invalid state.
fn fill_partition_gaps(out: &mut Doc) {
    let text: Vec<char> = out.text.chars().collect();
    let len = text.len();
    let mut leaves: Vec<usize> = (0..out.structure.blocks.len())
        .filter(|&i| {
            let b = &out.structure.blocks[i];
            !b.kind.is_container() && !b.kind.is_zero_width() && out.is_leaf_block(b)
        })
        .collect();
    leaves.sort_by_key(|&i| {
        let b = &out.structure.blocks[i];
        (b.start.offset(), b.end.offset())
    });
    let mut cursor = 0usize;
    let mut prev: Option<usize> = None;
    for &i in &leaves {
        let b = out.structure.blocks[i].clone();
        if b.start.offset() > cursor {
            let is_terminator_gap =
                b.start.offset() == cursor + 1 && text.get(cursor) == Some(&'\n');
            if !is_terminator_gap {
                match prev {
                    Some(p) => {
                        let mut end = b.start.offset();
                        if end >= 1 && text.get(end - 1) == Some(&'\n') {
                            end -= 1;
                        }
                        if end > out.structure.blocks[p].end.offset() {
                            out.structure.blocks[p].end = super::coord::ScalarPos(end);
                        }
                    }
                    None => {
                        out.structure.blocks[i].start = super::coord::ScalarPos(cursor);
                    }
                }
            }
        }
        let b = &out.structure.blocks[i];
        cursor = cursor.max(b.end.offset());
        prev = Some(i);
    }
    if cursor < len {
        let is_trailing_terminator = cursor + 1 == len && text.get(cursor) == Some(&'\n');
        if !is_trailing_terminator {
            if let Some(p) = prev {
                out.structure.blocks[p].end = super::coord::ScalarPos(len);
            }
        }
    }
    // Refit container spans to their (possibly adjusted) children.
    let mut containers: Vec<usize> = (0..out.structure.blocks.len())
        .filter(|&i| out.structure.blocks[i].kind.is_container())
        .collect();
    containers.sort_by_key(|&i| std::cmp::Reverse(out.structure.blocks[i].len()));
    for _ in 0..2 {
        for &i in &containers {
            let container = out.structure.blocks[i].clone();
            let children = out.children_of(&container);
            if children.is_empty() {
                continue;
            }
            let start = children.iter().map(|c| c.start.offset()).min().unwrap();
            let end = children.iter().map(|c| c.end.offset()).max().unwrap();
            out.structure.blocks[i].start = super::coord::ScalarPos(start);
            out.structure.blocks[i].end = super::coord::ScalarPos(end);
        }
    }
}

/// Inline splitting (the third part of the lane E2 correction): the
/// same transport that stretches a survivor block can stretch a
/// survivor *inline* across a block boundary the delta restores —
/// undoing the deletion of a block re-inserts its text at the
/// preceding block's end, and a right-gravity inline end rides over
/// the restored boundary. Repair rule R3 states the invariant's
/// resolution (an inline span never crosses a block boundary; it is
/// split at the boundary), so the split is applied here too, followed
/// by the section 4.3 normalization, which merges the same-kind
/// duplicates the split can create against recorded spans. Both are
/// no-ops on already-valid, already-normalized documents — in
/// particular on every exact restoration of a committed state.
fn split_inlines_at_block_boundaries(out: &mut Doc) {
    let leaves: Vec<(usize, usize)> = out
        .structure
        .blocks
        .iter()
        .filter(|b| !b.kind.is_container())
        .map(|b| (b.start.offset(), b.end.offset()))
        .collect();
    let mut split: Vec<super::span::InlineSpan> = Vec::new();
    for s in &out.structure.inlines {
        let pieces: Vec<(usize, usize)> = leaves
            .iter()
            .map(|&(ls, le)| (s.start.offset().max(ls), s.end.offset().min(le)))
            .filter(|&(ps, pe)| ps < pe)
            .collect();
        if pieces.len() == 1 && pieces[0] == (s.start.offset(), s.end.offset()) {
            split.push(s.clone());
        } else {
            for (ps, pe) in pieces {
                split.push(super::span::InlineSpan {
                    kind: s.kind.clone(),
                    start: super::coord::ScalarPos(ps),
                    end: super::coord::ScalarPos(pe),
                });
            }
        }
    }
    out.structure.inlines = split;
    let (structure, _) = super::normalize::normalize_structure(&out.structure);
    out.structure = structure;
}

/// Why applying a delta failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeltaError {
    /// A span the delta expects to remove or change is not present.
    MissingSpan,
    /// The result does not satisfy the document invariants.
    Invariant(InvariantViolation),
}

/// Replaces the scalar range `[start, end)` of `text` with `replacement`.
pub fn splice_text(text: &str, start: usize, end: usize, replacement: &str) -> String {
    let mut out: String = text.chars().take(start).collect();
    out.push_str(replacement);
    out.extend(text.chars().skip(end));
    out
}

/// Applies a delta to a document. Removals are matched in the document's
/// current coordinates; the surviving spans are then transported through
/// the delta's text replacement under the gravity table (section 2.2);
/// finally the recorded changed/added spans are set to their recorded
/// values, which are expressed in post-replacement coordinates. The
/// result must validate.
pub fn apply_delta(doc: &Doc, delta: &StructureDelta) -> Result<Doc, DeltaError> {
    let mut out = doc.clone();

    // 1. Removals (current coordinates / identity).
    for b in &delta.blocks_removed {
        let pos = out
            .structure
            .blocks
            .iter()
            .position(|x| x.node == b.node)
            .ok_or(DeltaError::MissingSpan)?;
        out.structure.blocks.remove(pos);
    }
    for inl in &delta.inlines_removed {
        let pos = out
            .structure
            .inlines
            .iter()
            .position(|x| x == inl)
            .ok_or(DeltaError::MissingSpan)?;
        out.structure.inlines.remove(pos);
    }

    // 2. Text replacement + transport of the survivors.
    if let Some(text) = &delta.text {
        let change = text.as_change();
        out.structure.blocks = out
            .structure
            .blocks
            .iter()
            .map(|b| gravity::transport_block(b, &change))
            .collect();
        out.structure.inlines = out
            .structure
            .inlines
            .iter()
            .filter_map(|s| gravity::transport_inline(s, &change))
            .collect();
        out.text = splice_text(
            &out.text,
            text.start,
            text.start + text.removed_len(),
            &text.inserted,
        );
    }

    // 3. Recorded values (post-replacement coordinates).
    for (old, new) in &delta.blocks_changed {
        let slot = out
            .structure
            .blocks
            .iter_mut()
            .find(|x| x.node == old.node)
            .ok_or(DeltaError::MissingSpan)?;
        *slot = new.clone();
    }
    out.structure
        .blocks
        .extend(delta.blocks_added.iter().cloned());
    out.structure
        .inlines
        .extend(delta.inlines_added.iter().cloned());

    // 3.5. Recorded spans are authoritative: unrecorded survivors that
    // gravity transport stretched over recorded territory yield to the
    // recorded spans, and any text left uncovered by a shrunken
    // survivor is re-covered (see `clamp_survivors_to_recorded` and
    // `fill_partition_gaps`).
    clamp_survivors_to_recorded(&mut out, delta);
    fill_partition_gaps(&mut out);
    split_inlines_at_block_boundaries(&mut out);

    out.validate().map_err(DeltaError::Invariant)?;
    // Canonical span order (document order) so equal documents compare
    // equal regardless of the path that produced them.
    out.structure
        .blocks
        .sort_by_key(|b| (b.start.offset(), b.end.offset(), b.node.0));
    out.structure
        .inlines
        .sort_by_key(|s| (s.start.offset(), s.end.offset(), s.kind.discriminant()));
    Ok(out)
}

#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod tests {
    use super::*;
    use crate::editor::doc::value::{block, Meta, Structure};
    use crate::editor::doc::vocab::BlockKind;

    fn two_paragraphs() -> Doc {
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
    fn alg__delta__diff_apply_roundtrip_and_inverse__law__law() {
        let before = two_paragraphs();
        // Insert a terminator: split block 1 into [0,1) + [2,3).
        let after = Doc::new(
            "a\nb\ncd".to_string(),
            Structure {
                blocks: vec![
                    block(1, BlockKind::Paragraph, 0, 1),
                    block(3, BlockKind::Paragraph, 2, 3),
                    block(2, BlockKind::Paragraph, 4, 6),
                ],
                inlines: vec![],
            },
            Meta::default(),
        );
        let delta = diff_docs(&before, &after);
        assert_eq!(delta.blocks_added.len(), 1);
        assert_eq!(delta.blocks_added[0].node, NodeId(3));
        let applied = apply_delta(&before, &delta).unwrap();
        assert_eq!(applied.text, after.text);
        let mut got: Vec<_> = applied
            .structure
            .blocks
            .iter()
            .map(|b| (b.node, b.start.offset(), b.end.offset()))
            .collect();
        got.sort();
        let mut want: Vec<_> = after
            .structure
            .blocks
            .iter()
            .map(|b| (b.node, b.start.offset(), b.end.offset()))
            .collect();
        want.sort();
        assert_eq!(got, want);
        // And the inverse restores the original exactly.
        let restored = apply_delta(&after, &delta.inverse()).unwrap();
        assert_eq!(restored.text, before.text);
        assert_eq!(restored.structure.blocks.len(), 2);
    }

    #[test]
    fn alg__delta__undo_delete_of_following_block__law__law() {
        // Lane E2 counterexample: undoing the deletion of a following
        // block re-inserts "\ncd" exactly at the preceding block's end.
        // The preceding block is unrecorded in the delta and must keep
        // its span; the re-added block claims the inserted text.
        let after = two_paragraphs();
        let before = Doc::new(
            "ab".to_string(),
            Structure {
                blocks: vec![block(1, BlockKind::Paragraph, 0, 2)],
                inlines: vec![],
            },
            Meta::default(),
        );
        let deletion = diff_docs(&after, &before);
        let restored = apply_delta(&before, &deletion.inverse()).unwrap();
        assert_eq!(restored.text, after.text);
        let mut got: Vec<_> = restored
            .structure
            .blocks
            .iter()
            .map(|b| (b.node, b.start.offset(), b.end.offset()))
            .collect();
        got.sort();
        assert_eq!(got, vec![(NodeId(1), 0, 2), (NodeId(2), 3, 5)]);
    }

    #[test]
    fn alg__delta__undo_cross_boundary_fusion__law__law() {
        // Lane E2 counterexample: deleting "b\nc" from "ab\ncd" fuses
        // the blocks into "ad" and leaves the preceding block's span
        // value unchanged, so the delta does not record it. Undoing the
        // fusion must still hand the suffix character back to the
        // restored second block: the recorded span is authoritative
        // over the survivor's gravity transport.
        let before = two_paragraphs();
        let fused = Doc::new(
            "ad".to_string(),
            Structure {
                blocks: vec![block(1, BlockKind::Paragraph, 0, 2)],
                inlines: vec![],
            },
            Meta::default(),
        );
        let delta = diff_docs(&before, &fused);
        assert!(
            delta.blocks_changed.is_empty(),
            "the survivor is unrecorded"
        );
        let applied = apply_delta(&before, &delta).unwrap();
        assert_eq!(applied.text, "ad");
        let restored = apply_delta(&fused, &delta.inverse()).unwrap();
        assert_eq!(restored.text, before.text);
        let mut got: Vec<_> = restored
            .structure
            .blocks
            .iter()
            .map(|b| (b.node, b.start.offset(), b.end.offset()))
            .collect();
        got.sort();
        assert_eq!(got, vec![(NodeId(1), 0, 2), (NodeId(2), 3, 5)]);
    }
}
