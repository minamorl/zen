//! Position-attached annotations keyed by buffer, namespace, and identifier.
//!
//! Setting the same value twice is idempotent: map insertion replaces a value
//! with itself. Operations on distinct keys commute because each changes only
//! its own entry; the full tuple prevents collisions across buffers or
//! namespaces. Validation depends only on the unchanged catalog and value.
//!
//! Transport applies each stored endpoint affinity independently. A range is
//! kept as returned; a collapsed or inverted result is evicted under `Evict`.
//! Under `RetainEmpty`, a collapse stays at its common boundary and an
//! inversion becomes empty at the transported start boundary. In particular,
//! inverted endpoints are never sorted into a range containing inserted text.
//! Transport is atomic: an invalid replacement or endpoint leaves the store
//! unchanged, including when the selected buffer has no annotations.
//!
//! Two-layer policy (emacs-ideas-for-emerald.md section 6, adapted):
//! every annotation belongs to exactly one layer, fixed by its `layer`
//! field at construction. Content-layer annotations (document inline
//! spans and comments) are part of the text: [`AnnotationStore::yank_range`]
//! carries them with a copied range, rebased onto the fragment, and
//! [`AnnotationStore::insert_fragment`] plants them in a target buffer,
//! where they remain subject to transport. Presentation-layer annotations
//! (diagnostics, change signs, search highlights) belong to the buffer or
//! view and never appear in a yank fragment.

use std::collections::BTreeMap;
use std::fmt;

use crate::editor::edit::ids::{ActorId, BufferId};
use crate::editor::text::anchors::{
    Affinity, Anchor, AnchorError, ReplacementEffect, TransportedSpan,
};
use crate::editor::text::span::{ByteSpan, SpanError};
use crate::editor::text::utf8::{ByteOffset, Text};
use crate::editor::workspace::catalog::BufferCatalog;

/// Identifies an annotation namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct NamespaceId(u64);
impl NamespaceId {
    /// Creates an identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
    /// Returns its numeric value.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifies an annotation within a buffer and namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct AnnotationId(u64);
impl AnnotationId {
    /// Creates an identifier.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
    /// Returns its numeric value.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// The complete identity of an annotation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct AnnotationKey {
    /// Buffer containing the annotation.
    pub buffer: BufferId,
    /// Namespace containing the annotation.
    pub namespace: NamespaceId,
    /// Identifier within the buffer and namespace.
    pub id: AnnotationId,
}

/// Behavior when transported endpoints collapse or invert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollapsePolicy {
    /// Remove the annotation.
    Evict,
    /// Keep an empty span at the transported start boundary.
    RetainEmpty,
}

/// The two annotation layers (see the module-level policy).
///
/// The layer is part of an annotation's identity as a policy: it is chosen
/// explicitly at construction and never defaults, because whether an
/// annotation travels with copied text is a semantic decision only its
/// producer can make.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum AnnotationLayer {
    /// Part of the document text (inline spans, comments): travels with
    /// yanked text and stays subject to the transport law afterwards.
    Content,
    /// Belongs to the buffer or view (diagnostics, change signs, search
    /// highlights): never carried by a yank.
    Presentation,
}

/// A labeled, independently affined range owned by an actor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Annotation {
    /// Complete identity.
    pub key: AnnotationKey,
    /// Owning actor.
    pub owner: ActorId,
    /// Half-open range in the buffer text.
    pub span: ByteSpan,
    /// Affinity of the start endpoint.
    pub start_affinity: Affinity,
    /// Affinity of the end endpoint.
    pub end_affinity: Affinity,
    /// Rendering priority.
    pub priority: u32,
    /// Behavior after collapse or inversion.
    pub collapse: CollapsePolicy,
    /// Which layer this annotation belongs to; decides yank behaviour.
    pub layer: AnnotationLayer,
    /// Caller-defined label.
    pub label: String,
}

/// Annotation validation or transport failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AnnotationError {
    /// The buffer identifier has never been registered.
    UnknownBuffer(BufferId),
    /// The buffer was removed from the catalog.
    BufferClosed(BufferId),
    /// The span does not address the live text.
    InvalidSpan(SpanError),
    /// The replacement or an endpoint cannot be transported.
    Transport(AnchorError),
}
impl fmt::Display for AnnotationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownBuffer(id) => write!(f, "unknown buffer {id}"),
            Self::BufferClosed(id) => write!(f, "buffer {id} is closed"),
            Self::InvalidSpan(error) => write!(f, "invalid annotation span: {error}"),
            Self::Transport(error) => write!(f, "annotation transport failed: {error}"),
        }
    }
}
impl std::error::Error for AnnotationError {}

