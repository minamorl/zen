//! Node identity (P0-03).
//!
//! A `NodeId` is assigned once, when a node is created, and stays attached to
//! its span for as long as the span is transported. Ids are `u64` and
//! monotonically increasing within a document's allocator (the design left
//! "u64 monotonic or ULID" open; Phase 0 is single-process, so monotonic u64
//! is sufficient — see the lane report).
//!
//! Value-level identity rules (design section 1.1), whose journaling is a
//! Phase 1 concern:
//! - split: the first fragment inherits the original id, the second fragment
//!   receives a fresh id;
//! - merge: the preceding node's id survives, the following node's id is
//!   retired (a tombstone in the Phase 1 structure journal).

use std::fmt;

/// A stable node identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct NodeId(pub u64);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node#{}", self.0)
    }
}

/// Monotonic allocator. `allocate` never repeats an id and ids strictly
/// increase in allocation order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NodeIdAllocator {
    next: u64,
}

impl NodeIdAllocator {
    pub fn new() -> Self {
        Self { next: 1 }
    }

    /// An allocator that continues after `highest_seen` (e.g. when a
    /// document is loaded with existing ids).
    pub fn after(highest_seen: u64) -> Self {
        Self {
            next: highest_seen + 1,
        }
    }

    pub fn allocate(&mut self) -> NodeId {
        let id = NodeId(self.next);
        self.next += 1;
        id
    }

    pub fn peek(&self) -> NodeId {
        NodeId(self.next)
    }
}

/// The id outcome of splitting one node into two fragments, at the value
/// level: `(inherited, fresh)`.
pub fn split_ids(original: NodeId, allocator: &mut NodeIdAllocator) -> (NodeId, NodeId) {
    (original, allocator.allocate())
}

/// The id outcome of merging two adjacent nodes, at the value level: the
/// preceding id survives; the returned second element is the retired id.
pub fn merge_ids(preceding: NodeId, following: NodeId) -> (NodeId, NodeId) {
    (preceding, following)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn allocation_is_unique_and_monotonic() {
        let mut allocator = NodeIdAllocator::new();
        let ids: Vec<NodeId> = (0..10_000).map(|_| allocator.allocate()).collect();
        let unique: HashSet<NodeId> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn split_inherits_first_and_merge_keeps_preceding() {
        let mut allocator = NodeIdAllocator::new();
        let original = allocator.allocate();
        let (first, second) = split_ids(original, &mut allocator);
        assert_eq!(first, original);
        assert_ne!(second, original);
        let (survivor, retired) = merge_ids(first, second);
        assert_eq!(survivor, first);
        assert_eq!(retired, second);
    }
}
