//! Phase 1 law suite: DocOp compilation, structure repair, the structure
//! journal and structural selective undo, plus the exit-condition
//! model-based check (design section 6.1, Phase 1).
//!
//! The model-based check drives random mixed `TextEdit` / `DocOp`
//! sequences through two independent implementations of the same rules:
//!
//! - the real one: [`super::apply::apply`] (transport under the gravity
//!   table, repair R1–R4, normalization, journal);
//! - a naive reference model written from the design text only, operating
//!   on plain `(text, spans)` values with its own transport, repair and
//!   normalization code (this module, `mod model`).
//!
//! After every operation the two must agree exactly: same text, same
//! block spans (NodeId, kind, range), same inline spans. Seeds are fixed
//! (SplitMix64, via `crate::editor::test_support::Rng`), so failures
//! reproduce.

use super::apply::{apply, selective_undo, DocOp, DocState, Op, TextEdit};
use super::coord::ScalarPos;
use super::journal::JournalTxnId;
use super::node_id::NodeId;
use super::normalize::normalize_doc;
use super::repair::RepairRule;
use super::span::{BlockSpan, InlineSpan};
use super::value::{block, Doc, Meta, Structure};
use super::vocab::{BlockKind, InlineKind};
use crate::editor::test_support::Rng;

// ---------------------------------------------------------------------
// Canonical comparison helpers.

/// Canonical form for cross-implementation comparison: text, block
/// spans as `(id, kind, start, end)` sorted, inline spans as
/// `(kind, start, end)` sorted.
type Canon = (
    String,
    Vec<(u64, String, usize, usize)>,
    Vec<(String, usize, usize)>,
);

fn canon(doc: &Doc) -> Canon {
    let mut blocks: Vec<_> = doc
        .structure
        .blocks
        .iter()
        .map(|b| {
            (
                b.node.0,
                format!("{:?}", b.kind),
                b.start.offset(),
                b.end.offset(),
            )
        })
        .collect();
    blocks.sort();
    let mut inlines: Vec<_> = doc
        .structure
        .inlines
        .iter()
        .map(|s| (format!("{:?}", s.kind), s.start.offset(), s.end.offset()))
        .collect();
    inlines.sort();
    (doc.text.clone(), blocks, inlines)
}

fn doc_from_model(m: &model::Model) -> Doc {
    Doc::new(
        m.text.clone(),
        Structure {
            blocks: m.blocks.clone(),
            inlines: m.inlines.clone(),
        },
        Meta::default(),
    )
}

// ---------------------------------------------------------------------
// P0-08 random laws: normalize idempotence + totality over random
// inline sets.

#[test]
fn alg__normalize__idempotent_and_total_random__law__law() {
    let mut rng = Rng::new(0x000A_11CE_2026_1221);
    for _ in 0..300 {
        let mut doc = Doc::new(
            "abcdefghij".to_string(),
            Structure {
                blocks: vec![block(1, BlockKind::Paragraph, 0, 10)],
                inlines: vec![],
            },
            Meta::default(),
        );
        let count = rng.gen_range(0..5);
        for _ in 0..count {
            let s = rng.gen_range(0..10);
            let e = rng.gen_range(s..11);
            let kind = match rng.gen_range(0..5) {
                0 => InlineKind::Strong,
                1 => InlineKind::Emphasis,
                2 => InlineKind::Code,
                3 => InlineKind::Link {
                    href: format!("https://{}.invalid", rng.gen_range(0..2)),
                },
                _ => InlineKind::Ruby {
                    reading: "よみ".to_string(),
                },
            };
            doc.structure.inlines.push(InlineSpan {
                kind,
                start: ScalarPos(s),
                end: ScalarPos(e),
            });
        }
        let (once, _) = normalize_doc(&doc);
        let (twice, second) = normalize_doc(&once);
        assert_eq!(canon(&once), canon(&twice), "idempotence: {doc:?}");
        assert!(second.is_empty(), "second normalize must be a no-op");
        assert!(
            once.validate().is_ok(),
            "normalized doc must validate: {once:?} (from {doc:?})"
        );
    }
}

