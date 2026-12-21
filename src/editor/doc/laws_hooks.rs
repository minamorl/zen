//! Lane HOOK law suite: value-level adaptation of Emacs abnormal hooks /
//! filter advice at the Transaction plan stage (emacs-ideas-for-emerald
//! sections 2 and 3, adapted).
//!
//! Only *desirable* properties are pinned here (Shuji's law-writing
//! principle, 2026-12-21: pin the properties we actually want, never an
//! incidental current behaviour). Each law carries its one-line reason.
//! Deliberately NOT introduced, and therefore not tested for: `:around`
//! procedural wrapping, post-commit mutation, and post hooks (post-commit
//! observation is the existing subscription layer's job).

use super::apply::{apply, selective_undo, AttrPatch, DocError, DocOp, DocState, Op, TextEdit};
use super::hooks::TransformRejection;
use super::node_id::NodeId;
use super::selection::Selection;
use super::value::{block, Doc, Meta, Structure};
use super::vocab::BlockKind;

fn state_ab_cd() -> DocState {
    DocState::new(Doc::new(
        "ab\ncd".to_string(),
        Structure {
            blocks: vec![
                block(1, BlockKind::Paragraph, 0, 2),
                block(2, BlockKind::Paragraph, 3, 5),
            ],
            inlines: vec![],
        },
        Meta::default(),
    ))
}

fn insert(at: usize, text: &str) -> Op {
    Op::TextEdit(TextEdit {
        start: at,
        end: at,
        replacement: text.to_string(),
    })
}

// --- Example transforms (plain fn values; no captures, no state) ------

fn t_uppercase(op: Op) -> Result<Op, TransformRejection> {
    match op {
        Op::TextEdit(mut e) => {
            e.replacement = e.replacement.to_uppercase();
            Ok(Op::TextEdit(e))
        }
        other => Ok(other),
    }
}

fn t_append_a(op: Op) -> Result<Op, TransformRejection> {
    match op {
        Op::TextEdit(mut e) => {
            e.replacement.push('a');
            Ok(Op::TextEdit(e))
        }
        other => Ok(other),
    }
}

fn t_append_b(op: Op) -> Result<Op, TransformRejection> {
    match op {
        Op::TextEdit(mut e) => {
            e.replacement.push('b');
            Ok(Op::TextEdit(e))
        }
        other => Ok(other),
    }
}

fn t_reject(_op: Op) -> Result<Op, TransformRejection> {
    Err(TransformRejection("rejected by test transform".to_string()))
}

fn t_bump_heading(op: Op) -> Result<Op, TransformRejection> {
    match op {
        Op::DocOp(DocOp::SetAttrs {
            id,
            attrs: AttrPatch::HeadingLevel(n),
        }) => Ok(Op::DocOp(DocOp::SetAttrs {
            id,
            attrs: AttrPatch::HeadingLevel(n + 1),
        })),
        other => Ok(other),
    }
}

// ---------------------------------------------------------------------
// Law: a transformed edit commits exactly like the transformed value
// applied directly — journal, delta and document are indistinguishable.
// Reason: a transform is only a plan-stage rewrite of a value, so every
// existing law (transport / journal / undo) must keep speaking about
// the transformed Edit unchanged; that is what makes the extension
// point stay inside the algebra instead of beside it.
#[test]
fn alg__hooks__transformed_edit_commits_like_direct__law__unit() {
    let mut with = state_ab_cd();
    with.transforms.register("uppercase", t_uppercase).unwrap();
    let (via_transform, txn_t) = apply(&with, insert(5, "x")).unwrap();

    let plain = state_ab_cd();
    let (direct, txn_d) = apply(&plain, insert(5, "X")).unwrap();

    assert_eq!(via_transform.doc, direct.doc);
    assert_eq!(via_transform.doc.text, "ab\ncdX");
    assert_eq!(txn_t.delta, txn_d.delta);
    assert_eq!(via_transform.journal.len(), direct.journal.len());
    assert_eq!(via_transform.journal.len(), 1);
}

// Law: the transformed transaction still transports the selection
// through its recorded delta and still supports selective undo.
// Reason: selection transport and selective undo are stated over
// committed transactions; if a plan transform silently exempted its
// commits from them, hosts could not trust either mechanism.
#[test]
fn alg__hooks__transformed_txn_keeps_selection_transport_and_selective_undo__law__unit() {
    let mut state = state_ab_cd();
    state.set_selection(Selection::caret(5)).unwrap();
    state.transforms.register("append-a", t_append_a).unwrap();
    let (state, txn) = apply(&state, insert(5, "z")).unwrap();
    assert_eq!(state.doc.text, "ab\ncdza");
    // Caret (right gravity) is transported through the *transformed*
    // delta: two inserted scalars at 5 move it to 7.
    assert_eq!(state.selection.head.pos, 7);
    let (restored, _) = selective_undo(&state, txn.id).unwrap();
    assert_eq!(restored.doc, state_ab_cd().doc);
}

