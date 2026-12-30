use crate::{
    frontend::cmd::{CommandOutcome, GantryCommand},
    observation::NodeSnapshot,
    rt::feedback::CycleFeedback,
};

#[derive(Debug, Clone, PartialEq)]
pub enum GantryEvent {
    Configuring,
    Operational,
    StateFeedback,
    Error,
    Feedback(CycleFeedback),
    /// Periodic telemetry snapshot (same data as Feedback, emitted at a
    /// lower rate for loggers / dashboards).
    Telemetry(CycleFeedback),
    /// Coherent per-node state and validity, emitted with telemetry.
    Nodes(NodeSnapshot),
    /// A queued [`GantryCommand`] completed successfully as observed from
    /// drive feedback. Retained for untagged commands and legacy consumers.
    CommandCompleted(GantryCommand),
    /// Acceptance, completion, rejection, failure or supersession of a tagged
    /// command request.
    CommandOutcome(CommandOutcome),
    /// The RT engine acknowledged a shutdown command and is exiting.
    Shutdown,
}
