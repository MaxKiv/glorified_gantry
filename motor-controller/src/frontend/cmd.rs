use std::time::{Duration, Instant};

use crate::gantry::setpoint::GantrySetpoint;
use crate::trajectory::GantryTrajectory;

#[derive(Debug, Clone, Default, PartialEq)]
pub enum GantryCommand {
    /// Motors are Responsible for interpolation
    Setpoint(GantrySetpoint),
    /// You are Responsible for interpolation
    CyclicSetpoint(GantrySetpoint),
    /// Execute a time-parameterised cyclic trajectory in the RT engine.
    Trajectory(GantryTrajectory),
    /// Clear a latched emergency stop and resume normal operation.
    ResetEstop,
    /// Home motors
    Home,
    /// De Energise motors
    #[default]
    Idle,
    /// Stop the RT engine thread cleanly
    Shutdown,
    // ResetFaults, ?
}

/// Caller-assigned identity for a command. It is echoed by the RT engine in
/// [`CommandOutcome`] events so an operator interface can correlate a result
/// with the exact request it sent.
pub type CommandId = u64;

/// A command together with an optional caller identity. Commands sent through
/// the original [`GantryCommand`] APIs are untagged and retain only the legacy
/// [`crate::frontend::event::GantryEvent::CommandCompleted`] notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CommandRequest {
    pub id: Option<CommandId>,
    pub command: GantryCommand,
    /// Monotonic expiry for a streamed cyclic command. The RT engine applies
    /// Idle when the deadline passes, independently of the submitting thread.
    pub deadline: Option<Instant>,
}

impl CommandRequest {
    pub fn untagged(command: GantryCommand) -> Self {
        Self {
            id: None,
            command,
            deadline: None,
        }
    }

    pub fn tagged(id: CommandId, command: GantryCommand) -> Self {
        Self {
            id: Some(id),
            command,
            deadline: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.deadline = Some(Instant::now() + timeout);
        self
    }
}

impl From<GantryCommand> for CommandRequest {
    fn from(command: GantryCommand) -> Self {
        Self::untagged(command)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandRejection {
    /// The controller is latched in ESTOP and does not accept this command.
    EstopLatched,
    /// The RT engine had no room in its internal fixed-size request queue.
    RtQueueFull,
    /// A streamed cyclic command missed its deadline. An explicit Idle,
    /// Home or ResetEstop is required before cyclic commands are accepted.
    WatchdogLatched,
}

impl std::fmt::Display for CommandRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandRejection::EstopLatched => f.write_str("ESTOP is latched"),
            CommandRejection::RtQueueFull => f.write_str("RT command queue is full"),
            CommandRejection::WatchdogLatched => {
                f.write_str("cyclic command watchdog is latched")
            }
        }
    }
}

/// Which later request caused an accepted command to be superseded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupersededBy {
    /// Another accepted request; the identity is present when that request was
    /// tagged.
    Request(Option<CommandId>),
    /// A shutdown request ended the running session.
    Shutdown,
}

impl std::fmt::Display for SupersededBy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupersededBy::Request(Some(id)) => write!(f, "request #{id}"),
            SupersededBy::Request(None) => f.write_str("a later untagged request"),
            SupersededBy::Shutdown => f.write_str("controller shutdown"),
        }
    }
}

/// Terminal or intermediate disposition of one tagged command, reported by the
/// RT engine at the point where the disposition becomes true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandDisposition {
    /// The RT engine accepted the request at a cycle boundary.
    Accepted,
    /// The RT engine observed the command complete from drive feedback.
    Completed,
    /// The RT engine refused the request; it was not applied.
    Rejected(CommandRejection),
    /// The RT engine could not apply the request. This is distinct from an
    /// unknown outcome: a failed request was not accepted for execution.
    Failed(String),
    /// A later request or shutdown replaced this accepted request before it
    /// completed.
    Superseded(SupersededBy),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    pub id: CommandId,
    pub command: GantryCommand,
    pub disposition: CommandDisposition,
}