// ---------------------------------------------------------------------
// P0-11 + journal laws (J1, J2, J3).

fn three_paras() -> DocState {
    DocState::new(Doc::new(
        "aa\nbb\ncc".to_string(),
        Structure {
            blocks: vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Paragraph, 3, 5),
                block(3, BlockKind::Paragraph, 6, 8),
            ],
            inlines: vec![],
        },
        Meta::default(),
    ))
}

#[test]
fn alg__journal__undo_last_restores__law__law() {
    let ops = vec![
        Op::DocOp(DocOp::SplitBlock { at: 1 }),
        Op::DocOp(DocOp::SetMark {
            kind: InlineKind::Strong,
            start: 0,
            end: 1,
        }),
        Op::TextEdit(TextEdit {
            start: 2,
            end: 3,
            replacement: String::new(),
        }), // delete a terminator: repair merges
        Op::DocOp(DocOp::MergeBlocks { id: NodeId(1) }),
        Op::DocOp(DocOp::InsertNode {
            after: Some(NodeId(3)),
            kind: BlockKind::Heading { level: 2 },
            text: "zz".to_string(),
        }),
        Op::DocOp(DocOp::DeleteNode { id: NodeId(3) }),
    ];
    let mut state = three_paras();
    for op in ops {
        let before = state.clone();
        let (next, txn) = apply(&state, op).unwrap();
        let (restored, _) = selective_undo(&next, txn.id).unwrap();
        assert_eq!(
            canon(&restored.doc),
            canon(&before.doc),
            "J1 failed for txn {:?}",
            txn.id
        );
        state = next;
    }
}

#[test]
fn alg__journal__selective_undo_disjoint_matches_replay__law__model() {
    let initial = three_paras();
    let op_a = Op::DocOp(DocOp::SetBlockKind {
        id: NodeId(1),
        kind: BlockKind::Heading { level: 1 },
    });
    let op_b = Op::DocOp(DocOp::SetBlockKind {
        id: NodeId(3),
        kind: BlockKind::Heading { level: 3 },
    });
    let (after_a, txn_a) = apply(&initial, op_a).unwrap();
    let (after_ab, _) = apply(&after_a, op_b.clone()).unwrap();
    assert!(
        after_ab.journal.later_entries_disjoint(txn_a.id),
        "precondition of J2 should hold for disjoint ops"
    );
    let (undone, _) = selective_undo(&after_ab, txn_a.id).unwrap();
    let (replay_b_only, _) = apply(&initial, op_b).unwrap();
    assert_eq!(canon(&undone.doc), canon(&replay_b_only.doc), "J2");
}

#[test]
fn alg__journal__tombstone_resurrected_by_undo__law__law() {
    let state = three_paras();
    let (after, txn) = apply(&state, Op::DocOp(DocOp::DeleteNode { id: NodeId(2) })).unwrap();
    assert_eq!(txn.delta.tombstones(), vec![NodeId(2)]);
    assert!(!after
        .doc
        .structure
        .blocks
        .iter()
        .any(|b| b.node == NodeId(2)));
    let (restored, _) = selective_undo(&after, txn.id).unwrap();
    let block2 = restored
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.node == NodeId(2))
        .expect("tombstoned node resurrects");
    assert_eq!((block2.start.offset(), block2.end.offset()), (3, 5));
    assert_eq!(canon(&restored.doc), canon(&state.doc), "J3/J1");
}

