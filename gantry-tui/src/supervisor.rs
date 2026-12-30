//! The controller supervisor owns the RT engine and frontend tasks.
//!
//! It runs on a dedicated thread. The UI only submits requests and samples an
//! immutable view, so terminal back-pressure cannot stall event collection.
//! Shutdown is not complete until the RT thread has been joined.

use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use motor_controller::consts::cfg::{DEMO_GANTRY_CFG, TEST_GANTRY_CFG};
use motor_controller::frontend::cmd::{
    CommandDisposition, CommandOutcome, CommandRequest, GantryCommand, SupersededBy,
};
use motor_controller::frontend::{
    CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, GantryFrontendError, GantryHandle,
    event::GantryEvent,
};
use motor_controller::gantry::cfg::GantryCfg;
use motor_controller::lifecycle::DriverLease;
use motor_controller::observation::NodeSnapshot;
use motor_controller::rt::cmd::channel::CmdChannel;
use motor_controller::rt::engine::RtEngine;
use motor_controller::rt::error::RtError;
use motor_controller::rt::event::event_channel;
use motor_controller::rt::feedback::CycleFeedback;
use tokio::sync::{broadcast, mpsc};
use tokio::task::{JoinHandle as TokioJoinHandle, JoinSet};
use uom::si::length::millimeter;
use uom::si::torque::newton_meter;
use uom::si::velocity::millimeter_per_second;

use crate::model::{
    BusView, CommandRecord, CommandState, Lifecycle, NodeView, Profile, Request, Severity,
    TimingView, View, axis_name,
};

const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(50);

/// Owns the supervisor thread. Dropping the handle without calling `shutdown`
/// asks the supervisor to stop the controller before it exits.
pub struct ControllerHandle {
    tx: mpsc::UnboundedSender<Request>,
    view: Arc<Mutex<Arc<View>>>,
    done: Option<std::sync::mpsc::Receiver<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ControllerHandle {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = channel();
        let view = Arc::new(Mutex::new(Arc::new(View::default())));
        let shared = Arc::clone(&view);

        let thread = std::thread::Builder::new()
            .name("gantry-supervisor".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("unable to build controller supervisor runtime");
                runtime.block_on(async move {
                    let mut actor = Actor::new(rx, shared);
                    actor.run().await;
                });
                let _ = done_tx.send(());
            })
            .expect("unable to start controller supervisor thread");

        Self {
            tx,
            view,
            done: Some(done_rx),
            thread: Some(thread),
        }
    }

    pub fn view(&self) -> Arc<View> {
        self.view
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn send(&self, request: Request) -> bool {
        self.tx.send(request).is_ok()
    }

    /// Request a graceful stop and wait for the supervisor. The timeout is
    /// slightly longer than the supervisor's own shutdown deadline.
    pub fn shutdown(mut self) {
        let _ = self.tx.send(Request::Quit);
        if let Some(done) = self.done.as_ref() {
            match done.recv_timeout(STOP_TIMEOUT + Duration::from_secs(1)) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => {
                    // The supervisor did not confirm shutdown. Do not join a
                    // stuck RT thread; process exit is the last-resort fallback.
                    tracing::error!("controller supervisor did not confirm shutdown");
                    return;
                }
                Err(RecvTimeoutError::Disconnected) => {}
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ControllerHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Request::Quit);
    }
}

struct ActiveSession {
    _lease: DriverLease,
    cmd_tx: mpsc::Sender<CommandRequest>,
    event_rx: broadcast::Receiver<GantryEvent>,
    joinset: JoinSet<Result<(), GantryFrontendError>>,
    monitor: TokioJoinHandle<std::thread::Result<Result<(), RtError>>>,
    shutdown_requested: bool,
    stop_started: Option<Instant>,
}

enum Selected {
    Request(Option<Request>),
    Event(Option<Result<Box<GantryEvent>, broadcast::error::RecvError>>),
    Joined(Result<std::thread::Result<Result<(), RtError>>, tokio::task::JoinError>),
    Tick,
}

struct Actor {
    requests: mpsc::UnboundedReceiver<Request>,
    shared: Arc<Mutex<Arc<View>>>,
    view: View,
    active: Option<ActiveSession>,
    dirty: bool,
    next_generation: u64,
    next_command_id: u64,
    quitting: bool,
}

