//! Plain view data shared by the controller supervisor and the terminal UI.

use std::time::{Duration, Instant};

use motor_controller::frontend::cmd::GantryCommand;
use motor_controller::rt::engine::RtState;

/// An observation older than this is visibly marked stale.
pub const FRESH_FOR: Duration = Duration::from_millis(750);
pub const MAX_EVENTS: usize = 250;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lifecycle {
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed(String),
}

impl Lifecycle {
    pub fn label(&self) -> &'static str {
        match self {
            Lifecycle::Stopped => "STOPPED",
            Lifecycle::Starting => "STARTING",
            Lifecycle::Running => "RUNNING",
            Lifecycle::Stopping => "STOPPING",
            Lifecycle::Failed(_) => "FAILED",
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Lifecycle::Starting | Lifecycle::Running | Lifecycle::Stopping
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Test,
    Demo,
}

impl Profile {
    pub fn label(self) -> &'static str {
        match self {
            Profile::Test => "test (nodes 1, 3)",
            Profile::Demo => "demo (PD4 / PD4-C)",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Profile::Test => Profile::Demo,
            Profile::Demo => Profile::Test,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeView {
    pub node_id: u8,
    pub axis: String,
    pub role: String,
    pub device_name: String,
    pub nmt: String,
    pub cia402: String,
    pub mode: String,
    pub position_mm: f64,
    pub velocity_mm_s: f64,
    pub torque_nm: f64,
    pub error_mm: f64,
    pub feedback_valid: bool,
    pub estop_latched: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusView {
    pub load_percent: f64,
    pub peak_load_percent: f64,
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub can_errors: u64,
    pub feedback_timeouts: u64,
    pub cycle_overruns: u64,
    pub dropped_events: u64,
    pub bitrate_bps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimingView {
    pub cycle: u64,
    pub expected_ns: u64,
    pub actual_ns: u64,
    pub jitter_ns: i64,
    pub execution_ns: u64,
    pub missed_periods: u64,
    pub overrun: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandState {
    /// Queued at the frontend; RT has not yet reported whether it accepted it.
    Submitted,
    /// RT accepted the request at a cycle boundary.
    Accepted,
    Completed,
    Rejected(String),
    Failed(String),
    Superseded(String),
    OutcomeUnknown(String),
    /// An unknown outcome explicitly acknowledged by the operator. This does
    /// not claim the command failed or did not move the machine.
    Recovered,
}

impl CommandState {
    pub fn is_pending(&self) -> bool {
        matches!(self, CommandState::Submitted | CommandState::Accepted)
    }

    pub fn label(&self) -> String {
        match self {
            CommandState::Submitted => "submitted — awaiting RT acceptance".into(),
            CommandState::Accepted => "accepted by RT — awaiting completion".into(),
            CommandState::Completed => "completed (observed from drive feedback)".into(),
            CommandState::Rejected(reason) => format!("rejected: {reason}"),
            CommandState::Failed(reason) => format!("failed: {reason}"),
            CommandState::Superseded(by) => format!("superseded by {by} before completion"),
            CommandState::OutcomeUnknown(reason) => format!("outcome unknown: {reason}"),
            CommandState::Recovered => {
                "outcome unknown acknowledged by operator (result still unconfirmed)".into()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandRecord {
    pub id: u64,
    pub label: String,
    pub summary: String,
    pub command: GantryCommand,
    pub state: CommandState,
    pub at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    pub seq: u64,
    pub at: Instant,
    pub severity: Severity,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct View {
    pub revision: u64,
    pub lifecycle: Lifecycle,
    /// True while a session owns an unjoined engine thread, even after a
    /// failed stop. Starting another session is forbidden until this is false.
    pub session_owned: bool,
    pub generation: u64,
    pub profile: Option<Profile>,
    pub interface: String,
    pub session_started: Option<Instant>,
    pub rt_state: Option<RtState>,
    pub estop_latched: Option<bool>,
    pub nodes: Vec<NodeView>,
    pub cycle: Option<u64>,
    pub nodes_received: Option<Instant>,
    pub bus: Option<BusView>,
    pub timing: Option<TimingView>,
    pub command: Option<CommandRecord>,
    pub events: Vec<LogEntry>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            revision: 0,
            lifecycle: Lifecycle::Stopped,
            session_owned: false,
            generation: 0,
            profile: None,
            interface: String::new(),
            session_started: None,
            rt_state: None,
            estop_latched: None,
            nodes: Vec::new(),
            cycle: None,
            nodes_received: None,
            bus: None,
            timing: None,
            command: None,
            events: Vec::new(),
        }
    }
}

impl View {
    pub fn can_start(&self) -> bool {
        !self.session_owned && matches!(self.lifecycle, Lifecycle::Stopped | Lifecycle::Failed(_))
    }

    pub fn fresh(&self, now: Instant) -> bool {
        self.lifecycle == Lifecycle::Running
            && self
                .nodes_received
                .is_some_and(|at| now.saturating_duration_since(at) <= FRESH_FOR)
    }

    pub fn age_ms(&self, now: Instant) -> Option<u64> {
        self.nodes_received
            .map(|at| now.saturating_duration_since(at).as_millis() as u64)
    }

    pub fn command_pending(&self) -> bool {
        self.command
            .as_ref()
            .is_some_and(|command| command.state.is_pending())
    }

    /// Motion and reset are only offered when the controller is running, the
    /// view is current and no earlier request is still unresolved.
    pub fn command_pending_or_unknown(&self) -> bool {
        self.command.as_ref().is_some_and(|command| {
            matches!(
                command.state,
                CommandState::Submitted | CommandState::Accepted | CommandState::OutcomeUnknown(_)
            )
        })
    }

    pub fn motion_allowed(&self, now: Instant) -> bool {
        self.fresh(now) && !self.command_pending_or_unknown()
    }

    pub fn reset_allowed(&self, now: Instant) -> bool {
        self.motion_allowed(now) && self.estop_latched == Some(true)
    }

    /// Recovery is offered only for an unknown outcome and only while fresh
    /// observations are available. The operator must confirm that they have
    /// inspected the machine; acknowledging does not resolve what happened.
    pub fn recovery_allowed(&self, now: Instant) -> bool {
        self.fresh(now)
            && matches!(
                self.command.as_ref().map(|command| &command.state),
                Some(CommandState::OutcomeUnknown(_))
            )
    }

    fn push_event(&mut self, now: Instant, severity: Severity, text: impl Into<String>) {
        let seq = self.events.last().map_or(1, |event| event.seq + 1);
        self.events.push(LogEntry {
            seq,
            at: now,
            severity,
            text: text.into(),
        });
        if self.events.len() > MAX_EVENTS {
            let excess = self.events.len() - MAX_EVENTS;
            self.events.drain(0..excess);
        }
    }
}

// Kept on View so the supervisor can append lifecycle and state transitions
// without exposing the log vector for arbitrary mutation.
impl View {
    pub(crate) fn event(&mut self, now: Instant, severity: Severity, text: impl Into<String>) {
        self.push_event(now, severity, text);
    }

    pub(crate) fn reject(
        &mut self,
        now: Instant,
        id: u64,
        label: String,
        summary: String,
        reason: String,
    ) {
        self.event(
            now,
            Severity::Error,
            format!("Rejected #{id} {label}: {reason}"),
        );
        self.command = Some(CommandRecord {
            id,
            label,
            summary,
            // The command was not sent. This placeholder is never submitted.
            command: GantryCommand::default(),
            state: CommandState::Rejected(reason),
            at: now,
        });
    }
}

/// Requests accepted by the supervisor actor.
#[derive(Debug, Clone)]
pub enum Request {
    Start {
        interface: String,
        profile: Profile,
    },
    Stop,
    Command {
        id: u64,
        label: String,
        summary: String,
        command: GantryCommand,
    },
    /// Explicitly acknowledge an unknown command outcome after inspecting the
    /// machine. This unlocks new motion without claiming the old result.
    RecoverUnknown {
        id: u64,
    },
    /// Stop the controller if necessary, then terminate the supervisor.
    Quit,
}

pub fn axis_name(axis: motor_controller::axis::Axis) -> &'static str {
    match axis {
        motor_controller::axis::Axis::X => "X",
        motor_controller::axis::Axis::Y => "Y",
        motor_controller::axis::Axis::Z => "Z",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Graph,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Graph => "Graphs",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Tab::Overview => Tab::Graph,
            Tab::Graph => Tab::Overview,
        }
    }

    pub fn previous(self) -> Self {
        self.next()
    }
}

pub const MAX_HISTORY: usize = 120;

#[derive(Debug, Clone, PartialEq)]
pub struct NodeSample {
    pub node_id: u8,
    pub axis: String,
    pub position_mm: f64,
    pub velocity_mm_s: f64,
    pub error_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistorySample {
    pub at: Instant,
    pub bus_load_percent: f64,
    pub peak_bus_load_percent: f64,
    pub can_errors: u64,
    pub feedback_timeouts: u64,
    pub cycle_overruns: u64,
    pub dropped_events: u64,
    pub nodes: Vec<NodeSample>,
}