#[test]
fn alg__docop__split_inside_quote__unit__law() {
    // P0-11 inside a container: quote [0,6) over paragraph [0,6).
    let state = DocState::new(Doc::new(
        "quoted".to_string(),
        Structure {
            blocks: vec![
                block(1, BlockKind::Quote, 0, 6),
                block(2, BlockKind::Paragraph, 0, 6),
            ],
            inlines: vec![],
        },
        Meta::default(),
    ));
    let (state, _) = apply(&state, Op::DocOp(DocOp::SplitBlock { at: 3 })).unwrap();
    assert_eq!(state.doc.text, "quo\nted");
    assert!(state.doc.validate().is_ok());
    let quote = state
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.node == NodeId(1))
        .unwrap();
    assert_eq!((quote.start.offset(), quote.end.offset()), (0, 7));
    // First fragment inherits the paragraph's id (P0-11).
    let first = state
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.node == NodeId(2))
        .unwrap();
    assert_eq!((first.start.offset(), first.end.offset()), (0, 3));
}

#[test]
fn alg__repair__rule_count_within_kill_budget__unit__spec() {
    // Section 6.3: stop if repair needs more than 12 rules. This lane
    // implements exactly the four rules the design enumerates.
    assert_eq!(RepairRule::all().len(), 4);
    assert!(RepairRule::all().len() <= 12);
    for rule in RepairRule::all() {
        assert!(!rule.explain().is_empty());
    }
    let _ = JournalTxnId(0);
}

// ---------------------------------------------------------------------
// Exit condition: model-based check over random mixed sequences.

#[test]
fn alg__apply__mixed_sequences_match_reference__law__model() {
    let mut rng = Rng::new(0xE1E1_2026_1221);
    for trial in 0..60 {
        // Random flat document: 2..4 paragraph/heading blocks.
        let mut model = model::Model::new();
        let mut text = String::new();
        let block_count = rng.gen_range(2..5);
        for i in 0..block_count {
            if i > 0 {
                text.push('\n');
            }
            let body: String = (0..rng.gen_range(1..5))
                .map(|_| *rng.choose(&['a', 'b', 'c', 'x', '界']).unwrap())
                .collect();
            let start = text.chars().count();
            text.push_str(&body);
            let end = text.chars().count();
            let kind = if rng.gen_bool() {
                BlockKind::Heading {
                    level: rng.gen_range(1..3) as u8,
                }
            } else {
                BlockKind::Paragraph
            };
            model.blocks.push(BlockSpan {
                node: NodeId((i + 1) as u64),
                kind,
                start: ScalarPos(start),
                end: ScalarPos(end),
            });
        }
        model.text = text;
        model.next_id = (block_count + 1) as u64;
        let mut state = DocState::new(doc_from_model(&model));
        assert_eq!(canon(&state.doc), canon(&doc_from_model(&model)));

        let steps = rng.gen_range(4..14);
        let mut history: Vec<String> = Vec::new();
        for step in 0..steps {
            let op = gen_op(&mut rng, &model);
            let Some(op) = op else { continue };
            history.push(format!(
                "{op:?} => real {:?} | model {:?}",
                state.doc, model
            ));
            let result = apply(&state, op.clone());
            let model_result = model.apply(op.clone());
            match (result, model_result) {
                (Ok((next, _)), Ok(())) => {
                    assert_eq!(
                        canon(&next.doc),
                        canon(&doc_from_model(&model)),
                        "trial {trial} step {step} op {op:?}\nhistory:\n{}\nreal: {:?}\nmodel: {:?}",
                        history.join("\n"),
                        next.doc,
                        model
                    );
                    assert!(next.doc.validate().is_ok());
                    state = next;
                }
                (Err(e), Err(())) => {
                    // Both reject: state unchanged on the real side.
                    let _ = e;
                }
                (real, model_r) => {
                    panic!(
                        "trial {trial} step {step} op {op:?}: real={:?} model_ok={}",
                        real.map(|_| "ok"),
                        model_r.is_ok()
                    );
                }
            }
        }
    }
}

