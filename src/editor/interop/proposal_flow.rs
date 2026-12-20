//! The proposal lifecycle as a berylx workflow at the [`EditorCore`] facade boundary.
//!
//! Lane A of the Phase-0 berylx refactor wraps exactly one stateful flow —
//! propose → review (approve / reject) → commit — in a [`berylx`] workflow.
//! Nothing inside the facade or the collab state machines changes: every
//! step is a thin task that calls the existing typed [`EditorCore`] methods,
//! and the pure edit algebra is never wrapped (tasks *contain* zen
//! operations; zen operations never know berylx exists).
//!
//! # What the [`Root`] owns here
//!
//! The berylx [`Root`] owns the *flow's* committed record — the phase the
//! lifecycle has durably reached, the last observed [`ProposalInfo`], and
//! the commit outcome. It does not own the workspace: [`EditorCore`] is a
//! shared handle, and a step that succeeded inside the core (a submitted
//! proposal, a recorded approval) stays recorded there even when a later
//! step fails and the [`Root`] refuses to advance. That is deliberate. The
//! failed run's [`Outcome::Err`] carries the reached flow state, which names
//! exactly what the core now holds, so compensation is written against data,
//! not guesses.
//!
//! # Domain outcomes are `Ok`, failures are `Err`
//!
//! Following the same discipline as zen's L6 ("conflicts are state, not
//! failure"), the lifecycle's *domain* outcomes ride in `Ok` state:
//!
//! - a reviewer's rejection ends the flow as [`ProposalPhase::Rejected`];
//! - an approval that went stale because the workspace moved before commit
//!   ends the flow as [`ProposalPhase::ApprovalInvalidated`], with the typed
//!   [`CoreError`] preserved in [`ProposalFlowState::diagnosis`].
//!
//! Only operational failures — the facade refusing a step with a typed
//! [`CoreError`] — become [`Outcome::Err`]. There the berylx
//! [`berylx::Error`] is a boundary envelope only: a stable string code plus
//! the typed [`CoreError`] attached as its source, unflattened.

use berylx::{branch, task, Node, Outcome, Root};

use crate::editor::{
    edit::ids::ActorId,
    interop::core::{
        CommitOutcome, CoreError, CoreErrorKind, EditorCore, ProposalInfo, ProposalRequest,
    },
};

/// Whether a reviewer approves or rejects a proposal, with the reason when rejecting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewDecision {
    /// The reviewer approves; the flow continues to commit when so configured.
    Approve,
    /// The reviewer permanently rejects the proposal.
    Reject {
        /// Optional human-readable rejection reason.
        reason: Option<String>,
    },
}

/// The phase a proposal flow has reached.
///
/// The first four phases mirror [`crate::editor::interop::core::ProposalStatus`]
/// as observed through the facade. [`ProposalPhase::ApprovalInvalidated`] and
/// [`ProposalPhase::NotSubmitted`] exist only at this boundary: the facade
/// reports a stale approval as a typed error at commit time, and "not yet
/// submitted" is a property of the flow, not of any proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalPhase {
    /// The flow has not yet submitted its proposal.
    NotSubmitted,
    /// The proposal is submitted and awaiting review.
    Pending,
    /// A human reviewer approved the proposal.
    Approved,
    /// A human reviewer permanently rejected the proposal.
    Rejected,
    /// The approval went stale: the workspace revision moved after approval
    /// and before commit, so the coordinator refused the commit. This is a
    /// domain outcome, not a failure; the typed error is in
    /// [`ProposalFlowState::diagnosis`].
    ApprovalInvalidated,
    /// The proposal was committed to the authoritative workspace.
    Committed,
}

