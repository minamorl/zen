//! Projections (P0-05, P0-06): `flatten` and `tree`.
//!
//! - `flatten: Doc -> Text` is lossless by definition: the plain text is a
//!   component of the document itself. Equivalently, joining the leaf block
//!   bodies with `\n` terminators reproduces the text exactly (this is the
//!   partition invariant, checked by the validator and re-asserted by the
//!   law tests).
//! - `tree: Structure -> NodeTree` derives the block tree from the laminar
//!   span family. The tree is a view, never stored; deriving it twice from
//!   the same structure yields the same tree, and walking its leaves in
//!   order yields the blocks in document order. `tree` assumes a valid
//!   structure: it does not silently repair invalid input (callers run the
//!   validator first).

use super::coord::scalar_slice;
use super::node_id::NodeId;
use super::value::Doc;
use super::vocab::BlockKind;

/// `flatten(d)`: the document's plain text, exactly as stored.
pub fn flatten(doc: &Doc) -> &str {
    &doc.text
}

/// Leaf block bodies in document order.
pub fn leaf_bodies(doc: &Doc) -> Vec<&str> {
    let mut leaves: Vec<_> = doc
        .structure
        .blocks
        .iter()
        .filter(|b| doc.is_leaf_block(b) && !b.kind.is_zero_width())
        .collect();
    leaves.sort_by_key(|b| (b.start, b.end));
    leaves
        .iter()
        .map(|b| scalar_slice(&doc.text, b.start, b.end))
        .collect()
}

/// The leaf bodies joined by `\n` terminators. For a valid document this
/// equals `flatten(doc)` — the lossless direction of the partition law.
pub fn joined_leaf_bodies(doc: &Doc) -> String {
    leaf_bodies(doc).join("\n")
}

/// A node of the derived tree. The root is virtual (`node`/`kind` are
/// `None`); every other node corresponds to one block span.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeTree {
    pub node: Option<NodeId>,
    pub kind: Option<BlockKind>,
    pub start: usize,
    pub end: usize,
    pub children: Vec<NodeTree>,
}

impl NodeTree {
    /// Leaf blocks of this subtree, in document order.
    pub fn leaves_in_order(&self) -> Vec<&NodeTree> {
        if self.children.is_empty() {
            return if self.node.is_some() {
                vec![self]
            } else {
                vec![]
            };
        }
        self.children
            .iter()
            .flat_map(|c| c.leaves_in_order())
            .collect()
    }
}

/// Derives the block tree from a (valid) structure. Deterministic: sibling
/// order is by `(start, end)` and containment is resolved by the same
/// parent relation the validator uses.
pub fn tree(doc: &Doc) -> NodeTree {
    fn build(doc: &Doc, blocks: &[&super::span::BlockSpan]) -> Vec<NodeTree> {
        blocks
            .iter()
            .map(|block| NodeTree {
                node: Some(block.node),
                kind: Some(block.kind.clone()),
                start: block.start.offset(),
                end: block.end.offset(),
                children: build(doc, &doc.children_of(block)),
            })
            .collect()
    }
    NodeTree {
        node: None,
        kind: None,
        start: 0,
        end: doc.scalar_len(),
        children: build(doc, &doc.top_level_blocks()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::doc::value::{block, Meta, Structure};
    use crate::editor::doc::vocab::BlockKind;

    fn sample() -> Doc {
        // "# T" heading, quote with two paragraphs, list with two items.
        // text: "T\nab\ncd\ne\nf" — scalars:
        // heading [0,1), quote [2,7) { p [2,4), p [5,7) },
        // list [8,11) { item [8,9), item [10,11) }
        Doc::new(
            "T\nab\ncd\ne\nf".to_string(),
            Structure {
                blocks: vec![
                    block(1, BlockKind::Heading { level: 1 }, 0, 1),
                    block(2, BlockKind::Quote, 2, 7),
                    block(3, BlockKind::Paragraph, 2, 4),
                    block(4, BlockKind::Paragraph, 5, 7),
                    block(
                        5,
                        BlockKind::List {
                            ordered: false,
                            start: None,
                        },
                        8,
                        11,
                    ),
                    block(6, BlockKind::ListItem { level: 0 }, 8, 9),
                    block(7, BlockKind::ListItem { level: 0 }, 10, 11),
                ],
                inlines: vec![],
            },
            Meta::default(),
        )
    }

    #[test]
    fn flatten_is_lossless() {
        let doc = sample();
        assert!(doc.validate().is_ok());
        assert_eq!(flatten(&doc), doc.text);
        assert_eq!(joined_leaf_bodies(&doc), doc.text);
        assert_eq!(leaf_bodies(&doc), vec!["T", "ab", "cd", "e", "f"]);
    }

    #[test]
    fn tree_derivation_is_unique_and_order_preserving() {
        let doc = sample();
        let first = tree(&doc);
        let second = tree(&doc);
        assert_eq!(first, second, "tree derivation must be deterministic");

        let kinds: Vec<Option<BlockKind>> = first.children.iter().map(|c| c.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                Some(BlockKind::Heading { level: 1 }),
                Some(BlockKind::Quote),
                Some(BlockKind::List {
                    ordered: false,
                    start: None
                }),
            ]
        );
        // Quote children are the two paragraphs, in order.
        let quote = &first.children[1];
        assert_eq!(quote.children.len(), 2);
        assert_eq!(quote.children[0].node, Some(NodeId(3)));
        assert_eq!(quote.children[1].node, Some(NodeId(4)));
        // Leaves walked in order are the blocks in document order.
        let leaf_ids: Vec<Option<NodeId>> =
            first.leaves_in_order().iter().map(|l| l.node).collect();
        assert_eq!(
            leaf_ids,
            vec![
                Some(NodeId(1)),
                Some(NodeId(3)),
                Some(NodeId(4)),
                Some(NodeId(6)),
                Some(NodeId(7)),
            ]
        );
    }
}