fn gen_op(rng: &mut Rng, m: &model::Model) -> Option<Op> {
    let len = m.text.chars().count();
    match rng.gen_range(0..9) {
        0 => {
            // Insert one char at a random position.
            let pos = rng.gen_range(0..len + 1);
            Some(Op::TextEdit(TextEdit {
                start: pos,
                end: pos,
                replacement: rng.choose(&["Z", "q", "界"]).unwrap().to_string(),
            }))
        }
        1 => {
            if len == 0 {
                return None;
            }
            let pos = rng.gen_range(0..len);
            let end = (pos + rng.gen_range(1..3)).min(len);
            Some(Op::TextEdit(TextEdit {
                start: pos,
                end,
                replacement: String::new(),
            }))
        }
        2 => {
            // Split a random block at an interior point.
            let candidates: Vec<usize> = m
                .blocks
                .iter()
                .filter(|b| b.end.offset() - b.start.offset() >= 2)
                .map(|b| rng.gen_range(b.start.offset() + 1..b.end.offset()))
                .collect();
            let at = *rng.choose(&candidates)?;
            Some(Op::DocOp(DocOp::SplitBlock { at }))
        }
        3 => {
            if m.blocks.len() < 2 {
                return None;
            }
            let idx = rng.gen_range(0..m.blocks.len() - 1);
            let sorted = m.sorted_blocks();
            Some(Op::DocOp(DocOp::MergeBlocks {
                id: sorted[idx].node,
            }))
        }
        4 => {
            let b = rng.choose(&m.blocks)?;
            let kind = if rng.gen_bool() {
                BlockKind::Paragraph
            } else {
                BlockKind::Heading {
                    level: rng.gen_range(1..4) as u8,
                }
            };
            Some(Op::DocOp(DocOp::SetBlockKind { id: b.node, kind }))
        }
        5 => {
            let b = rng.choose(&m.blocks)?;
            if b.is_empty() {
                return None;
            }
            let s = rng.gen_range(b.start.offset()..b.end.offset());
            let e = rng.gen_range(s + 1..b.end.offset() + 1);
            let kind = if rng.gen_bool() {
                InlineKind::Strong
            } else {
                InlineKind::Link {
                    href: "https://example.invalid".to_string(),
                }
            };
            Some(Op::DocOp(DocOp::SetMark {
                kind,
                start: s,
                end: e,
            }))
        }
        6 => {
            let b = rng.choose(&m.blocks)?;
            if b.is_empty() {
                return None;
            }
            let s = rng.gen_range(b.start.offset()..b.end.offset());
            let e = rng.gen_range(s + 1..b.end.offset() + 1);
            Some(Op::DocOp(DocOp::ClearMark {
                kind: InlineKind::Strong,
                start: s,
                end: e,
            }))
        }
        7 => {
            let b = rng.choose(&m.blocks)?;
            Some(Op::DocOp(DocOp::InsertNode {
                after: Some(b.node),
                kind: BlockKind::Paragraph,
                text: "ins".to_string(),
            }))
        }
        _ => {
            if m.blocks.len() < 2 {
                return None;
            }
            let b = rng.choose(&m.blocks)?;
            Some(Op::DocOp(DocOp::DeleteNode { id: b.node }))
        }
    }
}

// ---------------------------------------------------------------------
// The naive reference model: the same rules, written directly from the
// design text over plain values. Shares only the value types with the
// implementation under test.

mod model {
    use super::*;

    #[derive(Clone, Debug)]
    pub struct Model {
        pub text: String,
        pub blocks: Vec<BlockSpan>,
        pub inlines: Vec<InlineSpan>,
        pub next_id: u64,
    }

    impl Model {
        pub fn new() -> Self {
            Self {
                text: String::new(),
                blocks: vec![],
                inlines: vec![],
                next_id: 1,
            }
        }

        pub fn sorted_blocks(&self) -> Vec<BlockSpan> {
            let mut v = self.blocks.clone();
            v.sort_by_key(|b| (b.start.offset(), b.end.offset()));
            v
        }

        fn char_at(&self, pos: usize) -> Option<char> {
            self.text.chars().nth(pos)
        }

        fn splice(&mut self, start: usize, end: usize, replacement: &str) {
            let mut out: String = self.text.chars().take(start).collect();
            out.push_str(replacement);
            out.extend(self.text.chars().skip(end));
            self.text = out;
        }

