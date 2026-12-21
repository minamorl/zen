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
//! `flatten` / `tree`, and the law suites. The transport/repair boundary
//! is fixed in [`span`].
//!
//! Phase 1 (lane E1) adds: the gravity assignment table (P0-07,
//! [`gravity`]), the normalization pass (P0-08, [`normalize`]), the DocOp
//! compiler and single value-only commit entry point ([`apply`]),
//! structure repair ([`repair`]), structure deltas ([`delta`]) and the
//! structure journal with structural selective undo ([`journal`]). The
//! full Markdown importer/exporter (Phase 2) is later work.
//!
//! Lane E2 adds the state layer on top: the selection as gravity-carrying
//! marks on `DocState` ([`selection`]) with its transport laws, and the
//! bundled undo/redo wiring that ties the text transaction, the
//! structure journal and the selection snapshots into a single undoable
//! step ([`history`]).
//!
//! The hooks lane adds the plan-stage value transforms ([`hooks`]): the
//! value-level adaptation of Emacs abnormal hooks / filter advice.
//! Named pure `Op -> Result<Op, _>` values, registered on the state and
//! folded over the operation at the single plan stage of
//! [`apply::apply`], before compilation. No `:around` wrapping, no
//! post-commit mutation, no post hooks (observation stays with the
//! subscription layer).

pub mod apply;
pub mod coord;
pub mod delta;
pub mod gravity;
pub mod history;
pub mod hooks;
pub mod journal;
pub mod markdown;
pub mod node_id;
pub mod normalize;
pub mod project;
pub mod repair;
pub mod selection;
pub mod span;
pub mod value;
pub mod vocab;

#[cfg(test)]
mod laws;
#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod laws_e2;
#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod laws_hooks;
#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod laws_phase1;