/// A deterministic collection of annotations.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AnnotationStore {
    entries: BTreeMap<AnnotationKey, Annotation>,
}
impl AnnotationStore {
    /// Creates an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a value after validating its buffer and span.
    ///
    /// Tombstoned buffers are distinguished from unknown identifiers. Both
    /// endpoints are revalidated against the current live text before the map
    /// is changed, so validation errors leave existing entries untouched.
    pub fn set(
        &mut self,
        catalog: &BufferCatalog,
        annotation: Annotation,
    ) -> Result<(), AnnotationError> {
        let id = annotation.key.buffer;
        let text = catalog.get(id).ok_or_else(|| {
            if catalog.is_tombstoned(id) {
                AnnotationError::BufferClosed(id)
            } else {
                AnnotationError::UnknownBuffer(id)
            }
        })?;
        annotation
            .span
            .slice_in(text)
            .map_err(AnnotationError::InvalidSpan)?;
        self.entries.insert(annotation.key, annotation);
        Ok(())
    }

    /// Removes an entry if present.
    pub fn remove(&mut self, key: AnnotationKey) -> Option<Annotation> {
        self.entries.remove(&key)
    }
    /// Looks up an entry by its complete key.
    pub fn get(&self, key: AnnotationKey) -> Option<&Annotation> {
        self.entries.get(&key)
    }
    /// Iterates in key order.
    pub fn iter(&self) -> impl Iterator<Item = &Annotation> {
        self.entries.values()
    }
    /// Returns the number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// Returns whether the store is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Transports one buffer through a replacement, committing only on success.
    ///
    /// `before` and `after` must describe the supplied effect. The caller is
    /// responsible for coordinating the catalog text update with this operation.
    pub fn transport(
        &mut self,
        buffer: BufferId,
        effect: ReplacementEffect,
        before: &Text,
        after: &Text,
    ) -> Result<(), AnnotationError> {
        let origin = before.validate_offset(0).expect("zero is a text boundary");
        effect
            .transport(
                Anchor {
                    offset: origin,
                    affinity: Affinity::Left,
                },
                before,
                after,
            )
            .map_err(AnnotationError::Transport)?;
        let mut updated = self.entries.clone();
        for (key, annotation) in self.entries.iter().filter(|(key, _)| key.buffer == buffer) {
            let start = Anchor {
                offset: annotation.span.start(),
                affinity: annotation.start_affinity,
            };
            let end = Anchor {
                offset: annotation.span.end(),
                affinity: annotation.end_affinity,
            };
            let result = effect
                .transport_endpoints(start, end, before, after)
                .map_err(AnnotationError::Transport)?;
            let span = match result {
                TransportedSpan::Range { start, end } => Some(
                    ByteSpan::new(start.offset, end.offset)
                        .expect("transport returned ordered endpoints"),
                ),
                TransportedSpan::Collapsed { start, .. }
                | TransportedSpan::Inverted { start, .. } => match annotation.collapse {
                    CollapsePolicy::Evict => None,
                    CollapsePolicy::RetainEmpty => Some(ByteSpan::empty_at(start.offset)),
                },
            };
            if let Some(span) = span {
                updated.get_mut(key).expect("cloned entry exists").span = span;
            } else {
                updated.remove(key);
            }
        }
        self.entries = updated;
        Ok(())
    }