/// State carried through the proposal lifecycle workflow.
///
/// The state is deliberately a *handle plus bookkeeping*: the [`EditorCore`]
/// handle (an `Arc` internally), the submission value, the review intent,
/// and the revisions/phases observed so far. Buffer text is never copied
/// into this state; the core remains the single owner of the workspace.
#[derive(Clone, Debug)]
pub struct ProposalFlowState {
    /// Shared handle to the facade whose proposal is being driven.
    pub core: EditorCore,
    /// The proposal submission this flow drives.
    pub submission: ProposalRequest,
    /// The review to perform after submission, if any: reviewer and decision.
    pub review: Option<(ActorId, ReviewDecision)>,
    /// Whether the flow proceeds from approval to commit.
    pub commit: bool,
    /// The phase the flow has reached.
    pub phase: ProposalPhase,
    /// The last proposal summary observed from the facade.
    pub info: Option<ProposalInfo>,
    /// The commit outcome, once the proposal has committed.
    pub outcome: Option<CommitOutcome>,
    /// The typed error behind a domain outcome that the facade reports as an
    /// error (currently only a stale approval), preserved unflattened.
    pub diagnosis: Option<CoreError>,
}

impl ProposalFlowState {
    /// Creates a fresh flow state in [`ProposalPhase::NotSubmitted`].
    pub fn new(
        core: EditorCore,
        submission: ProposalRequest,
        review: Option<(ActorId, ReviewDecision)>,
        commit: bool,
    ) -> Self {
        Self {
            core,
            submission,
            review,
            commit,
            phase: ProposalPhase::NotSubmitted,
            info: None,
            outcome: None,
            diagnosis: None,
        }
    }
}

/// Maps a typed [`CoreErrorKind`] to the stable string code used in the
/// berylx boundary envelope. Kinds with a counterpart in
/// [`crate::editor::interop::error::ErrorCode`] reuse that exact string.
fn envelope_code(kind: CoreErrorKind) -> &'static str {
    match kind {
        CoreErrorKind::RevisionMismatch => "revision_mismatch",
        CoreErrorKind::StaleApproval => "stale_approval",
        CoreErrorKind::MissingProposal => "missing_proposal",
        CoreErrorKind::UnapprovedProposal => "unapproved_proposal",
        CoreErrorKind::ProposalRejected => "proposal_rejected",
        CoreErrorKind::ProposalAlreadyCommitted => "proposal_already_committed",
        CoreErrorKind::NotHumanReviewer => "not_human_reviewer",
        CoreErrorKind::PermissionDenied => "permission_denied",
        CoreErrorKind::RequestReuse => "request_reuse",
        CoreErrorKind::EmptyProposal => "empty_proposal",
        CoreErrorKind::UnknownActor => "unknown_actor",
        CoreErrorKind::RevokedActor => "revoked_actor",
        CoreErrorKind::Conflict => "conflict",
        CoreErrorKind::ApprovalMismatch => "approval_mismatch",
        _ => "core_error",
    }
}

/// Wraps a typed [`CoreError`] in the berylx boundary envelope.
///
/// The typed error is attached as the envelope's source and its kind is
/// recorded in metadata, so nothing about the failure is flattened away at
/// this boundary; callers that need the typed value can recover it from
/// [`std::error::Error::source`].
fn envelope(error: CoreError) -> berylx::Error {
    let code = envelope_code(error.kind());
    let kind_name = format!("{:?}", error.kind());
    berylx::Error::new(code, error.message().to_owned())
        .with_metadata("core_error_kind", kind_name)
        .with_source(error)
}

/// The `propose` step: submits the flow's proposal to the facade.
pub fn propose_step() -> Node<ProposalFlowState> {
    task("propose", |mut state: ProposalFlowState| {
        match state.core.propose(&state.submission) {
            Ok(info) => {
                state.phase = ProposalPhase::Pending;
                state.info = Some(info);
                Outcome::Ok(state)
            }
            Err(error) => Outcome::Err(state, envelope(error)),
        }
    })
}

/// The `approve` step: records the configured reviewer's approval.
fn approve_step() -> Node<ProposalFlowState> {
    task("approve", |mut state: ProposalFlowState| {
        let Some((reviewer, _)) = state.review else {
            return Outcome::Ok(state);
        };
        match state
            .core
            .approve_proposal(state.submission.request, reviewer)
        {
            Ok(info) => {
                state.phase = ProposalPhase::Approved;
                state.info = Some(info);
                Outcome::Ok(state)
            }
            Err(error) => Outcome::Err(state, envelope(error)),
        }
    })
}

