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
}