    /// Yanks the content-layer annotations intersecting `range` in
    /// `buffer`, clipped to the range and rebased onto the range start.
    ///
    /// Presentation-layer annotations are never carried (module policy).
    /// A zero-width content annotation is carried exactly when its point
    /// lies in the half-open range, so adjacent yanks never carry it
    /// twice. The store itself is not changed. `text` is the buffer's
    /// current text; rebased endpoints are validated against the yanked
    /// slice, so a range that does not address `text` yields an empty
    /// fragment rather than unvalidated offsets.
    pub fn yank_range(&self, buffer: BufferId, range: ByteSpan, text: &Text) -> AnnotationFragment {
        let Ok(fragment_text) = range.slice_in(text) else {
            return AnnotationFragment::default();
        };
        let fragment_text = Text::from_str(fragment_text);
        let origin = range.start().as_usize();
        let mut annotations = Vec::new();
        for annotation in self
            .entries
            .values()
            .filter(|a| a.key.buffer == buffer && a.layer == AnnotationLayer::Content)
        {
            let (start, end) = (
                annotation.span.start().as_usize(),
                annotation.span.end().as_usize(),
            );
            let (range_start, range_end) = (origin, range.end().as_usize());
            let clipped = if start < end {
                let clipped_start = start.max(range_start);
                let clipped_end = end.min(range_end);
                (clipped_start < clipped_end).then_some((clipped_start, clipped_end))
            } else if range_start <= start && start < range_end {
                Some((start, start))
            } else {
                None
            };
            if let Some((clipped_start, clipped_end)) = clipped {
                let span = ByteSpan::validate_in(
                    &fragment_text,
                    clipped_start - origin,
                    clipped_end - origin,
                )
                .expect("clipped endpoints are boundaries of the yanked slice");
                let mut carried = annotation.clone();
                carried.span = span;
                annotations.push(carried);
            }
        }
        AnnotationFragment { annotations }
    }

    /// Plants a yank fragment's annotations in `target` at byte offset
    /// `at`, re-keying each annotation to the target buffer.
    ///
    /// The caller inserts the fragment's text into the target first; this
    /// operation only places the annotations, validating every shifted
    /// span against the target's current text (as `set` does). It is
    /// atomic: any validation failure leaves the store unchanged.
    /// Carried annotations keep their layer, affinities, collapse policy
    /// and identity within their namespace, so in the target buffer they
    /// remain content-layer annotations subject to transport.
    pub fn insert_fragment(
        &mut self,
        catalog: &BufferCatalog,
        target: BufferId,
        at: ByteOffset,
        fragment: &AnnotationFragment,
    ) -> Result<(), AnnotationError> {
        let text = catalog.get(target).ok_or_else(|| {
            if catalog.is_tombstoned(target) {
                AnnotationError::BufferClosed(target)
            } else {
                AnnotationError::UnknownBuffer(target)
            }
        })?;
        let base = at.as_usize();
        let mut placed = Vec::with_capacity(fragment.annotations.len());
        for annotation in &fragment.annotations {
            let span = ByteSpan::validate_in(
                text,
                base + annotation.span.start().as_usize(),
                base + annotation.span.end().as_usize(),
            )
            .map_err(AnnotationError::InvalidSpan)?;
            let mut annotation = annotation.clone();
            annotation.key.buffer = target;
            annotation.span = span;
            placed.push(annotation);
        }
        for annotation in placed {
            self.entries.insert(annotation.key, annotation);
        }
        Ok(())
    }
}