// Law: a transform returning Err aborts the transaction with the state
// completely unchanged and a typed error naming the transform.
// Reason: failure semantics — a rejected plan must be observationally
// identical to never having called apply, so callers can retry, fall
// back, or report without inspecting partial state.
#[test]
fn alg__hooks__err_transform_aborts_state_unchanged__law__unit() {
    let mut state = state_ab_cd();
    state.transforms.register("rejecter", t_reject).unwrap();
    let before = state.clone();
    let result = apply(&state, insert(0, "x"));
    assert_eq!(
        result.unwrap_err(),
        DocError::PlanTransform {
            transform: "rejecter".to_string(),
            reason: "rejected by test transform".to_string(),
        }
    );
    assert_eq!(
        state, before,
        "no doc, journal, history or selection change"
    );
    assert_eq!(state.journal.len(), 0);
}

// Law: composition is deterministic in registration order.
// Reason: two runs of the same host setup must produce the same
// document; an order that depended on hashing or timing would make
// commits irreproducible.
#[test]
fn alg__hooks__composition_follows_registration_order__law__unit() {
    let mut ab = state_ab_cd();
    ab.transforms.register("append-a", t_append_a).unwrap();
    ab.transforms.register("append-b", t_append_b).unwrap();
    let (ab, _) = apply(&ab, insert(5, "")).unwrap();
    assert_eq!(ab.doc.text, "ab\ncdab");

    let mut ba = state_ab_cd();
    ba.transforms.register("append-b", t_append_b).unwrap();
    ba.transforms.register("append-a", t_append_a).unwrap();
    let (ba, _) = apply(&ba, insert(5, "")).unwrap();
    assert_eq!(ba.doc.text, "ab\ncdba");
}

// Law: disabling by name removes exactly that transform's effect.
// Reason: a host must be able to switch one behaviour off (e.g. while
// debugging) without disturbing the rest of its setup — the value-level
// counterpart of Emacs' inspection-friendly hook variables.
#[test]
fn alg__hooks__disable_removes_only_that_transform__law__unit() {
    let mut state = state_ab_cd();
    state.transforms.register("append-a", t_append_a).unwrap();
    state.transforms.register("append-b", t_append_b).unwrap();
    assert!(state.transforms.disable("append-a"));
    let (state, _) = apply(&state, insert(5, "")).unwrap();
    assert_eq!(state.doc.text, "ab\ncdb");
    // Disabling an unknown name changes nothing.
    let mut state2 = state_ab_cd();
    state2.transforms.register("append-b", t_append_b).unwrap();
    assert!(!state2.transforms.disable("no-such-transform"));
    let (state2, _) = apply(&state2, insert(5, "")).unwrap();
    assert_eq!(state2.doc.text, "ab\ncdb");
}

// Law: enumeration reflects exactly what was registered, in order,
// including enabled state; duplicate names are rejected and change
// nothing.
// Reason: inspectability — tooling (describe-key style UIs, config
// dumps, tests) must be able to trust that the registry it reads is
// the registry that will run.
#[test]
fn alg__hooks__enumeration_matches_registration__law__unit() {
    let mut state = state_ab_cd();
    state.transforms.register("append-a", t_append_a).unwrap();
    state.transforms.register("rejecter", t_reject).unwrap();
    state.transforms.disable("rejecter");
    let entries = state.transforms.entries();
    let listed: Vec<(&str, bool)> = entries
        .iter()
        .map(|e| (e.name.as_str(), e.enabled))
        .collect();
    assert_eq!(listed, vec![("append-a", true), ("rejecter", false)]);
    // Duplicate registration is an error and leaves the registry as-is.
    assert!(state.transforms.register("append-a", t_append_b).is_err());
    let entries_after = state.transforms.entries();
    let listed_after: Vec<(&str, bool)> = entries_after
        .iter()
        .map(|e| (e.name.as_str(), e.enabled))
        .collect();
    assert_eq!(listed_after, listed);
}

// Law: an empty registry is the identity — apply behaves exactly as
// the pre-hook entry point, in state and in transaction.
// Reason: hosts that register nothing must get the existing algebra
// bit-for-bit; the extension point may not tax non-users.
#[test]
fn alg__hooks__empty_registry_is_identity__law__unit() {
    let state = state_ab_cd();
    let (via, txn_v) = apply(&state, insert(5, "x")).unwrap();
    assert_eq!(via.doc.text, "ab\ncdx");
    assert_eq!(txn_v.delta.text.as_ref().unwrap().inserted, "x");
    assert!(state.transforms.is_empty());
}

// Law: transforms apply to DocOp values as well as text edits.
// Reason: the plan stage sees the whole Op value; restricting hooks to
// text edits only would push structural automation back to procedural
// host code, which is exactly the back door this design closes.
#[test]
fn alg__hooks__transform_applies_to_docop_values__law__unit() {
    let mut state = state_ab_cd();
    let (s, _) = apply(
        &state,
        Op::DocOp(DocOp::SetBlockKind {
            id: NodeId(1),
            kind: BlockKind::Heading { level: 1 },
        }),
    )
    .unwrap();
    state = s;
    state
        .transforms
        .register("bump-heading", t_bump_heading)
        .unwrap();
    let (state, _) = apply(
        &state,
        Op::DocOp(DocOp::SetAttrs {
            id: NodeId(1),
            attrs: AttrPatch::HeadingLevel(2),
        }),
    )
    .unwrap();
    let b = state
        .doc
        .structure
        .blocks
        .iter()
        .find(|b| b.node == NodeId(1))
        .unwrap();
    assert_eq!(b.kind, BlockKind::Heading { level: 3 });
}