/// The `reject` step: records the configured reviewer's permanent rejection.
///
/// A successful rejection is a domain outcome, so it returns `Ok` with the
/// state in [`ProposalPhase::Rejected`]; only a facade refusal (unknown
/// proposal, non-human reviewer, already committed, …) is an `Err`.
fn reject_step() -> Node<ProposalFlowState> {
    task("reject", |mut state: ProposalFlowState| {
        let Some((reviewer, ReviewDecision::Reject { reason })) = state.review.clone() else {
            return Outcome::Ok(state);
        };
        match state
            .core
            .reject_proposal(state.submission.request, reviewer, reason)
        {
            Ok(info) => {
                state.phase = ProposalPhase::Rejected;
                state.info = Some(info);
                Outcome::Ok(state)
            }
            Err(error) => Outcome::Err(state, envelope(error)),
        }
    })
}

/// The review step: dispatches to `approve` or `reject` according to the
/// decision recorded in the state, and is a no-op when no review is configured.
pub fn review_step() -> Node<ProposalFlowState> {
    branch()
        .when(
            "approve",
            |state: &ProposalFlowState| matches!(state.review, Some((_, ReviewDecision::Approve))),
            approve_step(),
        )
        .when(
            "reject",
            |state: &ProposalFlowState| {
                matches!(state.review, Some((_, ReviewDecision::Reject { .. })))
            },
            reject_step(),
        )
        .end()
}

/// The `commit` step: commits the proposal through the facade.
///
/// A stale approval — the workspace moved between approval and commit — is
/// a domain outcome of the lifecycle, so it returns `Ok` with the state in
/// [`ProposalPhase::ApprovalInvalidated`] and the typed error preserved in
/// [`ProposalFlowState::diagnosis`], exactly as a merge conflict rides in
/// `Ok` state under L6 rather than failing the merge.
fn commit_task() -> Node<ProposalFlowState> {
    task("commit", |mut state: ProposalFlowState| {
        match state.core.commit_proposal(state.submission.request) {
            Ok(outcome) => {
                state.phase = ProposalPhase::Committed;
                state.outcome = Some(outcome);
                if let Ok(Some(info)) = state.core.proposal_info(state.submission.request) {
                    state.info = Some(info);
                }
                Outcome::Ok(state)
            }
            Err(error) if error.kind() == CoreErrorKind::StaleApproval => {
                state.phase = ProposalPhase::ApprovalInvalidated;
                state.diagnosis = Some(error);
                Outcome::Ok(state)
            }
            Err(error) => Outcome::Err(state, envelope(error)),
        }
    })
}

/// The commit step of the lifecycle: runs `commit` only when the flow is
/// configured to commit and the review approved the proposal.
pub fn commit_step() -> Node<ProposalFlowState> {
    branch()
        .when(
            "approved",
            |state: &ProposalFlowState| state.commit && state.phase == ProposalPhase::Approved,
            commit_task(),
        )
        .end()
}

/// The full proposal lifecycle as one inspectable workflow value:
/// `propose`, then the configured review, then commit when approved.
pub fn proposal_lifecycle() -> Node<ProposalFlowState> {
    propose_step().then(review_step()).then(commit_step())
}