/// The content-layer annotations carried by one yank, with spans rebased
/// onto the yanked range's start. Produced by
/// [`AnnotationStore::yank_range`]; consumed by
/// [`AnnotationStore::insert_fragment`]. Presentation-layer annotations
/// are never present (module policy).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AnnotationFragment {
    annotations: Vec<Annotation>,
}
impl AnnotationFragment {
    /// Iterates the carried annotations in key order of their origin.
    pub fn iter(&self) -> impl Iterator<Item = &Annotation> {
        self.annotations.iter()
    }
    /// Returns the number of carried annotations.
    pub fn len(&self) -> usize {
        self.annotations.len()
    }
    /// Returns whether no annotation was carried.
    pub fn is_empty(&self) -> bool {
        self.annotations.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(buffer: u64, namespace: u64, id: u64) -> AnnotationKey {
        AnnotationKey {
            buffer: BufferId::new(buffer),
            namespace: NamespaceId::new(namespace),
            id: AnnotationId::new(id),
        }
    }
    fn annotation(
        key: AnnotationKey,
        span: ByteSpan,
        start_affinity: Affinity,
        end_affinity: Affinity,
        collapse: CollapsePolicy,
    ) -> Annotation {
        Annotation {
            layer: AnnotationLayer::Presentation,
            key,
            owner: ActorId::new(7),
            span,
            start_affinity,
            end_affinity,
            priority: 9,
            collapse,
            label: "mark".into(),
        }
    }

    #[test]
    fn set_idempotence_and_distinct_operations_commute() {
        let text = Text::from_str("a界");
        let mut catalog = BufferCatalog::new();
        for b in 0..2 {
            catalog.register(BufferId::new(b), text.clone()).unwrap();
        }
        let keys: Vec<_> = (0..2)
            .flat_map(|b| (0..2).flat_map(move |n| (0..2).map(move |i| key(b, n, i))))
            .collect();
        for &a in &keys {
            for &b in &keys {
                if a == b {
                    continue;
                }
                let x = annotation(
                    a,
                    ByteSpan::full_of(&text),
                    Affinity::Left,
                    Affinity::Right,
                    CollapsePolicy::RetainEmpty,
                );
                let y = annotation(
                    b,
                    ByteSpan::empty_at(text.validate_offset(1).unwrap()),
                    Affinity::Right,
                    Affinity::Left,
                    CollapsePolicy::Evict,
                );
                for initial in 0..4 {
                    for operation_a in 0..2 {
                        for operation_b in 0..2 {
                            let mut store = AnnotationStore::new();
                            if initial & 1 != 0 {
                                store.set(&catalog, x.clone()).unwrap();
                            }
                            if initial & 2 != 0 {
                                store.set(&catalog, y.clone()).unwrap();
                            }
                            let apply =
                                |store: &mut AnnotationStore, value: &Annotation, operation| {
                                    if operation == 0 {
                                        store.set(&catalog, value.clone()).unwrap();
                                    } else {
                                        store.remove(value.key);
                                    }
                                };
                            let mut reverse = store.clone();
                            apply(&mut store, &x, operation_a);
                            apply(&mut store, &y, operation_b);
                            apply(&mut reverse, &y, operation_b);
                            apply(&mut reverse, &x, operation_a);
                            assert_eq!(store, reverse);
                            assert_eq!(
                                store.get(a),
                                if operation_a == 0 { Some(&x) } else { None }
                            );
                            assert_eq!(
                                store.get(b),
                                if operation_b == 0 { Some(&y) } else { None }
                            );
                            store.set(&catalog, x.clone()).unwrap();
                            let once = store.clone();
                            store.set(&catalog, x.clone()).unwrap();
                            assert_eq!(store, once);
                            assert_eq!(store.get(a), Some(&x));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn catalog_and_span_validation_is_atomic() {
        let mut catalog = BufferCatalog::new();
        let text = Text::from_str("界");
        catalog.register(BufferId::new(0), text.clone()).unwrap();
        catalog.register(BufferId::new(1), text.clone()).unwrap();
        catalog.remove(BufferId::new(1)).unwrap();
        let foreign = Text::from_str("abcd");
        let mut item = annotation(
            key(0, 0, 0),
            ByteSpan::full_of(&text),
            Affinity::Left,
            Affinity::Right,
            CollapsePolicy::Evict,
        );
        let mut store = AnnotationStore::new();
        store.set(&catalog, item.clone()).unwrap();
        let before = store.clone();
        for (buffer, expected) in [
            (1, AnnotationError::BufferClosed(BufferId::new(1))),
            (2, AnnotationError::UnknownBuffer(BufferId::new(2))),
        ] {
            item.key.buffer = BufferId::new(buffer);
            assert_eq!(store.set(&catalog, item.clone()), Err(expected));
            assert_eq!(store, before);
        }
        item.key.buffer = BufferId::new(0);
        for n in [1, 4] {
            item.span = ByteSpan::empty_at(foreign.validate_offset(n).unwrap());
            assert!(matches!(
                store.set(&catalog, item.clone()),
                Err(AnnotationError::InvalidSpan(_))
            ));
            assert_eq!(store, before);
        }
        item.span = ByteSpan::validate_in(&foreign, 0, 1).unwrap();
        assert_eq!(
            store.set(&catalog, item),
            Err(AnnotationError::InvalidSpan(SpanError::NotCharBoundary {
                offset: 1
            }))
        );
        assert_eq!(store, before);
    }

    #[test]
    fn generated_catalog_and_endpoint_validation() {
        for source in ["", "a", "界", "a界"] {
            let text = Text::from_str(source);
            let foreign = Text::from_str(&"x".repeat(text.len_bytes() + 1));
            let mut catalog = BufferCatalog::new();
            catalog.register(BufferId::new(0), text.clone()).unwrap();
            catalog.register(BufferId::new(1), text.clone()).unwrap();
            catalog.remove(BufferId::new(1)).unwrap();
            let seed = annotation(
                key(0, 0, 0),
                ByteSpan::full_of(&text),
                Affinity::Left,
                Affinity::Right,
                CollapsePolicy::Evict,
            );
            let mut initial = AnnotationStore::new();
            initial.set(&catalog, seed).unwrap();
            for buffer in 0..3 {
                for start in 0..=foreign.len_bytes() {
                    for end in start..=foreign.len_bytes() {
                        let span = ByteSpan::validate_in(&foreign, start, end).unwrap();
                        let item = annotation(
                            key(buffer, 0, 0),
                            span,
                            Affinity::Right,
                            Affinity::Left,
                            CollapsePolicy::RetainEmpty,
                        );
                        let invalid = [start, end].into_iter().find_map(|offset| {
                            if offset > source.len() {
                                Some(SpanError::OutOfBounds {
                                    offset,
                                    len: source.len(),
                                })
                            } else if !source.is_char_boundary(offset) {
                                Some(SpanError::NotCharBoundary { offset })
                            } else {
                                None
                            }
                        });
                        let expected = match buffer {
                            1 => Err(AnnotationError::BufferClosed(BufferId::new(buffer))),
                            2 => Err(AnnotationError::UnknownBuffer(BufferId::new(buffer))),
                            _ => invalid
                                .map_or(Ok(()), |error| Err(AnnotationError::InvalidSpan(error))),
                        };
                        let mut store = initial.clone();
                        assert_eq!(store.set(&catalog, item.clone()), expected);
                        if expected.is_err() {
                            assert_eq!(store, initial);
                        } else {
                            assert_eq!(store.get(item.key), Some(&item));
                            assert_eq!(store.len(), 1);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn exhaustive_transport_and_lifecycle() {
        for source in ["", "ab", "a界"] {
            let before = Text::from_str(source);
            let bounds = before.char_boundaries();
            for (si, &s) in bounds.iter().enumerate() {
                for &e in &bounds[si..] {
                    for inserted in ["", "x", "界"] {
                        let after = Text::from_str(&format!(
                            "{}{}{}",
                            &source[..s.as_usize()],
                            inserted,
                            &source[e.as_usize()..]
                        ));
                        let effect = ReplacementEffect {
                            span: ByteSpan::new(s, e).unwrap(),
                            inserted_len: inserted.len(),
                        };
                        for (i, &start) in bounds.iter().enumerate() {
                            for &end in &bounds[i..] {
                                for sa in [Affinity::Left, Affinity::Right] {
                                    for ea in [Affinity::Left, Affinity::Right] {
                                        for policy in
                                            [CollapsePolicy::Evict, CollapsePolicy::RetainEmpty]
                                        {
                                            let mut catalog = BufferCatalog::new();
                                            catalog
                                                .register(BufferId::new(0), before.clone())
                                                .unwrap();
                                            let item = annotation(
                                                key(0, 0, 0),
                                                ByteSpan::new(start, end).unwrap(),
                                                sa,
                                                ea,
                                                policy,
                                            );
                                            let mut store = AnnotationStore::new();
                                            store.set(&catalog, item.clone()).unwrap();
                                            let result = effect
                                                .transport_endpoints(
                                                    Anchor {
                                                        offset: start,
                                                        affinity: sa,
                                                    },
                                                    Anchor {
                                                        offset: end,
                                                        affinity: ea,
                                                    },
                                                    &before,
                                                    &after,
                                                )
                                                .unwrap();
                                            store
                                                .transport(
                                                    BufferId::new(0),
                                                    effect,
                                                    &before,
                                                    &after,
                                                )
                                                .unwrap();
                                            let expected = match result {
                                                TransportedSpan::Range { start, end } => Some(
                                                    ByteSpan::new(start.offset, end.offset)
                                                        .unwrap(),
                                                ),
                                                TransportedSpan::Collapsed { start, .. }
                                                | TransportedSpan::Inverted { start, .. } => {
                                                    if policy == CollapsePolicy::Evict {
                                                        None
                                                    } else {
                                                        Some(ByteSpan::empty_at(start.offset))
                                                    }
                                                }
                                            };
                                            assert_eq!(
                                                store.get(item.key).map(|a| a.span),
                                                expected
                                            );
                                            if let Some(actual) = store.get(item.key) {
                                                let mut expected_item = item.clone();
                                                expected_item.span = expected.unwrap();
                                                assert_eq!(actual, &expected_item);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn inversion_and_failed_transport_do_not_expand_or_mutate() {
        let before = Text::from_str("abc");
        let after = Text::from_str("aXc");
        let effect = ReplacementEffect {
            span: ByteSpan::validate_in(&before, 1, 2).unwrap(),
            inserted_len: 1,
        };
        let mut catalog = BufferCatalog::new();
        catalog.register(BufferId::new(0), before.clone()).unwrap();
        let mut store = AnnotationStore::new();
        let item = annotation(
            key(0, 0, 0),
            effect.span,
            Affinity::Right,
            Affinity::Left,
            CollapsePolicy::RetainEmpty,
        );
        store.set(&catalog, item.clone()).unwrap();
        let original = store.clone();
        assert!(store
            .transport(BufferId::new(0), effect, &before, &Text::from_str("zXc"))
            .is_err());
        assert_eq!(store, original);
        store
            .transport(BufferId::new(0), effect, &before, &after)
            .unwrap();
        assert_eq!(
            store.get(item.key).unwrap().span,
            ByteSpan::empty_at(after.validate_offset(2).unwrap())
        );
        let mut empty = AnnotationStore::new();
        assert!(empty
            .transport(BufferId::new(0), effect, &before, &Text::from_str("zXc"))
            .is_err());

        let longer = Text::from_str("abcd");
        catalog.update(BufferId::new(0), longer.clone()).unwrap();
        let mut stale = AnnotationStore::new();
        let first = annotation(
            key(0, 0, 0),
            ByteSpan::empty_at(longer.validate_offset(1).unwrap()),
            Affinity::Right,
            Affinity::Right,
            CollapsePolicy::RetainEmpty,
        );
        let second = annotation(
            key(0, 0, 1),
            ByteSpan::empty_at(longer.validate_offset(4).unwrap()),
            Affinity::Left,
            Affinity::Left,
            CollapsePolicy::RetainEmpty,
        );
        stale.set(&catalog, first).unwrap();
        stale.set(&catalog, second).unwrap();
        let original = stale.clone();
        assert_eq!(
            stale.transport(BufferId::new(0), effect, &before, &after),
            Err(AnnotationError::Transport(AnchorError::InvalidBounds))
        );
        assert_eq!(stale, original);
    }
}

// ---------------------------------------------------------------------------
// Two-layer annotation laws (lane annotation-two-layer, 2026-12-21).
//
// Policy (emacs-ideas-for-emerald.md section 6, adapted): annotations split
// into a content layer, which travels with the text, and a presentation
// layer, which belongs to the buffer/view and never travels. Each law below
// states the property and the one-line reason it is wanted.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod two_layer_laws {
    use super::*;
    use crate::editor::text::anchors::ReplacementEffect;

    fn key(buffer: u64, namespace: u64, id: u64) -> AnnotationKey {
        AnnotationKey {
            buffer: BufferId::new(buffer),
            namespace: NamespaceId::new(namespace),
            id: AnnotationId::new(id),
        }
    }

    fn ann(
        key: AnnotationKey,
        layer: AnnotationLayer,
        span: ByteSpan,
        start_affinity: Affinity,
        end_affinity: Affinity,
    ) -> Annotation {
        Annotation {
            key,
            owner: ActorId::new(7),
            span,
            start_affinity,
            end_affinity,
            priority: 9,
            collapse: CollapsePolicy::RetainEmpty,
            layer,
            label: "mark".into(),
        }
    }

    fn catalog_with(texts: &[&str]) -> (BufferCatalog, Vec<Text>) {
        let mut catalog = BufferCatalog::new();
        let mut out = Vec::new();
        for (i, source) in texts.iter().enumerate() {
            let text = Text::from_str(source);
            catalog
                .register(BufferId::new(i as u64), text.clone())
                .unwrap();
            out.push(text);
        }
        (catalog, out)
    }

    fn span(text: &Text, start: usize, end: usize) -> ByteSpan {
        ByteSpan::validate_in(text, start, end).unwrap()
    }

    // Law: a yank carries every content-layer span intersecting the range,
    // clipped to the range and rebased onto the fragment origin.
    // Why: content annotations are part of the text itself (section 6), so
    // losing or misplacing them on copy silently corrupts the document.
    #[test]
    fn yank_carries_content_spans_clipped_and_rebased() {
        let (catalog, texts) = catalog_with(&["hello world"]);
        let text = &texts[0];
        let mut store = AnnotationStore::new();
        // Fully inside the yank range [3, 8).
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 0),
                    AnnotationLayer::Content,
                    span(text, 4, 6),
                    Affinity::Left,
                    Affinity::Right,
                ),
            )
            .unwrap();
        // Partially overlapping: extends past the range end.
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 1),
                    AnnotationLayer::Content,
                    span(text, 6, 11),
                    Affinity::Left,
                    Affinity::Right,
                ),
            )
            .unwrap();
        // Disjoint from the range.
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 2),
                    AnnotationLayer::Content,
                    span(text, 0, 2),
                    Affinity::Left,
                    Affinity::Right,
                ),
            )
            .unwrap();
        let fragment = store.yank_range(BufferId::new(0), span(text, 3, 8), text);
        let carried: Vec<(u64, usize, usize)> = fragment
            .iter()
            .map(|a| {
                (
                    a.key.id.raw(),
                    a.span.start().as_usize(),
                    a.span.end().as_usize(),
                )
            })
            .collect();
        assert_eq!(carried, vec![(0, 1, 3), (1, 3, 5)]);
        assert!(fragment.iter().all(|a| a.layer == AnnotationLayer::Content));
        // The source store is untouched by a yank.
        assert_eq!(store.len(), 3);
    }

    // Law: a presentation-layer span never appears in a yank result, even
    // when it lies fully inside the yanked range.
    // Why: presentation annotations belong to the buffer/view (diagnostics,
    // search highlights); carrying them would pollute unrelated text.
    #[test]
    fn yank_never_carries_presentation_spans() {
        let (catalog, texts) = catalog_with(&["hello world"]);
        let text = &texts[0];
        let mut store = AnnotationStore::new();
        store
            .set(
                &catalog,
                ann(
                    key(0, 2, 0),
                    AnnotationLayer::Presentation,
                    span(text, 0, 11),
                    Affinity::Left,
                    Affinity::Right,
                ),
            )
            .unwrap();
        store
            .set(
                &catalog,
                ann(
                    key(0, 2, 1),
                    AnnotationLayer::Presentation,
                    span(text, 5, 5),
                    Affinity::Right,
                    Affinity::Right,
                ),
            )
            .unwrap();
        let fragment = store.yank_range(BufferId::new(0), span(text, 0, 11), text);
        assert!(
            fragment.is_empty(),
            "presentation spans leaked into yank: {fragment:?}"
        );
    }

    // Law: a zero-width content span at a point inside the range is carried;
    // one at the range end boundary is not (half-open range semantics).
    // Why: zero-width content (e.g. an embed point) is still content, and
    // half-open boundaries keep adjacent yanks from double-carrying it.
    #[test]
    fn yank_carries_zero_width_content_span_inside_range_only() {
        let (catalog, texts) = catalog_with(&["hello"]);
        let text = &texts[0];
        let mut store = AnnotationStore::new();
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 0),
                    AnnotationLayer::Content,
                    span(text, 2, 2),
                    Affinity::Left,
                    Affinity::Left,
                ),
            )
            .unwrap();
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 1),
                    AnnotationLayer::Content,
                    span(text, 5, 5),
                    Affinity::Left,
                    Affinity::Left,
                ),
            )
            .unwrap();
        let fragment = store.yank_range(BufferId::new(0), span(text, 0, 5), text);
        let carried: Vec<u64> = fragment.iter().map(|a| a.key.id.raw()).collect();
        assert_eq!(carried, vec![0]);
        assert_eq!(fragment.iter().next().unwrap().span, span(text, 2, 2));
    }

    // Law: endpoint affinities (gravity), collapse policy, owner, priority
    // and label survive a yank unchanged.
    // Why: gravity is part of a span's meaning (the doc gravity table);
    // a copy that flips it changes how the span behaves under later edits.
    #[test]
    fn yank_preserves_gravity_and_metadata() {
        let (catalog, texts) = catalog_with(&["hello world"]);
        let text = &texts[0];
        let mut store = AnnotationStore::new();
        let original = ann(
            key(0, 1, 0),
            AnnotationLayer::Content,
            span(text, 6, 11),
            Affinity::Left,
            Affinity::Left,
        );
        store.set(&catalog, original.clone()).unwrap();
        let fragment = store.yank_range(BufferId::new(0), span(text, 6, 11), text);
        let carried = fragment.iter().next().unwrap();
        assert_eq!(carried.start_affinity, original.start_affinity);
        assert_eq!(carried.end_affinity, original.end_affinity);
        assert_eq!(carried.collapse, original.collapse);
        assert_eq!(carried.owner, original.owner);
        assert_eq!(carried.priority, original.priority);
        assert_eq!(carried.label, original.label);
        assert_eq!(carried.key.namespace, original.key.namespace);
        assert_eq!(carried.key.id, original.key.id);
    }

    // Law: spans pasted from a fragment are re-keyed to the target buffer,
    // stay in the content layer, and remain subject to the transport law
    // in their new buffer.
    // Why: a carried span that transport no longer moves would silently
    // detach from its text at the first edit after the paste.
    #[test]
    fn pasted_spans_stay_content_and_transportable() {
        let (catalog, texts) = catalog_with(&["hello world", "say: world"]);
        let (source, target) = (&texts[0], &texts[1]);
        let mut store = AnnotationStore::new();
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 0),
                    AnnotationLayer::Content,
                    span(source, 6, 11),
                    Affinity::Left,
                    Affinity::Right,
                ),
            )
            .unwrap();
        let fragment = store.yank_range(BufferId::new(0), span(source, 6, 11), source);
        store
            .insert_fragment(
                &catalog,
                BufferId::new(1),
                target.validate_offset(5).unwrap(),
                &fragment,
            )
            .unwrap();
        let pasted = store
            .get(key(1, 1, 0))
            .expect("pasted span exists under target key");
        assert_eq!(pasted.layer, AnnotationLayer::Content);
        assert_eq!(pasted.span, span(target, 5, 10));
        // Transport the target buffer: insert ">>" at its start. The pasted
        // span must move with its text under its own affinities.
        let after = Text::from_str(">>say: world");
        let effect = ReplacementEffect {
            span: ByteSpan::empty_at(target.validate_offset(0).unwrap()),
            inserted_len: 2,
        };
        store
            .transport(BufferId::new(1), effect, target, &after)
            .unwrap();
        let moved = store.get(key(1, 1, 0)).unwrap();
        assert_eq!(moved.span.start().as_usize(), 7);
        assert_eq!(moved.span.end().as_usize(), 12);
    }

    // Law: inserting a fragment is atomic — a fragment that does not fit
    // the target text fails and leaves the store unchanged.
    // Why: a half-applied paste would leave annotations addressing text
    // that is not there, the exact corruption the store's set/transport
    // atomicity already forbids.
    #[test]
    fn insert_fragment_is_atomic_on_invalid_target() {
        let (catalog, texts) = catalog_with(&["hello world", "hi"]);
        let (source, target) = (&texts[0], &texts[1]);
        let mut store = AnnotationStore::new();
        store
            .set(
                &catalog,
                ann(
                    key(0, 1, 0),
                    AnnotationLayer::Content,
                    span(source, 6, 11),
                    Affinity::Left,
                    Affinity::Right,
                ),
            )
            .unwrap();
        let fragment = store.yank_range(BufferId::new(0), span(source, 6, 11), source);
        let before = store.clone();
        // "world" (5 bytes) pasted at offset 2 of "hi" (2 bytes) overflows.
        let result = store.insert_fragment(
            &catalog,
            BufferId::new(1),
            target.validate_offset(2).unwrap(),
            &fragment,
        );
        assert!(result.is_err());
        assert_eq!(store, before);
        // Unknown target buffer is likewise rejected without mutation.
        let result = store.insert_fragment(
            &catalog,
            BufferId::new(9),
            target.validate_offset(0).unwrap(),
            &fragment,
        );
        assert_eq!(
            result,
            Err(AnnotationError::UnknownBuffer(BufferId::new(9)))
        );
        assert_eq!(store, before);
    }
}