        // Endpoint transport, from the gravity table (start left, end
        // right; link end left), written independently.
        fn endpoint(pos: usize, s: usize, e: usize, repl: usize, left: bool) -> usize {
            if s == e {
                if pos < s {
                    pos
                } else if pos > s {
                    pos + repl
                } else if left {
                    pos
                } else {
                    pos + repl
                }
            } else if pos < s {
                pos
            } else if pos > e {
                pos - (e - s) + repl
            } else if left {
                s
            } else {
                s + repl
            }
        }

        fn transport(&mut self, s: usize, e: usize, repl: usize) {
            for b in &mut self.blocks {
                let ns = Self::endpoint(b.start.offset(), s, e, repl, true);
                let ne = Self::endpoint(b.end.offset(), s, e, repl, false);
                b.start = ScalarPos(ns);
                b.end = ScalarPos(ne.max(ns));
            }
            for i in &mut self.inlines {
                // End affinity is "left" only for links; every other kind
                // has end affinity right.
                let end_is_left = matches!(i.kind, InlineKind::Link { .. });
                let ns = Self::endpoint(i.start.offset(), s, e, repl, true);
                let ne = Self::endpoint(i.end.offset(), s, e, repl, end_is_left);
                i.start = ScalarPos(ns);
                i.end = ScalarPos(ne);
            }
        }

        fn repair(&mut self, before: &Model) {
            loop {
                let sorted = self.sorted_blocks();
                let mut acted = false;
                // R1: fusion on terminator loss.
                for w in sorted.windows(2) {
                    let (a, b) = (&w[0], &w[1]);
                    if !a.is_empty()
                        && !b.is_empty()
                        && b.start.offset() == a.end.offset()
                        && self.char_at(a.end.offset()) != Some('\n')
                    {
                        let (aid, bend) = (a.node, b.end);
                        self.blocks.iter_mut().find(|x| x.node == aid).unwrap().end = bend;
                        self.blocks.retain(|x| x.node != b.node);
                        acted = true;
                        break;
                    }
                }
                if acted {
                    continue;
                }
                // R2: collapsed block removal when the partition survives.
                for (idx, b) in sorted.iter().enumerate() {
                    if !b.is_empty() {
                        continue;
                    }
                    let was = before
                        .blocks
                        .iter()
                        .find(|x| x.node == b.node)
                        .map(|x| !x.is_empty())
                        .unwrap_or(false);
                    if !was {
                        continue;
                    }
                    let prev = if idx == 0 {
                        None
                    } else {
                        Some(&sorted[idx - 1])
                    };
                    let next = sorted.get(idx + 1);
                    let preserves = match (prev, next) {
                        (None, Some(n)) => n.start.offset() == b.start.offset(),
                        (None, None) => true,
                        (Some(p), Some(n)) => {
                            self.char_at(p.end.offset()) == Some('\n')
                                && n.start.offset() == p.end.offset() + 1
                        }
                        (Some(p), None) => p.end.offset() == b.end.offset(),
                    };
                    if preserves {
                        let id = b.node;
                        self.blocks.retain(|x| x.node != id);
                        acted = true;
                        break;
                    }
                }
                if !acted {
                    break;
                }
            }
            // R4: sidecar spans whose body vanished are evicted.
            self.inlines.retain(|s| {
                !(s.is_empty()
                    && matches!(
                        s.kind,
                        InlineKind::Link { .. }
                            | InlineKind::Wikilink { .. }
                            | InlineKind::Ruby { .. }
                    ))
            });
            // R3: split inlines at block boundaries.
            let leaves: Vec<(usize, usize)> = self
                .blocks
                .iter()
                .map(|b| (b.start.offset(), b.end.offset()))
                .collect();
            let mut out = Vec::new();
            for s in &self.inlines {
                for &(ls, le) in &leaves {
                    let ps = s.start.offset().max(ls);
                    let pe = s.end.offset().min(le);
                    if ps < pe {
                        out.push(InlineSpan {
                            kind: s.kind.clone(),
                            start: ScalarPos(ps),
                            end: ScalarPos(pe),
                        });
                    }
                }
            }
            self.inlines = out;
        }