impl Actor {
    fn new(requests: mpsc::UnboundedReceiver<Request>, shared: Arc<Mutex<Arc<View>>>) -> Self {
        Self {
            requests,
            shared,
            view: View::default(),
            active: None,
            dirty: false,
            next_generation: 0,
            next_command_id: 0,
            quitting: false,
        }
    }

    async fn run(&mut self) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            let selected = if let Some(active) = self.active.as_mut() {
                tokio::select! {
                    request = self.requests.recv() => Selected::Request(request),
                    event = active.event_rx.recv() => Selected::Event(Some(event.map(Box::new))),
                    result = &mut active.monitor => Selected::Joined(result),
                    _ = tick.tick() => Selected::Tick,
                }
            } else {
                tokio::select! {
                    request = self.requests.recv() => Selected::Request(request),
                    _ = tick.tick() => Selected::Tick,
                }
            };

            match selected {
                Selected::Request(Some(request)) => self.handle_request(request),
                Selected::Request(None) => {
                    // The UI disappeared. Treat it like a quit request.
                    self.quitting = true;
                    if self.active.is_some() && self.view.lifecycle == Lifecycle::Running {
                        self.request_stop();
                    } else if self.active.is_none() {
                        break;
                    }
                }
                Selected::Event(Some(Ok(event))) => self.handle_event(*event),
                Selected::Event(Some(Err(broadcast::error::RecvError::Lagged(count)))) => {
                    let now = Instant::now();
                    self.view.event(
                        now,
                        Severity::Warning,
                        format!(
                            "Missed {count} controller updates; node data is stale until the next snapshot"
                        ),
                    );
                    self.view.nodes_received = None;
                    self.dirty = true;
                }
                Selected::Event(Some(Err(broadcast::error::RecvError::Closed))) => {
                    self.view.event(
                        Instant::now(),
                        Severity::Warning,
                        "Controller event stream closed",
                    );
                    self.dirty = true;
                }
                Selected::Event(None) => {}
                Selected::Joined(result) => self.handle_rt_exit(result),
                Selected::Tick => self.on_tick(),
            }

