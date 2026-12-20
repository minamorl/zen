//! Normalization (P0-08, design section 4.3).
//!
//! Where Lexical has node transforms — dirty-driven hooks, run to a fixed
//! point in no guaranteed order — this layer has a *normalization pass*: a
//! pure, total, deterministic function run inside the planner of every
//! commit. `normalize_structure` returns the normalized structure together
//! with the `StructureDelta` that describes the change.
//!
//! Rules (applied in this order, one pass):
//! - N1: empty inline spans are removed (this includes the design's "empty
//!   link span removal"; an empty span of any kind carries no content).
//! - N2: marks inside an inline `code` span do not apply: a mark fully
//!   inside a code span is removed, and a mark partially overlapping a
//!   code span is split so only the parts outside the code span remain.
//! - N3: same-kind inline overlaps are resolved: spans of the same kind
//!   *and* the same sidecar merge into their union (this also merges
//!   adjacent spans, the design's "隣接する同 kind・同 sidecar の結合");
//!   a span overlapping an earlier span of the same kind with a different
//!   sidecar is trimmed to start at the earlier span's end (and dropped
//!   if that empties it).
//!
//! Laws (fixed in the test suite below and in `laws_phase1`):
//! `normalize ∘ normalize = normalize` (idempotence), and the output of
//! `normalize` always passes the document validator's inline rules when
//! the input's spans are block-contained (totality, checked jointly with
//! the validator over the law corpus).

use super::coord::ScalarPos;
use super::delta::StructureDelta;
use super::span::InlineSpan;
use super::value::Structure;
use super::vocab::InlineKind;

fn span(kind: InlineKind, start: usize, end: usize) -> InlineSpan {
    InlineSpan {
        kind,
        start: ScalarPos(start),
        end: ScalarPos(end),
    }
}

/// Normalizes a structure. Pure and total: every input produces an output.
pub fn normalize_structure(input: &Structure) -> (Structure, StructureDelta) {
    let mut inlines: Vec<InlineSpan> = input.inlines.clone();

    // N1: empty spans carry nothing.
    inlines.retain(|s| s.start < s.end);

    // N2: code spans exclude other marks.
    let code_spans: Vec<(usize, usize)> = inlines
        .iter()
        .filter(|s| matches!(s.kind, InlineKind::Code))
        .map(|s| (s.start.offset(), s.end.offset()))
        .collect();
    if !code_spans.is_empty() {
        let mut out = Vec::new();
        for s in inlines {
            if matches!(s.kind, InlineKind::Code) {
                out.push(s);
                continue;
            }
            // Subtract every code span from this span, keeping the pieces
            // outside code (at most one cut per code span; code spans of
            // the same kind never overlap after N3 of a previous pass, and
            // for un-normalized input the subtraction is applied
            // sequentially, which is still deterministic).
            let mut pieces = vec![(s.start.offset(), s.end.offset())];
            for &(cs, ce) in &code_spans {
                let mut next = Vec::new();
                for (ps, pe) in pieces {
                    if ce <= ps || cs >= pe {
                        next.push((ps, pe));
                    } else {
                        if ps < cs {
                            next.push((ps, cs));
                        }
                        if ce < pe {
                            next.push((ce, pe));
                        }
                    }
                }
                pieces = next;
            }
            for (ps, pe) in pieces {
                if ps < pe {
                    out.push(span(s.kind.clone(), ps, pe));
                }
            }
        }
        inlines = out;
    }

    // N3: per-kind overlap resolution and merging.
    inlines.sort_by_key(|s| (s.kind.discriminant(), s.start.offset(), s.end.offset()));
    // Sorted by (discriminant, start), so spans of one kind are consecutive
    // and a single sweep with "the last emitted span of this kind" resolves
    // every overlap deterministically.
    let mut merged: Vec<InlineSpan> = Vec::new();
    for s in inlines {
        let last_same = merged
            .iter_mut()
            .rev()
            .find(|m| m.kind.discriminant() == s.kind.discriminant());
        match last_same {
            Some(m) if s.start.offset() < m.end.offset() => {
                if m.kind == s.kind {
                    // Same kind and sidecar, overlapping: union.
                    if s.end.offset() > m.end.offset() {
                        m.end = s.end;
                    }
                } else {
                    // Same kind, different sidecar: the earlier span wins;
                    // the later one is trimmed to start at its end (and
                    // dropped if that empties it). It cannot overlap any
                    // earlier span of the kind, since spans are sorted.
                    let start = m.end.offset();
                    if start < s.end.offset() {
                        merged.push(span(s.kind.clone(), start, s.end.offset()));
                    }
                }
            }
            Some(m) if m.kind == s.kind && m.end.offset() == s.start.offset() => {
                // Adjacent spans of identical kind+sidecar merge.
                m.end = s.end;
            }
            _ => merged.push(s),
        }
    }

    // Canonical order for the output value.
    merged.sort_by_key(|s| (s.start.offset(), s.end.offset(), s.kind.discriminant()));

    let mut out = input.clone();
    out.inlines = merged;

    // The delta is derived from the outcome (multiset difference), so it
    // cannot disagree with the returned structure.
    let (removed, added) = {
        let mut remaining: Vec<InlineSpan> = out.inlines.clone();
        let mut removed = Vec::new();
        for item in &input.inlines {
            if let Some(pos) = remaining.iter().position(|x| x == item) {
                remaining.remove(pos);
            } else {
                removed.push(item.clone());
            }
        }
        (removed, remaining)
    };
    let delta = StructureDelta {
        inlines_added: added,
        inlines_removed: removed,
        ..Default::default()
    };
    (out, delta)
}