        fn normalize(&mut self) {
            // Drop empties; merge overlapping/adjacent identical spans;
            // trim later different-sidecar spans of the same kind.
            self.inlines.retain(|s| s.start < s.end);
            self.inlines
                .sort_by_key(|s| (s.kind.discriminant(), s.start.offset(), s.end.offset()));
            let mut out: Vec<InlineSpan> = Vec::new();
            for s in self.inlines.drain(..) {
                if let Some(m) = out
                    .iter_mut()
                    .rev()
                    .find(|m| m.kind.discriminant() == s.kind.discriminant())
                {
                    if s.start.offset() < m.end.offset() {
                        if m.kind == s.kind {
                            if s.end.offset() > m.end.offset() {
                                m.end = s.end;
                            }
                            continue;
                        } else {
                            let start = m.end.offset();
                            if start < s.end.offset() {
                                out.push(InlineSpan {
                                    kind: s.kind.clone(),
                                    start: ScalarPos(start),
                                    end: s.end,
                                });
                            }
                            continue;
                        }
                    } else if m.kind == s.kind && m.end.offset() == s.start.offset() {
                        m.end = s.end;
                        continue;
                    }
                }
                out.push(s);
            }
            out.sort_by_key(|s| (s.start.offset(), s.end.offset(), s.kind.discriminant()));
            self.inlines = out;
        }