            self.publish(false);
            if self.quitting {
                match &self.view.lifecycle {
                    Lifecycle::Stopped => break,
                    _ if self.active.is_none() => break,
                    Lifecycle::Failed(reason) => {
                        // A stop attempt already timed out; process exit is the
                        // fallback. Never report the engine as stopped.
                        tracing::error!(%reason, "quitting with an unconfirmed engine stop");
                        break;
                    }
                    _ => {}
                }
            }
        }
        self.publish(true);
    }

    fn publish(&mut self, force: bool) {
        if !self.dirty && !force {
            return;
        }
        self.view.revision = self.view.revision.wrapping_add(1);
        let snapshot = Arc::new(self.view.clone());
        *self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
        self.dirty = false;
    }

    fn handle_request(&mut self, request: Request) {
        match request {
            Request::Start { interface, profile } => self.start(interface.trim(), profile),
            Request::Stop => self.request_stop(),
            Request::Command {
                id,
                label,
                summary,
                command,
            } => self.submit_command(id, label, summary, command),
            Request::RecoverUnknown { id } => self.recover_unknown(id),
            Request::Quit => {
                self.quitting = true;
                if self.active.is_some()
                    && (self.view.lifecycle == Lifecycle::Running
                        || self.view.lifecycle == Lifecycle::Starting)
                {
                    self.request_stop();
                }
            }
        }
    }

    fn start(&mut self, interface: &str, profile: Profile) {
        let now = Instant::now();
        if self.active.is_some() || self.view.lifecycle.is_active() {
            self.view.event(
                now,
                Severity::Warning,
                "Start ignored: a controller session already exists",
            );
            self.dirty = true;
            return;
        }
        if interface.is_empty() {
            self.view.lifecycle = Lifecycle::Failed("CAN interface must not be empty".into());
            self.view
                .event(now, Severity::Error, "Start failed: CAN interface is empty");
            self.dirty = true;
            return;
        }

        self.next_generation += 1;
        let generation = self.next_generation;
        self.view.lifecycle = Lifecycle::Starting;
        self.view.generation = generation;
        self.view.profile = Some(profile);
        self.view.interface = interface.to_owned();
        self.view.session_started = Some(now);
        self.view.rt_state = None;
        self.view.estop_latched = None;
        self.view.nodes.clear();
        self.view.cycle = None;
        self.view.nodes_received = None;
        self.view.bus = None;
        self.view.timing = None;
        self.view.command = None;
        self.view.event(
            now,
            Severity::Info,
            format!("Starting session {generation} on {interface}"),
        );
        self.dirty = true;

        match self.create_session(interface, profile) {
            Ok(session) => {
                self.active = Some(session);
                self.view.session_owned = true;
                self.view.lifecycle = Lifecycle::Running;
                self.view.event(
                    now,
                    Severity::Info,
                    format!("Controller session {generation} running"),
                );
            }
            Err(error) => {
                self.view.lifecycle = Lifecycle::Failed(error.clone());
                self.view
                    .event(now, Severity::Error, format!("Start failed: {error}"));
            }
        }
        self.dirty = true;
    }

    fn create_session(&self, interface: &str, profile: Profile) -> Result<ActiveSession, String> {
        let lease = DriverLease::acquire(interface, "gantry-tui").map_err(|error| error.to_string())?;
        let cfg: GantryCfg = match profile {
            Profile::Test => TEST_GANTRY_CFG,
            Profile::Demo => DEMO_GANTRY_CFG,
        };
        let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()
            .map_err(|error| format!("command channel: {error}"))?;
        let (rt_event_tx, rt_event_rx) =
            event_channel(EVENT_CH_SIZE).map_err(|error| format!("event channel: {error}"))?;

        let rt_handle = RtEngine::try_start(interface.to_owned(), rt_cmd_rx, rt_event_tx, cfg)
            .map_err(|error| match error {
                RtError::CanSocket(source) => format!("CAN interface {interface}: {source}"),
                other => other.to_string(),
            })?;

        let frontend =
            GantryFrontend::start_on(&tokio::runtime::Handle::current(), rt_cmd_tx, rt_event_rx);
        let GantryHandle {
            cmd_tx,
            event_rx,
            joinset,
        } = frontend;
        let monitor = tokio::task::spawn_blocking(move || rt_handle.join());

        Ok(ActiveSession {
            _lease: lease,
            cmd_tx,
            event_rx,
            joinset,
            monitor,
            shutdown_requested: false,
            stop_started: None,
        })
    }

    fn request_stop(&mut self) {
        let now = Instant::now();
        let Some(active) = self.active.as_mut() else {
            if self.view.lifecycle != Lifecycle::Stopped {
                self.view.lifecycle = Lifecycle::Stopped;
                self.dirty = true;
            }
            return;
        };
        if active.shutdown_requested {
            return;
        }
        active.shutdown_requested = true;
        active.stop_started = Some(now);
        self.view.lifecycle = Lifecycle::Stopping;
        self.view.event(
            now,
            Severity::Info,
            "Shutdown requested; waiting for RT thread to exit",
        );
        match active
            .cmd_tx
            .try_send(CommandRequest::untagged(GantryCommand::Shutdown))
        {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Reserve the shutdown path from a full frontend queue.
                let cmd_tx = active.cmd_tx.clone();
                tokio::spawn(async move {
                    if cmd_tx
                        .send(CommandRequest::untagged(GantryCommand::Shutdown))
                        .await
                        .is_err()
                    {
                        tracing::error!("unable to submit shutdown to controller");
                    }
                });
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.view.lifecycle = Lifecycle::Failed(
                    "cannot submit shutdown: controller command channel closed".into(),
                );
                self.view.event(
                    now,
                    Severity::Error,
                    "Shutdown request could not be submitted; engine stop is unconfirmed",
                );
            }
        }
        self.dirty = true;
    }

    fn submit_command(&mut self, id: u64, label: String, summary: String, command: GantryCommand) {
        let now = Instant::now();
        if self.view.lifecycle != Lifecycle::Running || self.active.is_none() {
            self.view
                .reject(now, id, label, summary, "controller is not running".into());
            self.dirty = true;
            return;
        }
        if self.view.command_pending_or_unknown() {
            self.view.reject(
                now,
                id,
                label,
                summary,
                "an earlier request is still unresolved".into(),
            );
            self.dirty = true;
            return;
        }
        if matches!(command, GantryCommand::Shutdown) {
            self.view.reject(
                now,
                id,
                label,
                summary,
                "shutdown is a lifecycle action".into(),
            );
            self.dirty = true;
            return;
        }

        let is_idle = matches!(command, GantryCommand::Idle);
        let is_reset = matches!(command, GantryCommand::ResetEstop);
        if !is_idle {
            if !self.view.fresh(now) {
                self.view.reject(
                    now,
                    id,
                    label,
                    summary,
                    "observations are stale or no node snapshot has arrived".into(),
                );
                self.dirty = true;
                return;
            }
            if self.view.estop_latched == Some(true) && !is_reset {
                self.view
                    .reject(now, id, label, summary, "ESTOP is latched".into());
                self.dirty = true;
                return;
            }
            if is_reset && self.view.estop_latched != Some(true) {
                self.view
                    .reject(now, id, label, summary, "no ESTOP latch is reported".into());
                self.dirty = true;
                return;
            }
        }

        self.next_command_id = self.next_command_id.max(id);
        let record = CommandRecord {
            id,
            label: label.clone(),
            summary: summary.clone(),
            command: command.clone(),
            state: CommandState::Submitted,
            at: now,
        };
        self.view.command = Some(record);
        let active = self.active.as_mut().expect("checked above");
        match active
            .cmd_tx
            .try_send(CommandRequest::tagged(id, command.clone()))
        {
            Ok(()) => {
                self.view.event(
                    now,
                    Severity::Warning,
                    format!("Submitted #{id} {label}: {summary} (awaiting RT acceptance)"),
                );
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.view.command = Some(CommandRecord {
                    id,
                    label,
                    summary,
                    command,
                    state: CommandState::Rejected("controller command queue is full".into()),
                    at: now,
                });
                self.view.event(
                    now,
                    Severity::Error,
                    format!("Command #{id} was not submitted: queue full"),
                );
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.view.command = Some(CommandRecord {
                    id,
                    label,
                    summary,
                    command,
                    state: CommandState::Rejected("controller command channel is closed".into()),
                    at: now,
                });
                self.view.event(
                    now,
                    Severity::Error,
                    format!("Command #{id} was not submitted: controller channel closed"),
                );
            }
        }
        self.dirty = true;
    }

    fn recover_unknown(&mut self, id: u64) {
        let now = Instant::now();
        if self.view.lifecycle != Lifecycle::Running {
            self.view.event(
                now,
                Severity::Warning,
                format!("Acknowledgement for #{id} ignored: controller is not running"),
            );
            self.dirty = true;
            return;
        }
        if !self.view.fresh(now) {
            self.view.event(
                now,
                Severity::Warning,
                format!(
                    "Acknowledgement for #{id} ignored: fresh observations are required before unlocking motion"
                ),
            );
            self.dirty = true;
            return;
        }
        let matches = self.view.command.as_ref().is_some_and(|record| {
            record.id == id && matches!(record.state, CommandState::OutcomeUnknown(_))
        });
        if matches {
            if let Some(record) = self.view.command.as_mut() {
                record.state = CommandState::Recovered;
            }
            self.view.event(
                now,
                Severity::Warning,
                format!(
                    "Operator acknowledged unknown outcome of #{id}; motion unlocked without confirming what the command did"
                ),
            );
        } else {
            self.view.event(
                now,
                Severity::Warning,
                format!("Acknowledgement for #{id} ignored: that request has no unknown outcome"),
            );
        }
        self.dirty = true;
    }

    fn apply_outcome(&mut self, outcome: CommandOutcome, now: Instant) {
        let Some((record_id, label)) = self
            .view
            .command
            .as_ref()
            .map(|record| (record.id, record.label.clone()))
        else {
            self.view.event(
                now,
                Severity::Warning,
                format!("Outcome for #{} ignored: no tracked command", outcome.id),
            );
            return;
        };
        if record_id != outcome.id {
            self.view.event(
                now,
                Severity::Warning,
                format!(
                    "Outcome for #{} ignored: current request is #{record_id}",
                    outcome.id
                ),
            );
            return;
        }

        let record = self.view.command.as_mut().expect("checked above");
        let mut log = None;
        match outcome.disposition {
            CommandDisposition::Accepted => {
                if matches!(
                    record.state,
                    CommandState::Submitted | CommandState::OutcomeUnknown(_)
                ) {
                    record.state = CommandState::Accepted;
                    log = Some((
                        Severity::Info,
                        format!("Command #{record_id} {label} accepted by RT"),
                    ));
                }
            }
            CommandDisposition::Completed => {
                if matches!(
                    record.state,
                    CommandState::Submitted
                        | CommandState::Accepted
                        | CommandState::OutcomeUnknown(_)
                        | CommandState::Recovered
                ) {
                    record.state = CommandState::Completed;
                    log = Some((
                        Severity::Info,
                        format!("Command #{record_id} {label} completed (RT outcome)"),
                    ));
                }
            }
            CommandDisposition::Rejected(reason) => {
                if matches!(
                    record.state,
                    CommandState::Submitted
                        | CommandState::Accepted
                        | CommandState::OutcomeUnknown(_)
                        | CommandState::Recovered
                ) {
                    record.state = CommandState::Rejected(reason.to_string());
                    log = Some((
                        Severity::Warning,
                        format!("Command #{record_id} {label} rejected by RT: {reason}"),
                    ));
                }
            }
            CommandDisposition::Failed(reason) => {
                if matches!(
                    record.state,
                    CommandState::Submitted
                        | CommandState::Accepted
                        | CommandState::OutcomeUnknown(_)
                        | CommandState::Recovered
                ) {
                    record.state = CommandState::Failed(reason.clone());
                    log = Some((
                        Severity::Error,
                        format!("Command #{record_id} {label} failed before execution: {reason}"),
                    ));
                }
            }
            CommandDisposition::Superseded(by) => {
                if matches!(
                    record.state,
                    CommandState::Submitted
                        | CommandState::Accepted
                        | CommandState::OutcomeUnknown(_)
                        | CommandState::Recovered
                ) {
                    let text = match by {
                        SupersededBy::Request(Some(next)) => format!("request #{next}"),
                        SupersededBy::Request(None) => "a later request".to_string(),
                        SupersededBy::Shutdown => "controller shutdown".to_string(),
                    };
                    record.state = CommandState::Superseded(text.clone());
                    log = Some((
                        Severity::Warning,
                        format!(
                            "Command #{record_id} {label} superseded by {text} before completion"
                        ),
                    ));
                }
            }
        }
        if let Some((severity, text)) = log {
            self.view.event(now, severity, text);
        }
    }

    fn handle_event(&mut self, event: GantryEvent) {
        let now = Instant::now();
        match event {
            GantryEvent::Nodes(snapshot) => self.apply_nodes(snapshot, now),
            GantryEvent::Telemetry(feedback) | GantryEvent::Feedback(feedback) => {
                self.apply_feedback(&feedback);
            }
            GantryEvent::Operational => {
                self.view.event(
                    now,
                    Severity::Info,
                    "All configured motors reported operational",
                );
            }
            GantryEvent::Configuring => {
                self.view.event(
                    now,
                    Severity::Info,
                    "Drive configuration/reconfiguration in progress",
                );
            }
            GantryEvent::Error => {
                self.view
                    .event(now, Severity::Error, "RT engine reported an error");
                if self
                    .view
                    .command
                    .as_ref()
                    .is_some_and(|c| c.state.is_pending())
                {
                    if let Some(command) = self.view.command.as_mut() {
                        command.state = CommandState::OutcomeUnknown(
                            "RT reported an error while awaiting completion".into(),
                        );
                    }
                    self.view.event(
                        now,
                        Severity::Error,
                        "Outstanding command outcome is unknown; new motion is locked until the operator acknowledges it",
                    );
                }
            }
            GantryEvent::CommandOutcome(outcome) => self.apply_outcome(outcome, now),
            GantryEvent::CommandCompleted(command) => {
                // Legacy completion notification. It also serves as a fallback
                // when a tagged terminal outcome was lost in the event ring.
                let mut completed = None;
                let mut mismatched = false;
                if let Some(record) = self.view.command.as_mut() {
                    let can_resolve = matches!(
                        record.state,
                        CommandState::Submitted
                            | CommandState::Accepted
                            | CommandState::OutcomeUnknown(_)
                            | CommandState::Recovered
                    );
                    if can_resolve && record.command == command {
                        record.state = CommandState::Completed;
                        completed = Some((record.id, record.label.clone()));
                    } else if record.state.is_pending() {
                        mismatched = true;
                    }
                }
                if let Some((id, label)) = completed {
                    self.view.event(
                        now,
                        Severity::Info,
                        format!("Command #{id} {label} completed (drive feedback)"),
                    );
                } else if mismatched {
                    self.view.event(
                        now,
                        Severity::Warning,
                        "A different command completed than the one awaiting a result",
                    );
                }
            }
            GantryEvent::Shutdown => {
                self.view.event(
                    now,
                    Severity::Info,
                    "RT engine acknowledged shutdown; waiting for thread exit",
                );
            }
            GantryEvent::StateFeedback => {}
        }
        self.dirty = true;
    }

    fn apply_feedback(&mut self, feedback: &CycleFeedback) {
        let bus = feedback.bus();
        self.view.bus = Some(BusView {
            load_percent: bus.bus_load_percent,
            peak_load_percent: bus.peak_bus_load_percent,
            tx_frames: bus.tx_frames,
            rx_frames: bus.rx_frames,
            can_errors: bus.can_errors,
            feedback_timeouts: bus.feedback_timeouts,
            cycle_overruns: bus.cycle_overruns,
            dropped_events: bus.dropped_events,
            bitrate_bps: bus.bitrate_bps,
        });
        let timing = feedback.timing();
        self.view.timing = Some(TimingView {
            cycle: timing.cycle_number(),
            expected_ns: timing.expected_ns(),
            actual_ns: timing.actual_ns(),
            jitter_ns: timing.jitter_ns(),
            execution_ns: timing.execution_ns(),
            missed_periods: timing.missed_periods(),
            overrun: timing.is_overrun(),
        });
        self.dirty = true;
    }

    fn apply_nodes(&mut self, snapshot: NodeSnapshot, now: Instant) {
        let nodes: Vec<_> = snapshot
            .nodes
            .iter()
            .map(|node| NodeView {
                node_id: node.node_id,
                axis: axis_name(node.axis).into(),
                role: node.role.to_string(),
                device_name: node.device_name.into(),
                nmt: format!("{:?}", node.nmt_state),
                cia402: format!("{:?}", node.cia402_state),
                mode: format!("{:?}", node.opmode),
                position_mm: node.position.get::<millimeter>(),
                velocity_mm_s: node.velocity.get::<millimeter_per_second>(),
                torque_nm: node.torque.get::<newton_meter>(),
                error_mm: node.tracking_error.position.get::<millimeter>(),
                feedback_valid: node.feedback_valid,
                estop_latched: node.estop_latched,
            })
            .collect();

        let mut transitions = Vec::new();
        for node in &nodes {
            if let Some(old) = self
                .view
                .nodes
                .iter()
                .find(|old| old.node_id == node.node_id)
            {
                if old.nmt != node.nmt {
                    transitions.push((
                        Severity::Info,
                        format!("Node {} NMT {} -> {}", node.node_id, old.nmt, node.nmt),
                    ));
                }
                if old.cia402 != node.cia402 {
                    transitions.push((
                        Severity::Warning,
                        format!(
                            "Node {} CiA 402 {} -> {}",
                            node.node_id, old.cia402, node.cia402
                        ),
                    ));
                }
                if old.feedback_valid != node.feedback_valid {
                    let severity = if node.feedback_valid {
                        Severity::Info
                    } else {
                        Severity::Error
                    };
                    transitions.push((
                        severity,
                        format!(
                            "Node {} feedback {}",
                            node.node_id,
                            if node.feedback_valid {
                                "valid"
                            } else {
                                "invalid for current cycle"
                            }
                        ),
                    ));
                }
            }
        }
        for (severity, text) in transitions {
            self.view.event(now, severity, text);
        }
        if self.view.nodes.len() != nodes.len() {
            self.view.event(
                now,
                Severity::Info,
                format!("Managing {} configured CANopen node(s)", nodes.len()),
            );
        }

        if self.view.estop_latched != Some(snapshot.estop_latched) {
            let text = if snapshot.estop_latched {
                "ESTOP latched by controller"
            } else {
                "ESTOP latch cleared by controller"
            };
            self.view.event(
                now,
                if snapshot.estop_latched {
                    Severity::Error
                } else {
                    Severity::Info
                },
                text,
            );
            if snapshot.estop_latched
                && self
                    .view
                    .command
                    .as_ref()
                    .is_some_and(|c| c.state.is_pending())
            {
                if let Some(command) = self.view.command.as_mut() {
                    command.state = CommandState::OutcomeUnknown(
                        "ESTOP became latched while awaiting completion".into(),
                    );
                }
                self.view.event(
                    now,
                    Severity::Error,
                    "Outstanding command outcome is unknown; new motion is locked until the operator acknowledges it",
                );
            }
        }

        self.view.nodes = nodes;
        self.view.cycle = Some(snapshot.cycle);
        self.view.rt_state = Some(snapshot.rt_state);
        self.view.estop_latched = Some(snapshot.estop_latched);
        self.view.nodes_received = Some(now);
        self.dirty = true;
    }

    fn on_tick(&mut self) {
        let now = Instant::now();
        if let Some(active) = self.active.as_ref()
            && active.shutdown_requested
            && self.view.lifecycle == Lifecycle::Stopping
            && active
                .stop_started
                .is_some_and(|at| now.duration_since(at) >= STOP_TIMEOUT)
        {
            self.view.lifecycle = Lifecycle::Failed(
                "engine stop not confirmed within 3 s; do not assume the machine is safe".into(),
            );
            self.view.event(
                now,
                Severity::Error,
                "Engine stop was not confirmed; RT thread is still unjoined",
            );
            self.dirty = true;
        }
        if self.view.lifecycle == Lifecycle::Running
            && self
                .view
                .command
                .as_ref()
                .is_some_and(|c| c.state.is_pending())
            && self
                .view
                .nodes_received
                .is_none_or(|at| now.duration_since(at) >= OBSERVATION_TIMEOUT)
        {
            if let Some(command) = self.view.command.as_mut() {
                command.state = CommandState::OutcomeUnknown(
                    "no fresh observations arrived while awaiting completion".into(),
                );
            }
            self.view.event(
                now,
                Severity::Error,
                "Command outcome is unknown because observations stopped; new motion is locked",
            );
            self.dirty = true;
        }
    }

    fn handle_rt_exit(
        &mut self,
        result: Result<std::thread::Result<Result<(), RtError>>, tokio::task::JoinError>,
    ) {
        let now = Instant::now();
        let Some(mut active) = self.active.take() else {
            return;
        };
        active.joinset.abort_all();
        self.view.session_owned = false;

        let was_stopping = active.shutdown_requested;
        let result = match result {
            Ok(result) => result,
            Err(join_error) => {
                self.view.lifecycle =
                    Lifecycle::Failed(format!("RT thread monitor failed: {join_error}"));
                self.view.event(
                    now,
                    Severity::Error,
                    format!("Unable to join RT thread: {join_error}"),
                );
                self.dirty = true;
                return;
            }
        };
        match result {
            Ok(Ok(())) if was_stopping => {
                if self
                    .view
                    .command
                    .as_ref()
                    .is_some_and(|c| c.state.is_pending())
                    && let Some(command) = self.view.command.as_mut()
                {
                    command.state =
                        CommandState::OutcomeUnknown("engine stopped before completion".into());
                }
                self.view.lifecycle = Lifecycle::Stopped;
                self.view.rt_state = None;
                self.view.event(
                    now,
                    Severity::Info,
                    format!(
                        "Session {} stopped; RT thread joined and frontend tasks cancelled",
                        self.view.generation
                    ),
                );
            }
            Ok(Ok(())) => {
                self.view.lifecycle =
                    Lifecycle::Failed("RT engine exited without a shutdown request".into());
                self.view.rt_state = None;
                self.view.event(
                    now,
                    Severity::Error,
                    "RT engine exited unexpectedly; session is no longer running",
                );
            }
            Ok(Err(error)) => {
                self.view.lifecycle = Lifecycle::Failed(format!("RT engine error: {error}"));
                self.view.rt_state = None;
                self.view
                    .event(now, Severity::Error, format!("RT engine failed: {error}"));
            }
            Err(panic) => {
                let message = if let Some(text) = panic.downcast_ref::<&str>() {
                    (*text).to_owned()
                } else if let Some(text) = panic.downcast_ref::<String>() {
                    text.clone()
                } else {
                    "unknown panic payload".into()
                };
                self.view.lifecycle = Lifecycle::Failed(format!("RT thread panicked: {message}"));
                self.view.rt_state = None;
                self.view.event(
                    now,
                    Severity::Error,
                    format!("RT thread panicked: {message}"),
                );
            }
        }
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NodeView, Severity};

    fn actor_with_command(state: CommandState) -> Actor {
        let (_tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Mutex::new(Arc::new(View::default())));
        let mut actor = Actor::new(rx, shared);
        let now = Instant::now();
        actor.view.lifecycle = Lifecycle::Running;
        actor.view.session_owned = true;
        actor.view.nodes_received = Some(now);
        actor.view.nodes = vec![NodeView {
            node_id: 1,
            axis: "X".into(),
            role: "master".into(),
            device_name: "test".into(),
            nmt: "Operational".into(),
            cia402: "OperationEnabled".into(),
            mode: "NoChange".into(),
            position_mm: 0.0,
            velocity_mm_s: 0.0,
            torque_nm: 0.0,
            error_mm: 0.0,
            feedback_valid: true,
            estop_latched: false,
        }];
        actor.view.estop_latched = Some(false);
        actor.view.command = Some(CommandRecord {
            id: 7,
            label: "Home".into(),
            summary: "all".into(),
            command: GantryCommand::Home,
            state,
            at: now,
        });
        actor
    }

    fn outcome(id: u64, disposition: CommandDisposition) -> CommandOutcome {
        CommandOutcome {
            id,
            command: GantryCommand::Home,
            disposition,
        }
    }

    #[test]
    fn tagged_outcomes_follow_the_request_identity_through_all_dispositions() {
        let mut actor = actor_with_command(CommandState::Submitted);
        actor.apply_outcome(outcome(7, CommandDisposition::Accepted), Instant::now());
        assert_eq!(
            actor.view.command.as_ref().unwrap().state,
            CommandState::Accepted
        );
        assert!(!actor.view.motion_allowed(Instant::now()));

        actor.apply_outcome(outcome(7, CommandDisposition::Completed), Instant::now());
        assert_eq!(
            actor.view.command.as_ref().unwrap().state,
            CommandState::Completed
        );
        assert!(actor.view.motion_allowed(Instant::now()));

        for disposition in [
            CommandDisposition::Rejected(
                motor_controller::frontend::cmd::CommandRejection::EstopLatched,
            ),
            CommandDisposition::Failed("no room".into()),
            CommandDisposition::Superseded(SupersededBy::Request(Some(8))),
        ] {
            let mut actor = actor_with_command(CommandState::Accepted);
            actor.apply_outcome(outcome(7, disposition.clone()), Instant::now());
            let state = &actor.view.command.as_ref().unwrap().state;
            match disposition {
                CommandDisposition::Rejected(reason) => {
                    assert_eq!(state, &CommandState::Rejected(reason.to_string()))
                }
                CommandDisposition::Failed(reason) => {
                    assert_eq!(state, &CommandState::Failed(reason))
                }
                CommandDisposition::Superseded(_) => {
                    assert!(matches!(state, CommandState::Superseded(_)))
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn outcome_for_another_request_never_changes_the_tracked_request() {
        let mut actor = actor_with_command(CommandState::Accepted);
        actor.apply_outcome(outcome(99, CommandDisposition::Completed), Instant::now());
        assert_eq!(
            actor.view.command.as_ref().unwrap().state,
            CommandState::Accepted
        );
        assert!(
            actor
                .view
                .events
                .iter()
                .any(|event| event.text.contains("Outcome for #99 ignored"))
        );
    }

    #[test]
    fn unknown_outcome_requires_fresh_observations_and_explicit_acknowledgement() {
        let now = Instant::now();
        let mut actor = actor_with_command(CommandState::OutcomeUnknown("reply lost".into()));
        assert!(actor.view.recovery_allowed(now));
        assert!(!actor.view.motion_allowed(now));

        let mut stale = actor_with_command(CommandState::OutcomeUnknown("reply lost".into()));
        stale.view.nodes_received = Some(now - Duration::from_secs(2));
        assert!(!stale.view.recovery_allowed(now));
        stale.recover_unknown(7);
        assert!(matches!(
            stale.view.command.as_ref().unwrap().state,
            CommandState::OutcomeUnknown(_)
        ));

        actor.recover_unknown(7);
        assert_eq!(
            actor.view.command.as_ref().unwrap().state,
            CommandState::Recovered
        );
        assert!(actor.view.motion_allowed(now));
        assert!(
            actor
                .view
                .events
                .iter()
                .any(|event| event.severity == Severity::Warning
                    && event.text.contains("without confirming"))
        );
    }

    #[test]
    fn late_rt_outcome_can_resolve_a_previously_unknown_request() {
        let mut actor = actor_with_command(CommandState::OutcomeUnknown("reply lost".into()));
        actor.apply_outcome(
            outcome(
                7,
                CommandDisposition::Rejected(
                    motor_controller::frontend::cmd::CommandRejection::EstopLatched,
                ),
            ),
            Instant::now(),
        );
        assert_eq!(
            actor.view.command.as_ref().unwrap().state,
            CommandState::Rejected("ESTOP is latched".into())
        );
    }
}
