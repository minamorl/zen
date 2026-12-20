//! The document layer on top of zen (Phase 0: value types and laws, no UI).
//!
//! Canonical form is not a tree and not a Markdown string: a document is
//! `(Text, Structure, Meta)` — zen plain text in scalar coordinates, plus a
//! set of `NodeId`-carrying block spans (laminar) and per-kind inline span
//! sets over it. The tree is a derived view ([`project::tree`]); Markdown is
//! a projection pair ([`markdown::to_markdown`] / [`markdown::from_markdown`])
//! whose round-trip fixed points are exactly the committable documents
//! ([`markdown::committable`]).
//!
//! Phase 0 scope (P0-01..P0-06 plus the minimal Markdown core required by
//! the fixed-point commit invariant): coordinate boundary, vocabulary v1,
//! spans and NodeIds, the `Doc` value with its invariant validator,
//! `flatten` / `tree`, and the law suites. Gravity assignment (P0-07),
//! `normalize` (P0-08), DocOp compilation and structure repair (Phase 1),
//! and the full Markdown importer/exporter (Phase 2) are later work; the
//! transport/repair boundary is already fixed in [`span`].

pub mod coord;
pub mod markdown;
pub mod node_id;
pub mod project;
pub mod span;
pub mod value;
pub mod vocab;

#[cfg(test)]
mod laws;