        pub fn apply(&mut self, op: Op) -> Result<(), ()> {
            let before = self.clone();
            match op {
                Op::TextEdit(edit) => {
                    let len = self.text.chars().count();
                    if edit.start > edit.end || edit.end > len {
                        return Err(());
                    }
                    let repl = edit.replacement.chars().count();
                    self.splice(edit.start, edit.end, &edit.replacement);
                    self.transport(edit.start, edit.end, repl);
                    self.repair(&before);
                }
                Op::DocOp(DocOp::SplitBlock { at }) => {
                    let target = self
                        .blocks
                        .iter()
                        .find(|b| b.start.offset() < at && at < b.end.offset())
                        .cloned()
                        .ok_or(())?;
                    self.splice(at, at, "\n");
                    self.transport(at, at, 1);
                    self.blocks.retain(|b| b.node != target.node);
                    self.blocks.push(BlockSpan {
                        node: target.node,
                        kind: target.kind.clone(),
                        start: target.start,
                        end: ScalarPos(at),
                    });
                    let fresh = NodeId(self.next_id);
                    self.next_id += 1;
                    self.blocks.push(BlockSpan {
                        node: fresh,
                        kind: target.kind.clone(),
                        start: ScalarPos(at + 1),
                        end: ScalarPos(target.end.offset() + 1),
                    });
                    self.repair(&before);
                }
                Op::DocOp(DocOp::MergeBlocks { id }) => {
                    let sorted = self.sorted_blocks();
                    let idx = sorted.iter().position(|b| b.node == id).ok_or(())?;
                    let second = sorted.get(idx + 1).cloned().ok_or(())?;
                    let first = sorted[idx].clone();
                    let (s, e) = (first.end.offset(), first.end.offset() + 1);
                    self.splice(s, e, "");
                    self.transport(s, e, 0);
                    self.blocks.retain(|b| b.node != second.node);
                    self.blocks.iter_mut().find(|b| b.node == id).unwrap().end =
                        ScalarPos(second.end.offset() - 1);
                }
                Op::DocOp(DocOp::SetBlockKind { id, kind }) => {
                    let b = self.blocks.iter_mut().find(|b| b.node == id).ok_or(())?;
                    b.kind = kind;
                }
                Op::DocOp(DocOp::SetAttrs { .. }) => return Err(()),
                Op::DocOp(DocOp::InsertNode { after, kind, text }) => {
                    let anchor_id = after.ok_or(())?;
                    let sorted = self.sorted_blocks();
                    let idx = sorted.iter().position(|b| b.node == anchor_id).ok_or(())?;
                    let anchor = sorted[idx].clone();
                    let body_len = text.chars().count();
                    let (pos, inserted, span_start) = match sorted.get(idx + 1) {
                        Some(next) => (
                            next.start.offset(),
                            format!("{text}\n"),
                            next.start.offset(),
                        ),
                        None => (
                            anchor.end.offset(),
                            format!("\n{text}"),
                            anchor.end.offset() + 1,
                        ),
                    };
                    let shift = inserted.chars().count();
                    self.splice(pos, pos, &inserted);
                    for b in &mut self.blocks {
                        if b.start.offset() >= pos {
                            b.start = ScalarPos(b.start.offset() + shift);
                            b.end = ScalarPos(b.end.offset() + shift);
                        } else if b.end.offset() > pos {
                            b.end = ScalarPos(b.end.offset() + shift);
                        }
                    }
                    for i in &mut self.inlines {
                        if i.start.offset() >= pos {
                            i.start = ScalarPos(i.start.offset() + shift);
                            i.end = ScalarPos(i.end.offset() + shift);
                        } else if i.end.offset() > pos {
                            i.end = ScalarPos(i.end.offset() + shift);
                        }
                    }
                    let fresh = NodeId(self.next_id);
                    self.next_id += 1;
                    self.blocks.push(BlockSpan {
                        node: fresh,
                        kind,
                        start: ScalarPos(span_start),
                        end: ScalarPos(span_start + body_len),
                    });
                }
                Op::DocOp(DocOp::DeleteNode { id }) => {
                    let sorted = self.sorted_blocks();
                    let idx = sorted.iter().position(|b| b.node == id).ok_or(())?;
                    let target = sorted[idx].clone();
                    let (s, e) = if sorted.len() == 1 {
                        (target.start.offset(), target.end.offset())
                    } else if idx + 1 < sorted.len() {
                        (target.start.offset(), target.end.offset() + 1)
                    } else {
                        (target.start.offset() - 1, target.end.offset())
                    };
                    self.splice(s, e, "");
                    self.transport(s, e, 0);
                    self.blocks.retain(|b| b.node != id);
                }
                Op::DocOp(DocOp::SetMark { kind, start, end }) => {
                    let len = self.text.chars().count();
                    if start >= end || end > len {
                        return Err(());
                    }
                    // Must be contained in one block (the validator's rule,
                    // which the real side enforces at commit).
                    let contained = self
                        .blocks
                        .iter()
                        .any(|b| b.start.offset() <= start && end <= b.end.offset());
                    if !contained {
                        return Err(());
                    }
                    self.inlines.push(InlineSpan {
                        kind,
                        start: ScalarPos(start),
                        end: ScalarPos(end),
                    });
                }
                Op::DocOp(DocOp::ClearMark { kind, start, end }) => {
                    let disc = kind.discriminant();
                    let mut out = Vec::new();
                    for s in self.inlines.drain(..) {
                        if s.kind.discriminant() != disc
                            || s.end.offset() <= start
                            || s.start.offset() >= end
                        {
                            out.push(s);
                            continue;
                        }
                        if s.start.offset() < start {
                            out.push(InlineSpan {
                                kind: s.kind.clone(),
                                start: s.start,
                                end: ScalarPos(start),
                            });
                        }
                        if s.end.offset() > end {
                            out.push(InlineSpan {
                                kind: s.kind.clone(),
                                start: ScalarPos(end),
                                end: s.end,
                            });
                        }
                    }
                    self.inlines = out;
                }
            }
            self.normalize();
            // The real side rejects when the result is invalid; mirror by
            // validating the model document.
            let doc = Doc::new(
                self.text.clone(),
                Structure {
                    blocks: self.blocks.clone(),
                    inlines: self.inlines.clone(),
                },
                Meta::default(),
            );
            if doc.validate().is_err() {
                *self = before;
                return Err(());
            }
            Ok(())
        }
    }
}