/// Runs the full lifecycle against a fresh [`Root`] seeded with `state`,
/// returning the run's outcome. The outcome's state is the state the run
/// reached, whether it succeeded or failed.
pub fn run_proposal_lifecycle(state: ProposalFlowState) -> Outcome<ProposalFlowState> {
    let mut root = Root::new(state);
    root.run(&proposal_lifecycle())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::error::Error as _;

    use berylx::{Audit, Real};

    use crate::editor::{
        collab::{access::Capability, proposal::RequestId, role::ActorRole},
        edit::ids::{ActorId, BufferId, Nonce},
        interop::{
            agent_position::AgentPosition,
            coordinates::BytePos,
            core::{EditSpec, HostFormat, OpenBufferRequest, ProposalPayload, ProposalStatus},
            region::{EndpointMode, OrientedRegion, RegionCoord},
        },
        text::utf8::Text,
        workspace::{selections::Direction, version::Revision},
    };

    const HUMAN: ActorId = ActorId::new(1);
    const AGENT: ActorId = ActorId::new(2);
    const INITIAL_TEXT: &str = "alpha beta gamma";

    fn agent_region(start: usize, end: usize) -> OrientedRegion {
        OrientedRegion {
            anchor: RegionCoord::Agent(AgentPosition::Byte(BytePos::new(start))),
            head: RegionCoord::Agent(AgentPosition::Byte(BytePos::new(end))),
            direction: Direction::Forward,
            mode: EndpointMode::Exclusive,
        }
    }

    /// A core with a human and an agent registered, all default capabilities
    /// granted, and one buffer open at revision 1.
    fn setup() -> (EditorCore, BufferId) {
        let core = EditorCore::new();
        core.register_actor(HUMAN, ActorRole::Human).unwrap();
        core.register_actor(AGENT, ActorRole::Agent).unwrap();
        for capability in Capability::ALL {
            core.grant_default(capability).unwrap();
        }
        let open = core
            .open_buffer(&OpenBufferRequest {
                request: RequestId::new(1),
                actor: HUMAN,
                nonce: Nonce::new(1),
                base: Revision::ZERO,
                name: "main.txt".into(),
                text: Text::from_str(INITIAL_TEXT),
            })
            .unwrap();
        (core, open.buffer)
    }

    fn submission(
        buffer: BufferId,
        id: u64,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> ProposalRequest {
        ProposalRequest {
            request: RequestId::new(id),
            actor: AGENT,
            nonce: Nonce::new(id),
            base: Revision::new(1),
            payload: ProposalPayload::Edit(EditSpec {
                buffer,
                region: agent_region(start, end),
                replacement: Text::from_str(replacement),
            }),
        }
    }

    fn buffer_text(core: &EditorCore, buffer: BufferId) -> String {
        core.read_snapshot(AGENT, buffer, HostFormat::AGENT_BYTE)
            .unwrap()
            .decode()
            .unwrap()
            .text
            .as_str()
            .to_owned()
    }

    #[test]
    fn lifecycle_commits_and_advances_the_root() {
        let (core, buffer) = setup();
        let state = ProposalFlowState::new(
            core.clone(),
            submission(buffer, 10, 0, 5, "ALPHA"),
            Some((HUMAN, ReviewDecision::Approve)),
            true,
        );
        let mut root = Root::new(state);
        let audit = Audit::new(Real);
        let outcome = root.run_with(&proposal_lifecycle(), &audit);

        assert!(outcome.is_ok(), "lifecycle failed: {:?}", outcome.error());
        assert_eq!(audit.seen(), ["propose", "approve", "commit"]);
        let committed = root.state();
        assert_eq!(committed.phase, ProposalPhase::Committed);
        let outcome_receipt = committed.outcome.expect("commit outcome recorded");
        assert_eq!(outcome_receipt.receipt.committed(), Revision::new(2));
        assert!(matches!(
            committed.info.as_ref().map(|info| &info.status),
            Some(ProposalStatus::Committed { .. })
        ));
        assert_eq!(buffer_text(&core, buffer), "ALPHA beta gamma");
    }

    #[test]
    fn rejection_is_a_domain_outcome_not_a_failure() {
        let (core, buffer) = setup();
        let state = ProposalFlowState::new(
            core.clone(),
            submission(buffer, 10, 0, 5, "ALPHA"),
            Some((
                HUMAN,
                ReviewDecision::Reject {
                    reason: Some("out of scope".into()),
                },
            )),
            true,
        );
        let mut root = Root::new(state);
        let outcome = root.run(&proposal_lifecycle());

        assert!(outcome.is_ok(), "rejection failed: {:?}", outcome.error());
        assert_eq!(root.state().phase, ProposalPhase::Rejected);
        assert!(matches!(
            root.state().info.as_ref().map(|info| &info.status),
            Some(ProposalStatus::Rejected { .. })
        ));
        // The rejected edit never reached the workspace.
        assert_eq!(buffer_text(&core, buffer), INITIAL_TEXT);
    }

    #[test]
    fn failed_task_does_not_advance_the_root_but_carries_the_reached_state() {
        let (core, buffer) = setup();
        // An agent may not reject: the facade reserves review for humans, so
        // the reject step fails *after* propose succeeded inside the run.
        let state = ProposalFlowState::new(
            core.clone(),
            submission(buffer, 10, 0, 5, "ALPHA"),
            Some((AGENT, ReviewDecision::Reject { reason: None })),
            true,
        );
        let mut root = Root::new(state);
        let outcome = root.run(&proposal_lifecycle());

        let error = outcome.error().expect("run must fail at the reject step");
        assert_eq!(error.code(), "not_human_reviewer");
        // The typed CoreError survives inside the envelope as its source.
        let source = error.source().expect("envelope carries a source");
        let typed = source
            .downcast_ref::<CoreError>()
            .expect("source is the typed CoreError");
        assert_eq!(typed.kind(), CoreErrorKind::NotHumanReviewer);

        // The run reached Pending (propose succeeded) …
        assert_eq!(outcome.state().phase, ProposalPhase::Pending);
        // … but the Root did not advance: its committed record is untouched.
        assert_eq!(root.state().phase, ProposalPhase::NotSubmitted);
        assert!(root.state().info.is_none());
        // And the reached state tells the truth about the core: the proposal
        // really is pending there, awaiting a human reviewer.
        let info = core
            .proposal_info(RequestId::new(10))
            .unwrap()
            .expect("proposal recorded in the core");
        assert_eq!(info.status, ProposalStatus::Pending);
    }

    #[test]
    fn stale_approval_is_ok_with_the_invalidated_state() {
        let (core, buffer) = setup();
        // Flow A: propose and approve, but do not commit yet.
        let state_a = ProposalFlowState::new(
            core.clone(),
            submission(buffer, 10, 0, 5, "ALPHA"),
            Some((HUMAN, ReviewDecision::Approve)),
            false,
        );
        let outcome_a = run_proposal_lifecycle(state_a);
        let reached_a = outcome_a.ok().expect("flow A must succeed");
        assert_eq!(reached_a.phase, ProposalPhase::Approved);

        // Another flow commits in the meantime, moving the workspace revision.
        let state_b = ProposalFlowState::new(
            core.clone(),
            submission(buffer, 11, 6, 10, "BETA"),
            Some((HUMAN, ReviewDecision::Approve)),
            true,
        );
        let outcome_b = run_proposal_lifecycle(state_b);
        assert_eq!(
            outcome_b.state().phase,
            ProposalPhase::Committed,
            "flow B failed: {:?}",
            outcome_b.error()
        );

        // Flow A resumes at the commit step: its approval is now stale. That
        // is a domain outcome — Ok carrying the invalidated state and the
        // typed error as diagnosis — not a workflow failure.
        let mut resumed = reached_a;
        resumed.commit = true;
        let mut root = Root::new(resumed);
        let outcome = root.run(&commit_step());

        assert!(outcome.is_ok(), "stale approval must not fail the run");
        assert_eq!(root.state().phase, ProposalPhase::ApprovalInvalidated);
        let diagnosis = root
            .state()
            .diagnosis
            .as_ref()
            .expect("typed error preserved as diagnosis");
        assert_eq!(diagnosis.kind(), CoreErrorKind::StaleApproval);
        // Only flow B's edit is in the text; flow A never landed.
        assert_eq!(buffer_text(&core, buffer), "alpha BETA gamma");
    }

    #[test]
    fn lifecycle_is_an_inspectable_value() {
        let graph = berylx::to_mermaid(&proposal_lifecycle());
        for step in ["propose", "approve", "reject", "commit"] {
            assert!(graph.contains(step), "graph is missing {step}: {graph}");
        }
    }
}
