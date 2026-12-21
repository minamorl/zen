//! Plan-stage value transforms: the value-level adaptation of Emacs
//! abnormal hooks and filter advice (emacs-ideas-for-emerald sections 2
//! and 3).
//!
//! A transform is a *named pure function value*
//!
//! ```text
//! Op -> Result<Op, TransformRejection>
//! ```
//!
//! registered in a [`PlanTransforms`] registry held by the `DocState`.
//! The registry is the single extension point of the commit path, and it
//! sits at exactly one place: the plan stage of
//! [`apply`](super::apply::apply), before the operation is compiled
//! against a clone of the state. A transform may rewrite the `Op` value
//! (a text edit or a `DocOp`) — formatting, import sorting, trailing
//! whitespace removal are the canonical examples — or reject it.
//!
//! What is deliberately *not* here, by design:
//!
//! - No `:around`-style procedural wrapping: a transform never receives
//!   the commit procedure, only the value.
//! - No post-commit mutation and no post hooks: observing committed
//!   revisions is the subscription layer's job, and a transform that
//!   could touch state after the commit would break the premise every
//!   transport / journal / selective-undo law rests on (changes enter
//!   as values only).
//! - No per-transform state: transforms are plain `fn` pointers, so a
//!   registry is a plain value — cloneable, comparable, and enumerable.
//!
//! Failure semantics: the first transform (in registration order) that
//! returns `Err` aborts the transaction. `apply` returns the typed
//! [`DocError::PlanTransform`] naming that transform, and the input
//! state is completely unchanged, because the plan stage runs before
//! any state is cloned or mutated.

use super::apply::{DocError, Op};

/// Why a transform rejected the planned operation. The payload is the
/// transform's own human-readable reason; the registry wraps it in the
/// typed [`DocError::PlanTransform`] together with the transform's
/// registered name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransformRejection(pub String);

/// A plan transform: a pure function from an operation value to a
/// (possibly rewritten) operation value, or a rejection. Plain `fn`
/// pointers only — no captures, no interior state — so registration is
/// a value, not a procedure with a hidden environment.
pub type PlanTransformFn = fn(Op) -> Result<Op, TransformRejection>;

/// Why a registration was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryError {
    /// A transform with this name is already registered. Names are the
    /// identity of a transform (they are how it is disabled and how
    /// errors name it), so they must be unique in a registry.
    DuplicateName(String),
}

/// A read-only snapshot of one registered transform, as returned by
/// [`PlanTransforms::entries`]: its name and whether it is enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransformInfo {
    pub name: String,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
struct RegisteredTransform {
    name: String,
    func: PlanTransformFn,
    enabled: bool,
}

/// A registered transform's identity, for equality, is its name plus
/// its enabled state — the same identity the registry itself uses
/// (names are unique; disabling and errors refer to names). Function
/// pointers are deliberately not compared: pointer equality is not a
/// semantic property of the transform.
impl PartialEq for RegisteredTransform {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.enabled == other.enabled
    }
}

impl Eq for RegisteredTransform {}

/// The registry of plan transforms: an ordered list of named,
/// enable/disable-able pure function values.
///
/// - Composition order is registration order, deterministically.
/// - A disabled transform stays registered (and enumerable) but is
///   skipped by [`run`](PlanTransforms::run).
/// - Enumeration ([`entries`](PlanTransforms::entries)) reports exactly
///   what is registered, in registration order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlanTransforms {
    entries: Vec<RegisteredTransform>,
}

impl PlanTransforms {
    /// An empty registry. Running an operation through it is the
    /// identity.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `func` under `name`, enabled. Fails with
    /// [`RegistryError::DuplicateName`] — leaving the registry
    /// unchanged — if the name is already taken.
    pub fn register(&mut self, name: &str, func: PlanTransformFn) -> Result<(), RegistryError> {
        if self.entries.iter().any(|e| e.name == name) {
            return Err(RegistryError::DuplicateName(name.to_string()));
        }
        self.entries.push(RegisteredTransform {
            name: name.to_string(),
            func,
            enabled: true,
        });
        Ok(())
    }

    /// Disables the transform registered under `name`: it stays
    /// registered but no longer runs. Returns whether such a transform
    /// exists. Disabling an already-disabled transform is a no-op that
    /// still returns `true`.
    pub fn disable(&mut self, name: &str) -> bool {
        match self.entries.iter_mut().find(|e| e.name == name) {
            Some(e) => {
                e.enabled = false;
                true
            }
            None => false,
        }
    }

    /// Re-enables the transform registered under `name`. Returns
    /// whether such a transform exists.
    pub fn enable(&mut self, name: &str) -> bool {
        match self.entries.iter_mut().find(|e| e.name == name) {
            Some(e) => {
                e.enabled = true;
                true
            }
            None => false,
        }
    }

    /// Whether a transform is registered under `name` and enabled.
    pub fn is_enabled(&self, name: &str) -> bool {
        self.entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.enabled)
            .unwrap_or(false)
    }

    /// Every registered transform, in registration order, with its
    /// enabled state. This is the registry that will run: enumeration
    /// and execution read the same list.
    pub fn entries(&self) -> Vec<TransformInfo> {
        self.entries
            .iter()
            .map(|e| TransformInfo {
                name: e.name.clone(),
                enabled: e.enabled,
            })
            .collect()
    }

    /// How many transforms are registered (enabled or not).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no transform is registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The plan stage itself: folds the enabled transforms, in
    /// registration order, over `op`. The first rejection aborts the
    /// fold and is returned as the typed
    /// [`DocError::PlanTransform`]; transforms after it do not run.
    pub fn run(&self, op: Op) -> Result<Op, DocError> {
        let mut op = op;
        for entry in &self.entries {
            if !entry.enabled {
                continue;
            }
            op = (entry.func)(op).map_err(|r| DocError::PlanTransform {
                transform: entry.name.clone(),
                reason: r.0,
            })?;
        }
        Ok(op)
    }
}