/// Convenience form matching the design's signature shape:
/// `normalize(doc) -> (Doc, StructureDelta)` over the whole document value.
pub fn normalize_doc(doc: &super::value::Doc) -> (super::value::Doc, StructureDelta) {
    let (structure, delta) = normalize_structure(&doc.structure);
    let mut out = doc.clone();
    out.structure = structure;
    (out, delta)
}

#[cfg(test)]
#[allow(non_snake_case)] // test names follow the alg__ naming convention (design-test-system.md)
mod tests {
    use super::*;
    use crate::editor::doc::value::{block, Doc, Meta};
    use crate::editor::doc::vocab::BlockKind;

    fn doc_with(inlines: Vec<InlineSpan>) -> Doc {
        Doc::new(
            "abcdefgh".to_string(),
            Structure {
                blocks: vec![block(1, BlockKind::Paragraph, 0, 8)],
                inlines,
            },
            Meta::default(),
        )
    }

    #[test]
    fn alg__normalize__adjacent_merge_and_empty_drop__unit__law() {
        let doc = doc_with(vec![
            span(InlineKind::Strong, 0, 2),
            span(InlineKind::Strong, 2, 4),
            span(
                InlineKind::Link {
                    href: "https://example.invalid".into(),
                },
                5,
                5,
            ),
        ]);
        let (out, delta) = normalize_doc(&doc);
        assert_eq!(out.structure.inlines, vec![span(InlineKind::Strong, 0, 4)]);
        assert_eq!(delta.inlines_removed.len(), 3);
        assert_eq!(delta.inlines_added.len(), 1);
        assert!(out.validate().is_ok());
    }

    #[test]
    fn alg__normalize__code_span_excludes_marks__unit__law() {
        let doc = doc_with(vec![
            span(InlineKind::Code, 2, 5),
            span(InlineKind::Strong, 0, 8), // covers the code span: split
            span(InlineKind::Emphasis, 3, 4), // fully inside: removed
        ]);
        let (out, _) = normalize_doc(&doc);
        assert!(out
            .structure
            .inlines
            .contains(&span(InlineKind::Code, 2, 5)));
        assert!(out
            .structure
            .inlines
            .contains(&span(InlineKind::Strong, 0, 2)));
        assert!(out
            .structure
            .inlines
            .contains(&span(InlineKind::Strong, 5, 8)));
        assert!(!out
            .structure
            .inlines
            .iter()
            .any(|s| matches!(s.kind, InlineKind::Emphasis)));
        assert!(out.validate().is_ok());
    }

    #[test]
    fn alg__normalize__same_kind_different_sidecar_trims__unit__law() {
        let doc = doc_with(vec![
            span(
                InlineKind::Link {
                    href: "https://a.invalid".into(),
                },
                0,
                4,
            ),
            span(
                InlineKind::Link {
                    href: "https://b.invalid".into(),
                },
                2,
                6,
            ),
        ]);
        let (out, _) = normalize_doc(&doc);
        assert_eq!(
            out.structure.inlines,
            vec![
                span(
                    InlineKind::Link {
                        href: "https://a.invalid".into()
                    },
                    0,
                    4
                ),
                span(
                    InlineKind::Link {
                        href: "https://b.invalid".into()
                    },
                    4,
                    6
                ),
            ]
        );
        assert!(out.validate().is_ok());
    }

    #[test]
    fn alg__normalize__idempotent_on_corpus__law__law() {
        let cases: Vec<Vec<InlineSpan>> = vec![
            vec![],
            vec![
                span(InlineKind::Strong, 0, 3),
                span(InlineKind::Strong, 2, 5),
            ],
            vec![
                span(InlineKind::Code, 1, 6),
                span(InlineKind::Strong, 0, 8),
                span(InlineKind::Emphasis, 2, 3),
            ],
            vec![
                span(
                    InlineKind::Link {
                        href: "https://a.invalid".into(),
                    },
                    0,
                    4,
                ),
                span(
                    InlineKind::Link {
                        href: "https://b.invalid".into(),
                    },
                    3,
                    7,
                ),
                span(InlineKind::Strong, 6, 8),
            ],
        ];
        for inlines in cases {
            let doc = doc_with(inlines);
            let (once, _) = normalize_doc(&doc);
            let (twice, second_delta) = normalize_doc(&once);
            assert_eq!(once, twice, "normalize must be idempotent");
            assert!(
                second_delta.is_empty(),
                "second pass must be a no-op: {second_delta:?}"
            );
            assert!(once.validate().is_ok(), "normalized output must validate");
        }
    }
}
