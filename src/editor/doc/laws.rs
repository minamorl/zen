//! Random law suite for Phase 0 (the transport layer of P0-10, in the
//! SplitMix64 style of zen's existing law suites).
//!
//! Two layers, by the transport/repair boundary decision:
//! - **transport only** (this module): random documents and random plain
//!   text insertions / body-character deletions are transported, and the
//!   structural invariants are shown to survive *without any repair* — for
//!   edits that do not touch terminators. Terminator-touching edits are
//!   the repair layer's problem (see `super::span` for the negative law:
//!   transport alone leaves them invalid).
//! - transport + repair: a later lane (normalize / repair laws), not here.
//!
//! All seeds are fixed, so every run is reproducible.

use super::coord::ScalarPos;
use super::markdown::{committable, is_roundtrip_fixed_point};
use super::project::{flatten, joined_leaf_bodies, tree};
use super::span::{transport_block_span, transport_inline_span, InlineSpan, ScalarChange};
use super::value::{Doc, Meta, Structure};
use super::vocab::{BlockKind, InlineKind};
use crate::editor::test_support::Rng;

const FRAGMENTS: &[&str] = &["a", "xy", "界", "😀", "日本", " word ", "z"];

fn random_doc(rng: &mut Rng) -> Doc {
    let block_count = rng.gen_range(1..6);
    let mut text = String::new();
    let mut blocks = Vec::new();
    let mut inlines = Vec::new();
    let mut cursor = 0usize;
    for (index, next_id) in (0..block_count).zip(1u64..) {
        if index > 0 {
            text.push('\n');
            cursor += 1;
        }
        let start = cursor;
        let frag_count = rng.gen_range(1..6);
        let mut body = String::new();
        for _ in 0..frag_count {
            body.push_str(rng.choose(FRAGMENTS).expect("fragments nonempty"));
        }
        let body_len = body.chars().count();
        text.push_str(&body);
        cursor += body_len;
        let kind = if rng.gen_bool() {
            BlockKind::Heading {
                level: rng.gen_range(1..4) as u8,
            }
        } else {
            BlockKind::Paragraph
        };
        blocks.push(super::value::block(next_id, kind, start, cursor));
        // At most one inline span per block, over a scalar subrange, so the
        // generated document stays inside the canonical (fixed-point) set.
        if body_len >= 2 && rng.gen_bool() {
            let s = rng.gen_range(0..body_len - 1);
            let e = rng.gen_range(s + 1..body_len + 1);
            let kind = if rng.gen_bool() {
                InlineKind::Strong
            } else {
                InlineKind::Link {
                    href: "https://example.invalid".to_string(),
                }
            };
            inlines.push(InlineSpan {
                kind,
                start: ScalarPos(start + s),
                end: ScalarPos(start + e),
            });
        }
    }
    Doc::new(text, Structure { blocks, inlines }, Meta::default())
}

fn insert_scalar(text: &str, pos: usize, c: char) -> String {
    let mut out: String = text.chars().take(pos).collect();
    out.push(c);
    out.extend(text.chars().skip(pos));
    out
}

fn delete_scalar(text: &str, pos: usize) -> String {
    text.chars()
        .enumerate()
        .filter(|(i, _)| *i != pos)
        .map(|(_, c)| c)
        .collect()
}

fn transported(doc: &Doc, change: ScalarChange, new_text: String) -> Doc {
    Doc::new(
        new_text,
        Structure {
            blocks: doc
                .structure
                .blocks
                .iter()
                .map(|b| transport_block_span(b, &change))
                .collect(),
            inlines: doc
                .structure
                .inlines
                .iter()
                .map(|s| transport_inline_span(s, &change))
                .collect(),
        },
        Meta::default(),
    )
}

#[test]
fn random_docs_satisfy_phase0_laws() {
    let mut rng = Rng::new(0xD0C1_A17E_2026_1220);
    for _ in 0..200 {
        let doc = random_doc(&mut rng);
        // Invariants and projections (F4, F5, F6).
        assert!(doc.validate().is_ok(), "invalid generated doc: {doc:?}");
        assert_eq!(flatten(&doc), doc.text);
        assert_eq!(joined_leaf_bodies(&doc), doc.text);
        let first = tree(&doc);
        assert_eq!(first, tree(&doc), "tree derivation must be unique");
        let leaf_ids: Vec<_> = first.leaves_in_order().iter().map(|l| l.node).collect();
        let mut expected: Vec<_> = doc
            .structure
            .blocks
            .iter()
            .filter(|b| doc.is_leaf_block(b))
            .map(|b| Some(b.node))
            .collect();
        expected.sort_by_key(|id| id.map(|n| n.0));
        // Document order for generated docs is id order (ids are allocated
        // sequentially in document order by the generator).
        assert_eq!(leaf_ids, expected);
        // Round-trip fixed point (commit invariant).
        assert!(
            is_roundtrip_fixed_point(&doc),
            "generated doc is not a fixed point: {doc:?} -> {:?}",
            super::markdown::to_markdown(&doc)
        );
        assert!(committable(&doc));
    }
}

#[test]
fn random_insertions_transport_without_repair() {
    let mut rng = Rng::new(0x7EA5_2026_1220_0001);
    for _ in 0..200 {
        let doc = random_doc(&mut rng);
        let len = doc.scalar_len();
        let pos = rng.gen_range(0..len + 1);
        let change = ScalarChange {
            start: pos,
            end: pos,
            replacement_len: 1,
        };
        let moved = transported(&doc, change, insert_scalar(&doc.text, pos, 'Z'));
        assert!(
            moved.validate().is_ok(),
            "insertion at {pos} broke invariants without repair: {doc:?} -> {moved:?}"
        );
        assert_eq!(moved.scalar_len(), len + 1);
    }
}

#[test]
fn random_body_deletions_transport_without_repair() {
    let mut rng = Rng::new(0xDE1E_7E20_2612_2000);
    for _ in 0..200 {
        let doc = random_doc(&mut rng);
        // Pick a scalar position inside some block body (never a
        // terminator, which is the repair layer's territory).
        let bodies: Vec<(usize, usize)> = doc
            .structure
            .blocks
            .iter()
            .map(|b| (b.start.offset(), b.end.offset()))
            .filter(|(s, e)| e > s)
            .collect();
        let Some(&(bs, be)) = rng.choose(&bodies) else {
            continue;
        };
        let pos = rng.gen_range(bs..be);
        let change = ScalarChange {
            start: pos,
            end: pos + 1,
            replacement_len: 0,
        };
        let moved = transported(&doc, change, delete_scalar(&doc.text, pos));
        assert!(
            moved.validate().is_ok(),
            "body deletion at {pos} broke invariants without repair: {doc:?} -> {moved:?}"
        );
    }
}
