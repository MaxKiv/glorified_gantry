use crate::{frontend::cmd::GantryCommand, rt::feedback::CycleFeedback};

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
    /// A queued [`GantryCommand`] completed successfully as observed from
    /// drive feedback.
    CommandCompleted(GantryCommand),
    /// The RT engine acknowledged a shutdown command and is exiting.
    Shutdown,
}
