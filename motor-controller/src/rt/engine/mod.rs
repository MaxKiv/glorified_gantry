pub mod cycle;
pub mod fds;

use std::thread::JoinHandle;
use std::time::Instant;

use socketcan::{CanSocket, EmbeddedFrame, Frame, Socket};
use tracing::{debug, error, info, trace, warn};
use uom::si::{f64::Length, length::millimeter};

use crate::{
    canopen::{CanOpen, frame::CanOpenFrame},
    consts::RT_CONFIG,
    fifo::Fifo,
    frontend::{
        cmd::{
            CommandDisposition, CommandId, CommandOutcome, CommandRejection, CommandRequest,
            GantryCommand, SupersededBy,
        },
        event::GantryEvent,
    },
    gantry::{Gantry, cfg::GantryCfg, setpoint::GantrySetpoint},
    motor::ctx::TickCtx,
    rt::{
        cmd::channel::CmdReceiver,
        engine::{
            cycle::{CyclePhase, CycleState},
            fds::RtEngineFds,
        },
        error::RtError,
        event::EventSender,
        feedback::CycleFeedback,
        timerfd::{TimerFd, TimerType},
    },
    telemetry::{BusStatistics, CanBusCounters},
    trajectory::GantryTrajectory,
};

const CMD_CHANNEL_SIZE: usize = RT_CONFIG.cmd_channel_size;
const CMD_QUEUE_SIZE: usize = RT_CONFIG.cmd_channel_size;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RtState {
    #[default]
    Idle,
    SingleCycle,
    Cyclic,
    Reconfiguring,
    StartingUp,
    Faulted,
    Shutdown,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MotorSetpoint {
    // TPDO
    pub control_word: u16,
    pub operation_mode: i8,
    pub target_position: i32,
    pub target_velocity: i32,
    pub target_torque: i16,
}

struct ActiveTrajectory {
    trajectory: GantryTrajectory,
    started_at: Option<Instant>,
    start_positions: [Option<Length>; 3],
    duration: std::time::Duration,
    final_applied: bool,
}

pub struct RtEngine {
    can_interface: String,
    canopen: CanOpen,

    // Frontend Channels
    /// Command channel Frontend -> RtEngine
    cmd_channel_rx: CmdReceiver<CMD_CHANNEL_SIZE>,
    /// FIFO GantryCommand stack for later consumption
    cmd_queue: Fifo<CommandRequest, CMD_QUEUE_SIZE>,
    /// Event channel RtEngine -> Frontend
    event_tx: EventSender<GantryEvent>,

    state: RtState,

    // axi: [Option<GantryAxis>; Axis::COUNT],
    // sync_timer: TimerFd,
    // feedback_timer: TimerFd,
    // const_rt_cfg: ConstRtEngineConfig,
    cfg: GantryCfg,
    gantry: Gantry,

    current_cmd: GantryCommand,
    current_request_id: Option<CommandId>,
    operational_reported: bool,
    active_command_completed: bool,
    estop_latched: bool,
    cyclic_deadline: Option<Instant>,
    watchdog_latched: bool,
    active_trajectory: Option<ActiveTrajectory>,

    stats: BusStatistics,
    last_can_counters: CanBusCounters,
    last_bus_sample: Instant,
    started_at: Instant,
    last_telemetry: Instant,

    fds: RtEngineFds,
    cycle_state: CycleState,
}

impl RtEngine {
    pub fn start(
        can_interface: String,
        cmd_rx: CmdReceiver<CMD_CHANNEL_SIZE>,
        event_tx: EventSender<GantryEvent>,
        gantry_cfg: GantryCfg,
    ) -> JoinHandle<Result<(), RtError>> {
        Self::try_start(can_interface, cmd_rx, event_tx, gantry_cfg)
            .expect("Unable to start RT engine")
    }

    /// Fallible counterpart to [`RtEngine::start`].
    ///
    /// Socket and timer setup happen on the caller's thread, before the RT
    /// thread is spawned, so a bad interface is reported as an error rather
    /// than a panic or a silently absent engine.
    pub fn try_start(
        can_interface: String,
        cmd_rx: CmdReceiver<CMD_CHANNEL_SIZE>,
        event_tx: EventSender<GantryEvent>,
        gantry_cfg: GantryCfg,
    ) -> Result<JoinHandle<Result<(), RtError>>, RtError> {
        trace!(system = "RtEngine", "start()");

        trace!(system = "RtEngine", "Opening CAN socket");
        let can = CanSocket::open(&can_interface).map_err(RtError::CanSocket)?;
        can.set_nonblocking(true).map_err(RtError::CanSocket)?;
        let canopen = CanOpen::new(can);

        // Constructs a new sync cycle timer
        // implemented as absolute monotonic clock
        let sync_timer =
            TimerFd::from_period_monotonic("Sync", RT_CONFIG.cycle_period, TimerType::Absolute)
                .map_err(|_| RtError::Timer)?;

        // Constructs a new feedback timer
        // implemented as relative monotonic clock
        let feedback_timer = TimerFd::from_period_monotonic(
            "Feedback",
            RT_CONFIG.feedback_period,
            TimerType::Relative,
        )
        .map_err(|_| RtError::Timer)?;
        trace!(system = "RtEngine", "Timers Constructed");

        // Construct poll FDs
        let sync_fd = sync_timer.fd();
        let feedback_fd = feedback_timer.fd();
        let can_fd = canopen.raw_fd();
        let cmd_fd = cmd_rx.fd();

        let fds = RtEngineFds::new(
            sync_timer,
            feedback_timer,
            libc::pollfd {
                fd: feedback_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cmd_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: can_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: sync_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        );

        // construct gantry
        trace!(system = "RtEngine", "Constructing Gantry");
        let gantry = Gantry::with_cfg(gantry_cfg.clone());

        let now = Instant::now();
        let stats = BusStatistics {
            bitrate_bps: RT_CONFIG.can_bitrate_bps,
            ..BusStatistics::default()
        };
        let mut rt = Self {
            can_interface,
            canopen,
            cmd_channel_rx: cmd_rx,
            state: RtState::default(),
            cmd_queue: Fifo::<CommandRequest, CMD_QUEUE_SIZE>::new(),
            cycle_state: CycleState::new(),
            current_cmd: GantryCommand::default(),
            current_request_id: None,
            operational_reported: false,
            active_command_completed: false,
            estop_latched: false,
            cyclic_deadline: None,
            watchdog_latched: false,
            active_trajectory: None,
            stats,
            last_can_counters: CanBusCounters::default(),
            last_bus_sample: now,
            started_at: now,
            last_telemetry: now,
            event_tx,
            cfg: gantry_cfg,
            gantry,
            fds,
        };

        // Spawn RT engine thread
        trace!(system = "RtEngine", "Spawning run() thread");
        Ok(std::thread::spawn(move || rt.run()))
    }

    fn run(&mut self) -> Result<(), RtError> {
        debug!(system = "RtEngine", "RT run() Thread started");

        // Arm SYNC timer
        self.fds.sync_timer.arm().map_err(|_| RtError::Timer)?;

        // Main RT loop
        loop {
            // NOTE: anything here triggers on every poll() resulution
            // So after CAN RX, Timer expirations, CMD RX, etc

            // Error condition
            debug!(
                system = "RtEngine",
                "RT loop start in state: {:?}", self.state
            );
            match self.state {
                RtState::StartingUp => {
                    // Gantry Starting up
                    // TODO:? Handle here or in cia402motor?
                }
                RtState::Reconfiguring => {
                    // Gantry Reconfiguring
                    // TODO:? Handle here or in cia402motor?
                }
                RtState::Faulted => {
                    self.to_safe_state();
                }
                RtState::Shutdown => {
                    break; // Exit from main rt loop
                }
                _ => {
                    // Intentionally empty
                }
            }

            // Schedule non-i/o work for all governed axi (and thus their motors)
            trace!(system = "RtEngine", "ticking Gantry");
            {
                let mut ctx = TickCtx::new(&mut self.canopen);
                self.gantry.tick(&mut ctx);
            }
            self.emit_status_events();

            // Send queued SDO requests promptly outside cyclic mode. During
            // cyclic operation SDOs are sent only in the SDO window below.
            if self.state != RtState::Cyclic {
                self.canopen.send_single_sdo();
            }

            // Wait for event to happen: Poll FDs. Outside cyclic mode use a
            // short timeout so newly queued SDOs are dispatched promptly.
            trace!(system = "RtEngine", "Start polling fds");
            let poll_timeout_ms = if self.state == RtState::Cyclic { -1 } else { 1 };
            if self.fds.poll(poll_timeout_ms) < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    trace!(system = "RtEngine", "poll Interrupted");
                    continue;
                }
                error!("poll failed: {error}");
                self.to_error_state("poll failed");
            }

            // Drain CAN
            if self.fds.can_frame_received() {
                trace!(system = "RtEngine", "CAN RX: process_can_rx()");
                self.process_can_rx();
            }
            // Drain Frontend CMDs
            if self.fds.cmd_received() {
                trace!(system = "RtEngine", "CMD RX: process_can_rx()");
                self.process_cmd_rx();
            }

            // Handle timing events.
            if self.cycle_state.phase == CyclePhase::WaitingForTpdo {
                trace!(system = "RtEngine", "CyclePhase = WaitingForTpdo");
                if self.gantry.all_cycle_tpdo_received() {
                    trace!(
                        system = "RtEngine",
                        "all TPDO received! -> sync_feedback_received()"
                    );
                    self.sync_feedback_received();
                } else if self.fds.feedback_deadline_elapsed() {
                    trace!(
                        system = "RtEngine",
                        "TPDO deadline elapsed -> feedback_deadline_exceeded()"
                    );
                    self.feedback_deadline_exceeded();
                }
            }

            if self.fds.sync_timer_elapsed() {
                trace!(
                    system = "RtEngine",
                    "sync_timer_elapsed -> start_sync_cycle()"
                );
                self.start_sync_cycle()?;
            }

            // Service SDO
            // This sends at most 1 SDO call out to a device, in an attempt to guarantee never
            // exceeding the synchronisation window
            trace!(system = "RtEngine", "service SDO");
            let send_sdo_now = self.state != RtState::Cyclic
                || self.cycle_state.phase == CyclePhase::SdoWindow
                // During startup/PDO remap the drives are pre-operational and
                // emit no TPDOs, so service configuration SDOs promptly.
                || !self.gantry.all_motors_operational();
            if send_sdo_now {
                self.canopen.send_single_sdo();
            }

            trace!(system = "RtEngine", "RT engine looping\n");
        }

        warn!("RT engine shutting down...");
        Ok(())
    }

    fn process_can_rx(&mut self) {
        // Drain all currently queued CAN frames (bounded to avoid starving
        // timers if the bus is saturated). Reading only a single frame per
        // poll made a multi-drive SYNC response miss the feedback deadline.
        const MAX_FRAMES_PER_POLL: usize = 64;
        for _ in 0..MAX_FRAMES_PER_POLL {
            // Read raw can frame
            match self.canopen.read_raw_frame() {
                Ok(frame) => {
                    trace!(
                        system = "CAN",
                        can_id = frame.raw_id(),
                        dlc = frame.data().len(),
                        "CAN RX"
                    );

                    // Try parse into CANOpen data frame
                    let Ok(parsed) = CanOpenFrame::from_canframe(frame) else {
                        self.stats.can_errors = self.stats.can_errors.saturating_add(1);
                        warn!(
                            system = "CAN",
                            can_id = frame.raw_id(),
                            "Unable to parse CAN RX frame"
                        );
                        continue;
                    };
                    trace!(system = "CAN", frame = ?parsed, "CAN RX Parsed");

                    // Dispatch adressed messages to their recipient
                    if let Some(msg_id) = parsed.node_id {
                        for axis in self.gantry.get_axi_mut() {
                            if axis
                                .managed_node_ids()
                                .find(|node| *node == msg_id)
                                .is_some()
                            {
                                axis.process_canopen_msg(parsed);
                                break;
                            }
                        }
                    } else {
                        // Ignore broadcast CANOpen frame
                    }
                }

                Err(error) => {
                    // Ignore WouldBlock and stop draining this batch.
                    if error.kind() == std::io::ErrorKind::WouldBlock {
                        break;
                    }
                    error!("CAN RX error: {error}");
                    self.stats.can_errors = self.stats.can_errors.saturating_add(1);
                }
            }
        }
    }

    fn process_cmd_rx(&mut self) {
        debug!("process_cmd_rx");
        // Drain command queue into internal state transition queue
        // the commands in the internal queue will be drained and and acted upon at the start of a
        // SYNC cycle
        match self.cmd_channel_rx.drain() {
            Ok(drain) => {
                trace!("Drain success");
                for request in drain {
                    if let Err(crate::fifo::error::FifoError::Full(rejected)) =
                        self.cmd_queue.push(request)
                    {
                        error!("RT CMD RX unable to push {:?}", rejected);
                        if let Some(id) = rejected.id {
                            // Cannot call a `&mut self` helper while the
                            // command-channel drain borrow is live.
                            self.event_tx
                                .push(GantryEvent::CommandOutcome(CommandOutcome {
                                    id,
                                    command: rejected.command,
                                    disposition: CommandDisposition::Failed(
                                        CommandRejection::RtQueueFull.to_string(),
                                    ),
                                }));
                            self.event_tx.notify();
                        }
                    }

                    debug!("RT pushed cmd request -> {}", self.cmd_queue);
                }
            }
            Err(err) => {
                error!("Unable to drain command queue: {:?}", err);
            }
        }
    }

    /// Report a command disposition without allocating or blocking. Only
    /// tagged requests produce outcomes; untagged requests keep the original
    /// legacy notification behaviour.
    fn emit_command_outcome(
        &mut self,
        id: CommandId,
        command: GantryCommand,
        disposition: CommandDisposition,
    ) {
        self.event_tx
            .push(GantryEvent::CommandOutcome(CommandOutcome {
                id,
                command,
                disposition,
            }));
        self.event_tx.notify();
    }

    fn start_sync_cycle(&mut self) -> Result<(), RtError> {
        // Reset SYNC timer and count whole periods missed before this wake-up.
        // A single expiration is normal regardless of small scheduling jitter;
        // only coalesced expirations represent a missed control period.
        let sync_expirations = self.fds.sync_timer.reset().map_err(|_| RtError::Timer)?;
        self.cycle_state
            .note_sync_timer_expirations(sync_expirations);
        if sync_expirations > 1 {
            self.stats.cycle_overruns = self
                .stats
                .cycle_overruns
                .saturating_add(sync_expirations.saturating_sub(1));
        }

        // Reset per-cycle TPDO reception tracking
        self.gantry.on_cycle_start();

        // Make sure any unfinished phase from an overrun/missing TPDO is
        // closed cleanly before transitioning into the next cycle.
        match self.cycle_state.phase {
            CyclePhase::SdoWindow | CyclePhase::CycleEnd => {}
            CyclePhase::WaitingForTpdo => {
                if self.gantry.all_motors_operational() {
                    self.stats.feedback_timeouts = self.stats.feedback_timeouts.saturating_add(1);
                }
                self.cycle_state.on_feedback_deadline_elapsed();
            }
            CyclePhase::SendingSync => {
                self.cycle_state
                    .transition_cycle_phase(CyclePhase::WaitingForTpdo);
                if self.gantry.all_motors_operational() {
                    self.stats.feedback_timeouts = self.stats.feedback_timeouts.saturating_add(1);
                }
                self.cycle_state.on_feedback_deadline_elapsed();
            }
            CyclePhase::ReceivedTpdo => {
                self.cycle_state
                    .transition_cycle_phase(CyclePhase::SentRpdo);
                self.cycle_state
                    .transition_cycle_phase(CyclePhase::SdoWindow);
            }
            CyclePhase::SentRpdo => {
                self.cycle_state
                    .transition_cycle_phase(CyclePhase::SdoWindow);
            }
        }

        // Calculate timing metrics for previous cycle
        self.cycle_state
            .transition_cycle_phase(CyclePhase::CycleEnd);

        // Start new SYNC cycle
        self.cycle_state
            .transition_cycle_phase(CyclePhase::SendingSync);

        // Drain all queued commands at the cycle boundary. Newer cyclic
        // setpoints replace older ones in the same cycle (latest-value
        // semantics), which keeps the RT loop responsive under streaming.
        let mut processed_command = false;
        while let Ok(request) = self.cmd_queue.pop() {
            processed_command = true;
            let deadline = request.deadline;
            let cmd = request.command;
            let is_shutdown = matches!(cmd, GantryCommand::Shutdown);
            let accepted = match &cmd {
                GantryCommand::CyclicSetpoint(gantry_setpoint) => {
                    if !self.estop_latched && !self.watchdog_latched {
                        self.gantry.new_gantry_setpoint(gantry_setpoint.clone());
                        self.active_trajectory = None;
                        self.state = RtState::Cyclic;
                    }
                    !self.estop_latched && !self.watchdog_latched
                }
                GantryCommand::Setpoint(gantry_setpoint) => {
                    if !self.estop_latched {
                        self.gantry.new_gantry_setpoint(gantry_setpoint.clone());
                        self.active_trajectory = None;
                        if self.state == RtState::Cyclic {
                            self.state = RtState::SingleCycle;
                        }
                    }
                    !self.estop_latched
                }
                GantryCommand::Trajectory(trajectory) => {
                    if !self.estop_latched {
                        self.begin_trajectory(trajectory.clone());
                        self.state = RtState::Cyclic;
                    }
                    !self.estop_latched
                }
                GantryCommand::ResetEstop => {
                    self.estop_latched = false;
                    self.gantry.reset_estop();
                    self.state = RtState::SingleCycle;
                    true
                }
                GantryCommand::Home => {
                    if !self.estop_latched {
                        self.gantry
                            .new_gantry_setpoint(GantrySetpoint::new_home_all_axis());
                        self.active_trajectory = None;
                        self.set_rt_state(RtState::SingleCycle);
                    }
                    !self.estop_latched
                }
                GantryCommand::Idle => {
                    self.gantry.new_gantry_setpoint(GantrySetpoint::new_idle());
                    self.active_trajectory = None;
                    self.set_rt_state(RtState::Idle);
                    true
                }
                GantryCommand::Shutdown => {
                    info!("RT shutting down on frontend command");
                    self.set_rt_state(RtState::Shutdown);
                    true
                }
            };

            if accepted {
                if matches!(&cmd, GantryCommand::CyclicSetpoint(_)) {
                    self.cyclic_deadline = deadline;
                } else {
                    self.cyclic_deadline = None;
                    if matches!(
                        &cmd,
                        GantryCommand::Idle
                            | GantryCommand::Home
                            | GantryCommand::ResetEstop
                            | GantryCommand::Setpoint(_)
                    ) {
                        self.watchdog_latched = false;
                    }
                }

                // A newly accepted request replaces an outstanding command.
                // Report that displacement explicitly before announcing the
                // new request, so consumers never wait forever for the old one.
                if !self.active_command_completed
                    && let Some(previous_id) = self.current_request_id
                {
                    let superseded_by = if is_shutdown {
                        SupersededBy::Shutdown
                    } else {
                        SupersededBy::Request(request.id)
                    };
                    self.emit_command_outcome(
                        previous_id,
                        self.current_cmd.clone(),
                        CommandDisposition::Superseded(superseded_by),
                    );
                }

                if let Some(id) = request.id {
                    self.emit_command_outcome(id, cmd.clone(), CommandDisposition::Accepted);
                }
                self.active_command_completed = false;
                self.current_cmd = cmd.clone();
                self.current_request_id = request.id;

                if is_shutdown {
                    if let Some(id) = request.id {
                        self.emit_command_outcome(id, cmd.clone(), CommandDisposition::Completed);
                    }
                    self.active_command_completed = true;
                    self.event_tx.push(GantryEvent::Shutdown);
                    self.event_tx.notify();
                }
            } else {
                warn!(
                    system = "RtEngine",
                    "Ignoring command while ESTOP is latched: {:?}", cmd
                );
                if let Some(id) = request.id {
                    let reason = if self.estop_latched {
                        CommandRejection::EstopLatched
                    } else {
                        CommandRejection::WatchdogLatched
                    };
                    self.emit_command_outcome(
                        id,
                        cmd.clone(),
                        CommandDisposition::Rejected(reason),
                    );
                }
            }
            if is_shutdown {
                break;
            }
        }

        if processed_command && self.state != RtState::Shutdown {
            // Let motors schedule any required CiA402 transition / PDO remap
            // before this cycle's RPDO is built.
            {
                let mut ctx = TickCtx::new(&mut self.canopen);
                self.gantry.tick(&mut ctx);
            }
        }

        // A streamed cyclic command is a lease, not a permanent setpoint.
        // Expiry is evaluated by the RT thread so a stalled or vanished
        // frontend cannot leave the last velocity or torque command active.
        if self
            .cyclic_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.cyclic_deadline = None;
            self.watchdog_latched = true;
            self.gantry.new_gantry_setpoint(GantrySetpoint::new_idle());
            self.active_trajectory = None;
            self.set_rt_state(RtState::Idle);
            if !self.active_command_completed
                && let Some(id) = self.current_request_id.take()
            {
                self.emit_command_outcome(
                    id,
                    self.current_cmd.clone(),
                    CommandDisposition::Failed("cyclic command watchdog expired".into()),
                );
            }
            self.current_cmd = GantryCommand::Idle;
            self.active_command_completed = true;
            warn!(system = "RtEngine", "cyclic command watchdog expired; motors commanded idle");
        }

        if self.active_trajectory.is_some()
            && !self.estop_latched
            && self.state != RtState::Shutdown
        {
            self.update_trajectory_setpoints();
        }

        // Write SYNC
        self.canopen.send_sync().map_err(|e| RtError::CanOpen(e))?;

        // Setup feedback timer
        self.fds
            .feedback_timer
            .arm_once()
            .map_err(|_| RtError::Timer)?;

        // Bookkeeping
        self.cycle_state
            .transition_cycle_phase(CyclePhase::WaitingForTpdo);

        // Control flow continues in on_sync_feedback(), or feedback_deadline_exceeded(), depending
        // on whether feedback actually arrived

        Ok(())
    }

    fn begin_trajectory(&mut self, trajectory: GantryTrajectory) {
        let now = Instant::now();
        let feedback = self.gantry.get_gantry_feedback();
        let start_positions = [
            feedback.x.as_ref().map(|a| a.master.pos),
            feedback.y.as_ref().map(|a| a.master.pos),
            feedback.z.as_ref().map(|a| a.master.pos),
        ];
        let duration =
            trajectory.duration(start_positions[0], start_positions[1], start_positions[2]);
        let trajectory_for_sample = trajectory.clone();
        self.active_trajectory = Some(ActiveTrajectory {
            trajectory,
            started_at: None,
            start_positions,
            duration,
            final_applied: false,
        });
        let _ = now;
        // Apply the first setpoint immediately so the mode switch/remap is
        // scheduled with the correct target type.
        let mut gantry_setpoint = GantrySetpoint {
            x: None,
            y: None,
            z: None,
        };
        if let (Some(axis_traj), Some(axis_cfg)) = (&trajectory_for_sample.x, &self.cfg.x) {
            gantry_setpoint.x = Some(axis_traj.sample(
                start_positions[0].unwrap_or_default(),
                std::time::Duration::ZERO,
                &axis_cfg.scaling,
            ));
        }
        if let (Some(axis_traj), Some(axis_cfg)) = (&trajectory_for_sample.y, &self.cfg.y) {
            gantry_setpoint.y = Some(axis_traj.sample(
                start_positions[1].unwrap_or_default(),
                std::time::Duration::ZERO,
                &axis_cfg.scaling,
            ));
        }
        if let (Some(axis_traj), Some(axis_cfg)) = (&trajectory_for_sample.z, &self.cfg.z) {
            gantry_setpoint.z = Some(axis_traj.sample(
                start_positions[2].unwrap_or_default(),
                std::time::Duration::ZERO,
                &axis_cfg.scaling,
            ));
        }
        self.gantry.new_gantry_setpoint(gantry_setpoint);
    }

    fn update_trajectory_setpoints(&mut self) {
        // Wait until all drives are actually operating in the trajectory's
        // cyclic mode (i.e. any required PDO remap finished) before advancing
        // the trajectory clock.
        if self
            .active_trajectory
            .as_ref()
            .is_some_and(|t| t.started_at.is_none())
        {
            let (x, y, z) = self
                .active_trajectory
                .as_ref()
                .map(|t| {
                    (
                        t.trajectory.x.is_some(),
                        t.trajectory.y.is_some(),
                        t.trajectory.z.is_some(),
                    )
                })
                .unwrap_or((false, false, false));
            if !self.gantry.axes_in_cyclic_mode(x, y, z)
                || !self.gantry.axes_in_active_opmode(x, y, z)
            {
                return;
            }
            if let Some(active) = self.active_trajectory.as_mut() {
                active.started_at = Some(Instant::now());
            }
        }
        let Some(active) = self.active_trajectory.as_ref() else {
            return;
        };
        if active.final_applied {
            return;
        }
        let started_at = active.started_at.unwrap_or_else(Instant::now);
        let elapsed = started_at.elapsed();
        let trajectory = active.trajectory.clone();
        let start_positions = active.start_positions;
        let finished = elapsed >= active.duration;
        let mut gantry_setpoint = GantrySetpoint {
            x: None,
            y: None,
            z: None,
        };
        if let (Some(axis_traj), Some(axis_cfg)) = (&trajectory.x, &self.cfg.x) {
            gantry_setpoint.x = Some(axis_traj.sample(
                start_positions[0].unwrap_or_default(),
                elapsed,
                &axis_cfg.scaling,
            ));
        }
        if let (Some(axis_traj), Some(axis_cfg)) = (&trajectory.y, &self.cfg.y) {
            gantry_setpoint.y = Some(axis_traj.sample(
                start_positions[1].unwrap_or_default(),
                elapsed,
                &axis_cfg.scaling,
            ));
        }
        if let (Some(axis_traj), Some(axis_cfg)) = (&trajectory.z, &self.cfg.z) {
            gantry_setpoint.z = Some(axis_traj.sample(
                start_positions[2].unwrap_or_default(),
                elapsed,
                &axis_cfg.scaling,
            ));
        }
        self.gantry.new_gantry_setpoint(gantry_setpoint);
        if finished && let Some(active) = self.active_trajectory.as_mut() {
            active.final_applied = true;
        }
    }

    fn trigger_estop(&mut self) {
        if self.estop_latched {
            return;
        }
        self.estop_latched = true;
        self.active_trajectory = None;
        self.gantry.do_e_stop();
        // Apply the quick-stop controlword immediately for this cycle.
        {
            let mut ctx = TickCtx::new(&mut self.canopen);
            self.gantry.tick(&mut ctx);
        }
        self.event_tx.push(GantryEvent::Error);
        self.event_tx.notify();
    }

    fn update_bus_statistics(&mut self) {
        let now = Instant::now();
        let current = self.canopen.io_counters();
        let delta = current.delta_since(&self.last_can_counters);
        let window = now.duration_since(self.last_bus_sample);
        self.stats.tx_frames = current.tx_frames;
        self.stats.rx_frames = current.rx_frames;
        self.stats.tx_bytes = current.tx_bytes;
        self.stats.rx_bytes = current.rx_bytes;
        self.stats.elapsed = now.duration_since(self.started_at);

        let window_secs = window.as_secs_f64();
        if window_secs > 0.0 && self.stats.bitrate_bps > 0 {
            let bits = delta.wire_bits() as f64;
            let capacity = self.stats.bitrate_bps as f64 * window_secs;
            let load = (bits / capacity * 100.0).clamp(0.0, 100.0);
            self.stats.bus_load_percent = load;
            if load > self.stats.peak_bus_load_percent {
                self.stats.peak_bus_load_percent = load;
            }
        }
        self.last_can_counters = current;
        self.last_bus_sample = now;
    }

    fn feedback_deadline_exceeded(&mut self) {
        // Check timer expirations
        let expirations = self
            .fds
            .feedback_timer
            .expirations()
            .expect("TimerFD read failed");

        // Check if we missed any
        if expirations != 1 {
            error!("RT overrun: {} feedback timer expirations", expirations);
        }

        self.stats.feedback_timeouts = self.stats.feedback_timeouts.saturating_add(1);
        let cycle_timing = self.cycle_state.get_cycle_timing();
        error!(
            system = "RtEngine",
            feedback_timeout = true,
            timing = %cycle_timing,
            "Device feedback did not arrive in time"
        );

        self.cycle_state.on_feedback_deadline_elapsed();
    }

    fn sync_feedback_received(&mut self) {
        debug!(system = "RtEngine", "sync_feedback_received",);

        // TPDOs are in, bookkeeping
        self.cycle_state
            .transition_cycle_phase(CyclePhase::ReceivedTpdo);

        // Calculate axis skew
        let skew = self.gantry.get_axi_skew();
        debug!(system = "RtEngine", "Axis skew: {}", skew);

        // ESTOP if axis skew is too large (latched until ResetEstop).
        if !self.estop_latched
            && skew.exceeds(Length::new::<millimeter>(RT_CONFIG.max_axis_skew_mm))
        {
            error!(
                system = "RtEngine",
                skew = %skew,
                limit_mm = RT_CONFIG.max_axis_skew_mm,
                "Excessive axis skew detected -> ESTOP"
            );
            self.trigger_estop();
        }

        for axis in self.gantry.get_axi_mut() {
            axis.on_sync_feedback();
        }

        // Collect RPDO for each motor in the gantry
        debug!(system = "RtEngine", "Collect & Transmit RPDO",);
        for axis in self.gantry.get_axi_ref() {
            let axis_rpdos = axis.get_rpdos();

            // Send each RPDO over can,
            // NOTE: regarding timing, this means setpoints arrive sequentially
            // at the motors within 1-5ms delay.
            // In profile modes motors act immediately on new setpoints
            // In cyclic modes the motors wait for the next SYNC
            if let Err(err) = self
                .canopen
                .send_motor_rpdoset(axis_rpdos.master, &axis.master.id)
            {
                self.stats.can_errors = self.stats.can_errors.saturating_add(1);
                warn!(system = "RtEngine", node = axis.master.id.node_id.u8(), error = ?err, "Unable to send RPDO set");
            }
            if let Some(ref slave) = axis.slave {
                assert!(
                    axis_rpdos.slave.is_some(),
                    "RtEngine - axis.get_rpdos() returns None for slave axis, but axis.slave is_some()"
                );
                if let Err(err) = self
                    .canopen
                    .send_motor_rpdoset(axis_rpdos.slave.unwrap(), &slave.id)
                {
                    self.stats.can_errors = self.stats.can_errors.saturating_add(1);
                    warn!(system = "RtEngine", node = slave.id.node_id.u8(), error = ?err, "Unable to send RPDO set");
                }
            }
        }

        self.cycle_state
            .transition_cycle_phase(CyclePhase::SentRpdo);

        self.update_bus_statistics();

        // Construct CycleFeedback for async consumption
        let gantry_feedback = self.gantry.get_gantry_feedback();
        let cycle_timing = self.cycle_state.get_cycle_timing();
        let cycle_feedback =
            CycleFeedback::new_with_statistics(cycle_timing, skew, gantry_feedback, self.stats);
        self.event_tx
            .push(GantryEvent::Feedback(cycle_feedback.clone()));

        // Periodic telemetry event + structured log line.
        if self.last_telemetry.elapsed() >= RT_CONFIG.telemetry_period {
            self.last_telemetry = Instant::now();
            info!(
                system = "RtEngine",
                cycle = cycle_timing.cycle_number(),
                timing = %cycle_timing,
                skew = %cycle_feedback.skew(),
                bus_load_percent = self.stats.bus_load_percent,
                peak_bus_load_percent = self.stats.peak_bus_load_percent,
                tracking_x = cycle_feedback.tracking_error().map(|e| e.to_string()),
                "telemetry"
            );
            self.event_tx.push(GantryEvent::Telemetry(cycle_feedback));
            let nodes = crate::observation::NodeSnapshot {
                cycle: cycle_timing.cycle_number(),
                rt_state: self.state,
                estop_latched: self.estop_latched,
                watchdog_latched: self.watchdog_latched,
                nodes: self.gantry.collect_node_list(),
            };
            self.event_tx.push(GantryEvent::Nodes(nodes));
        }
        // Notify async side
        self.event_tx.notify();

        // Enter "SDO window" cycle phase
        self.cycle_state
            .transition_cycle_phase(CyclePhase::SdoWindow);

        // The SDO window is further picked up in the main RT loop
    }

    fn emit_status_events(&mut self) {
        let mut notify = false;

        if !self.operational_reported && self.gantry.all_motors_operational() {
            self.operational_reported = true;
            info!(system = "RtEngine", "All motors operational");
            self.event_tx.push(GantryEvent::Operational);
            notify = true;
        }

        if !self.active_command_completed {
            let completed = match &self.current_cmd {
                GantryCommand::Home => self.gantry.all_motors_home_complete(),
                GantryCommand::Setpoint(setpoint) | GantryCommand::CyclicSetpoint(setpoint) => {
                    self.gantry.setpoints_complete_for(setpoint)
                }
                GantryCommand::Trajectory(_) => self.active_trajectory.as_ref().is_some_and(|t| {
                    t.started_at
                        .is_some_and(|start| start.elapsed() >= t.duration)
                        && self.gantry.setpoint_axes_complete(
                            t.trajectory.x.is_some(),
                            t.trajectory.y.is_some(),
                            t.trajectory.z.is_some(),
                        )
                }),
                GantryCommand::ResetEstop => {
                    !self.estop_latched && self.gantry.all_motors_operational()
                }
                GantryCommand::Idle => self.gantry.all_motors_deenergised(),
                _ => false,
            };
            if completed {
                self.active_command_completed = true;
                if matches!(self.current_cmd, GantryCommand::Trajectory(_)) {
                    self.active_trajectory = None;
                }
                info!(
                    system = "RtEngine",
                    command = ?self.current_cmd,
                    "Command completed"
                );
                if let Some(id) = self.current_request_id {
                    self.event_tx
                        .push(GantryEvent::CommandOutcome(CommandOutcome {
                            id,
                            command: self.current_cmd.clone(),
                            disposition: CommandDisposition::Completed,
                        }));
                }
                self.event_tx
                    .push(GantryEvent::CommandCompleted(self.current_cmd.clone()));
                notify = true;
            }
        }

        if notify {
            self.event_tx.notify();
        }
    }

    fn to_error_state(&mut self, arg: &'static str) {
        error!(system = "RtEngine", error = arg, "RT engine fault");
        self.do_e_stop();
        self.set_rt_state(RtState::Faulted);
    }

    fn to_safe_state(&mut self) {
        self.do_e_stop();

        self.set_rt_state(RtState::Shutdown);
    }

    fn set_rt_state(&mut self, new_state: RtState) {
        self.state = new_state;
    }

    fn do_e_stop(&mut self) {
        self.estop_latched = true;
        self.gantry.do_e_stop();
        self.state = RtState::Faulted;
    }
}
