//! Keyboard-driven UI state, kept separate from terminal I/O for tests.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use motor_controller::axis::Axis;
use motor_controller::consts::cfg::{DEMO_GANTRY_CFG, TEST_GANTRY_CFG};
use motor_controller::frontend::cmd::GantryCommand;
use motor_controller::gantry::cfg::GantryCfg;
use motor_controller::operator;
use motor_controller::trajectory::{AxisTrajectory, GantryTrajectory};
use uom::si::acceleration::meter_per_second_squared;
use uom::si::f64::{Acceleration, Length, Velocity};
use uom::si::length::millimeter;
use uom::si::velocity::meter_per_second;

use crate::model::{
    HistorySample, Lifecycle, MAX_HISTORY, NodeSample, Profile, Request, Tab, View,
};

#[derive(Debug, Clone)]
pub enum Action {
    Send(Request),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Normal,
    Warning,
}

#[derive(Debug, Clone)]
pub struct Notice {
    pub text: String,
    pub severity: Severity,
    pub until: Instant,
}

#[derive(Debug, Clone)]
pub struct PendingCommand {
    pub label: String,
    pub summary: String,
    pub command: GantryCommand,
}

#[derive(Debug, Clone)]
pub struct Confirm {
    pub title: String,
    pub body: Vec<String>,
    pub action: ConfirmAction,
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    Command(PendingCommand),
    RecoverUnknown { id: u64 },
    Start(StartForm),
    Stop,
    Quit,
}

#[derive(Debug, Clone)]
pub struct StartForm {
    pub interface: String,
    pub profile: Profile,
    pub focus_interface: bool,
}

impl StartForm {
    fn new() -> Self {
        let interface = match std::env::var("CAN_INTERFACE")
            .or_else(|_| std::env::var("CAN_IFACE"))
            .ok()
            .as_deref()
        {
            Some("can0") => "can0".into(),
            _ => "vcan0".into(),
        };
        Self {
            interface,
            profile: Profile::Test,
            focus_interface: true,
        }
    }

    /// The start dialog switches between the two supported local interfaces.
    pub fn toggle_interface(&mut self) {
        self.interface = match self.interface.as_str() {
            "can0" => "vcan0".into(),
            _ => "can0".into(),
        };
    }
}

pub struct TrajectoryForm {
    pub axis: usize,
    pub field: usize,
    pub target_mm: String,
    pub velocity_mm_s: String,
    pub acceleration_mm_s2: String,
}

impl Default for TrajectoryForm {
    fn default() -> Self {
        Self {
            axis: 0,
            field: 0,
            target_mm: "10".into(),
            velocity_mm_s: "50".into(),
            acceleration_mm_s2: "500".into(),
        }
    }
}

impl TrajectoryForm {
    pub fn axis_label(&self) -> &'static str {
        match self.axis {
            0 => "X",
            1 => "Y",
            _ => "Z",
        }
    }

    fn field_mut(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.target_mm,
            1 => &mut self.velocity_mm_s,
            _ => &mut self.acceleration_mm_s2,
        }
    }

    fn text(value: &str) -> Result<f64, String> {
        let parsed = value
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("'{value}' is not a number"))?;
        if !parsed.is_finite() {
            return Err("value must be finite".into());
        }
        Ok(parsed)
    }

    pub fn build(&self) -> Result<PendingCommand, String> {
        let target = Self::text(&self.target_mm)?;
        let velocity = Self::text(&self.velocity_mm_s)?;
        let acceleration = Self::text(&self.acceleration_mm_s2)?;
        if velocity <= 0.0 || acceleration <= 0.0 {
            return Err("velocity and acceleration must be greater than zero".into());
        }
        let trajectory_axis = AxisTrajectory::CyclicPosition {
            target: Length::new::<millimeter>(target),
            max_velocity: Velocity::new::<meter_per_second>(velocity / 1000.0),
            max_acceleration: Acceleration::new::<meter_per_second_squared>(acceleration / 1000.0),
        };
        let (x, y, z) = match self.axis {
            0 => (Some(trajectory_axis), None, None),
            1 => (None, Some(trajectory_axis), None),
            _ => (None, None, Some(trajectory_axis)),
        };
        let command = GantryCommand::Trajectory(GantryTrajectory { x, y, z });
        let axis = self.axis_label();
        Ok(PendingCommand {
            label: format!("Trajectory {axis}"),
            summary: format!(
                "{axis}: target {target} mm, max {velocity} mm/s, acceleration {acceleration} mm/s²; RT-generated bounded trajectory"
            ),
            command,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ProfileForm {
    pub profile: Profile,
    pub axis: usize,
    pub field: usize,
    pub target_mm: String,
    pub velocity_mm_s: String,
}

impl ProfileForm {
    pub fn for_profile(profile: Profile) -> Self {
        Self {
            profile,
            axis: 0,
            field: 0,
            target_mm: "10".into(),
            velocity_mm_s: "50".into(),
        }
    }

    pub fn axis(&self) -> Axis {
        match self.axis {
            0 => Axis::X,
            1 => Axis::Y,
            _ => Axis::Z,
        }
    }

    pub fn axis_label(&self) -> &'static str {
        match self.axis() {
            Axis::X => "X",
            Axis::Y => "Y",
            Axis::Z => "Z",
        }
    }

    fn field_mut(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.target_mm,
            _ => &mut self.velocity_mm_s,
        }
    }

    fn text(value: &str, field: &str) -> Result<f64, String> {
        let parsed = value
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("{field} '{value}' is not a number"))?;
        if !parsed.is_finite() {
            return Err(format!("{field} must be finite"));
        }
        Ok(parsed)
    }

    pub fn build(&self) -> Result<PendingCommand, String> {
        let target = Self::text(&self.target_mm, "target")?;
        let velocity = Self::text(&self.velocity_mm_s, "profile velocity")?;
        let cfg: GantryCfg = match self.profile {
            Profile::Test => TEST_GANTRY_CFG,
            Profile::Demo => DEMO_GANTRY_CFG,
        };
        let command = operator::profile_position(
            &cfg,
            self.axis(),
            Length::new::<millimeter>(target),
            Velocity::new::<meter_per_second>(velocity / 1000.0),
        )
        .map_err(|error| error.to_string())?;
        let axis = self.axis_label();
        Ok(PendingCommand {
            label: format!("ProfilePosition {axis}"),
            summary: format!(
                "{axis}: absolute target {target} mm at profile velocity {velocity} mm/s; persistent drive target, not a bounded trajectory"
            ),
            command,
        })
    }
}

pub enum Modal {
    None,
    Help,
    Start(StartForm),
    Trajectory(TrajectoryForm),
    Profile(ProfileForm),
    Confirm(Confirm),
}

pub struct App {
    pub modal: Modal,
    pub paused: bool,
    pub scroll_back: usize,
    pub bus_history: Vec<f64>,
    pub last_revision: u64,
    pub notice: Option<Notice>,
    pub next_id: u64,
    pub should_quit: bool,
    pub started_at: Instant,
    pub tab: Tab,
    pub history: Vec<HistorySample>,
    last_generation: u64,
    initial_interface: Option<String>,
    initial_profile: Option<Profile>,
    auto_start: bool,
}

impl App {
    pub fn new(auto_start: bool) -> Self {
        Self {
            modal: Modal::None,
            paused: false,
            scroll_back: 0,
            bus_history: Vec::new(),
            last_revision: 0,
            notice: None,
            next_id: 0,
            should_quit: false,
            started_at: Instant::now(),
            tab: Tab::Overview,
            history: Vec::new(),
            last_generation: 0,
            initial_interface: None,
            initial_profile: None,
            auto_start,
        }
    }

    pub fn with_start(mut self, interface: Option<String>, profile: Option<Profile>) -> Self {
        self.initial_interface = interface;
        self.initial_profile = profile;
        self.apply_initial_start();
        self
    }

    fn apply_initial_start(&mut self) {
        if !self.auto_start {
            return;
        }
        let profile = self.initial_profile.unwrap_or(Profile::Test);
        let interface = self
            .initial_interface
            .clone()
            .or_else(|| std::env::var("CAN_INTERFACE").ok())
            .filter(|value| value == "vcan0" || value == "can0")
            .unwrap_or_else(|| "vcan0".into());
        self.auto_start = false;
        self.modal = Modal::Confirm(Confirm {
            title: "Start controller".into(),
            body: vec![
                format!("Profile: {}", profile.label()),
                format!("CAN interface: {interface}"),
                "Starting the controller may enable the drives and run their startup sequence."
                    .into(),
                "Ensure the machine is clear before continuing.".into(),
            ],
            action: ConfirmAction::Start(StartForm {
                interface,
                profile,
                focus_interface: false,
            }),
        });
    }

    pub fn observe(&mut self, view: &View) {
        if view.generation != self.last_generation {
            self.last_generation = view.generation;
            if view.session_owned {
                self.history.clear();
                self.bus_history.clear();
            }
        }
        if view.revision != self.last_revision {
            self.last_revision = view.revision;
            if let Some(bus) = view.bus {
                self.bus_history.push(bus.load_percent.clamp(0.0, 100.0));
                if self.bus_history.len() > 60 {
                    self.bus_history.remove(0);
                }
                self.history.push(HistorySample {
                    at: Instant::now(),
                    bus_load_percent: bus.load_percent,
                    peak_bus_load_percent: bus.peak_load_percent,
                    can_errors: bus.can_errors,
                    feedback_timeouts: bus.feedback_timeouts,
                    cycle_overruns: bus.cycle_overruns,
                    dropped_events: bus.dropped_events,
                    nodes: view
                        .nodes
                        .iter()
                        .map(|node| NodeSample {
                            node_id: node.node_id,
                            axis: node.axis.clone(),
                            position_mm: node.position_mm,
                            velocity_mm_s: node.velocity_mm_s,
                            error_mm: node.error_mm,
                        })
                        .collect(),
                });
                if self.history.len() > MAX_HISTORY {
                    let excess = self.history.len() - MAX_HISTORY;
                    self.history.drain(0..excess);
                }
            }
        }
        // A rejected/resolved command should not leave an old confirmation
        // open over a changed controller state.
        if view.lifecycle == Lifecycle::Stopping
            && matches!(&self.modal, Modal::Confirm(c) if matches!(c.action, ConfirmAction::Command(_)))
        {
            self.modal = Modal::None;
        }
    }

    pub fn notice(&mut self, text: impl Into<String>, severity: Severity) {
        self.notice = Some(Notice {
            text: text.into(),
            severity,
            until: Instant::now() + Duration::from_secs(4),
        });
    }

    fn send_command(&mut self, pending: PendingCommand) -> Action {
        self.next_id += 1;
        let id = self.next_id;
        self.notice(
            format!("Request #{id} {} submitted", pending.label),
            Severity::Normal,
        );
        Action::Send(Request::Command {
            id,
            label: pending.label,
            summary: pending.summary,
            command: pending.command,
        })
    }

    fn motion_gate(view: &View, now: Instant, need_estop_clear: bool) -> Result<(), String> {
        if view.lifecycle != Lifecycle::Running {
            return Err("controller is not running".into());
        }
        if view.command_pending_or_unknown() {
            return Err("an earlier request is unresolved".into());
        }
        if !view.fresh(now) {
            return Err(
                "observations are stale; motion is locked until a fresh snapshot arrives".into(),
            );
        }
        if need_estop_clear && view.estop_latched == Some(true) {
            return Err("ESTOP is latched; reset it explicitly first".into());
        }
        Ok(())
    }

    fn open_motion(
        &mut self,
        view: &View,
        now: Instant,
        title: &str,
        lines: Vec<String>,
        pending: PendingCommand,
    ) {
        if let Err(reason) = Self::motion_gate(view, now, true) {
            self.notice(reason, Severity::Warning);
            return;
        }
        self.modal = Modal::Confirm(Confirm {
            title: title.into(),
            body: lines,
            action: ConfirmAction::Command(pending),
        });
    }

    pub fn handle_key(&mut self, key: KeyEvent, view: &View, now: Instant) -> Option<Action> {
        match std::mem::replace(&mut self.modal, Modal::None) {
            Modal::None => self.normal_key(key, view, now),
            Modal::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
                ) {
                    None
                } else {
                    self.modal = Modal::Help;
                    None
                }
            }
            Modal::Start(form) => self.start_key(key, form),
            Modal::Trajectory(form) => self.trajectory_key(key, form),
            Modal::Profile(form) => self.profile_key(key, form),
            Modal::Confirm(confirm) => self.confirm_key(key, confirm),
        }
    }

    fn normal_key(&mut self, key: KeyEvent, view: &View, now: Instant) -> Option<Action> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return self.quit(view);
        }
        match key.code {
            KeyCode::Char('q') => return self.quit(view),
            KeyCode::Char('?') => {
                self.modal = Modal::Help;
            }
            KeyCode::Char('s') => {
                if view.can_start() {
                    self.modal = Modal::Start(StartForm::new());
                } else if view.lifecycle.is_active() {
                    self.notice("A controller session is already active", Severity::Warning);
                } else {
                    self.notice(
                        "Previous engine thread is still unjoined; restart is not available",
                        Severity::Warning,
                    );
                }
            }
            KeyCode::Char('x') => {
                if matches!(view.lifecycle, Lifecycle::Running | Lifecycle::Starting) {
                    self.modal = Modal::Confirm(Confirm {
                        title: "Stop controller".into(),
                        body: vec![
                            "Stop the RT engine and wait for its thread to exit.".into(),
                            "This is an orderly stop, not an emergency stop.".into(),
                            "Physical safety devices remain the protection against hazardous motion.".into(),
                        ],
                        action: ConfirmAction::Stop,
                    });
                } else {
                    self.notice("No running controller to stop", Severity::Warning);
                }
            }
            KeyCode::Char('i') => {
                if view.lifecycle == Lifecycle::Running && !view.command_pending_or_unknown() {
                    self.modal = Modal::Confirm(Confirm {
                        title: "De-energise drives (Idle)".into(),
                        body: vec![
                            "Send GantryCommand::Idle for all configured axes.".into(),
                            "This requests de-energised drives; it is not an emergency stop and may not hold the load.".into(),
                            "Allowed even when observations are stale because it does not depend on displayed measurements.".into(),
                        ],
                        action: ConfirmAction::Command(PendingCommand {
                            label: "Idle".into(),
                            summary: "de-energise all axes".into(),
                            command: GantryCommand::Idle,
                        }),
                    });
                } else {
                    self.notice(
                        "Idle is unavailable: not running or an earlier request is unresolved",
                        Severity::Warning,
                    );
                }
            }
            KeyCode::Char('h') => {
                self.open_motion(
                    view,
                    now,
                    "Home all axes",
                    vec![
                        "Send GantryCommand::Home for every configured axis.".into(),
                        "Homing moves the machine to its configured reference switches.".into(),
                        "Ensure the full travel range is clear and people are away from the gantry.".into(),
                    ],
                    PendingCommand {
                        label: "Home".into(),
                        summary: "home all axes".into(),
                        command: GantryCommand::Home,
                    },
                );
            }
            KeyCode::Char('r') => {
                if view.reset_allowed(now) {
                    self.modal = Modal::Confirm(Confirm {
                        title: "Reset latched ESTOP".into(),
                        body: vec![
                            "Clear the controller's latched emergency stop.".into(),
                            "This does not by itself command motion or re-enable drives.".into(),
                            "Confirm the cause is gone and the machine is safe before resetting."
                                .into(),
                        ],
                        action: ConfirmAction::Command(PendingCommand {
                            label: "ResetEstop".into(),
                            summary: "clear controller ESTOP latch".into(),
                            command: GantryCommand::ResetEstop,
                        }),
                    });
                } else if view.estop_latched != Some(true) {
                    self.notice(
                        "Reset unavailable: controller does not report a latched ESTOP",
                        Severity::Warning,
                    );
                } else {
                    self.notice(
                        "Reset locked: observations are stale or a request is unresolved",
                        Severity::Warning,
                    );
                }
            }
            KeyCode::Char('t') => {
                if let Err(reason) = Self::motion_gate(view, now, true) {
                    self.notice(reason, Severity::Warning);
                } else {
                    self.modal = Modal::Trajectory(TrajectoryForm::default());
                }
            }
            KeyCode::Char('m') => {
                if let Err(reason) = Self::motion_gate(view, now, true) {
                    self.notice(reason, Severity::Warning);
                } else {
                    self.modal = Modal::Profile(ProfileForm::for_profile(
                        view.profile.unwrap_or(Profile::Test),
                    ));
                }
            }
            KeyCode::Char('a') => {
                if view.recovery_allowed(now) {
                    let (id, reason) = view
                        .command
                        .as_ref()
                        .and_then(|command| match &command.state {
                            crate::model::CommandState::OutcomeUnknown(reason) => {
                                Some((command.id, reason.clone()))
                            }
                            _ => None,
                        })
                        .expect("recovery_allowed checked the state");
                    self.modal = Modal::Confirm(Confirm {
                        title: "Acknowledge unknown outcome".into(),
                        body: vec![
                            format!("Request #{id} has no confirmed outcome: {reason}."),
                            "Acknowledging does NOT establish whether it ran or failed, and does not undo any motion. Inspect the machine and its physical safety controls first.".into(),
                            "After acknowledgement, new motion may be sent. Consider sending Idle before another motion request.".into(),
                        ],
                        action: ConfirmAction::RecoverUnknown { id },
                    });
                } else if view.command.as_ref().is_some_and(|c| {
                    matches!(c.state, crate::model::CommandState::OutcomeUnknown(_))
                }) {
                    self.notice(
                        "Recovery requires current observations from the running controller",
                        Severity::Warning,
                    );
                } else {
                    self.notice(
                        "No unknown command outcome to acknowledge",
                        Severity::Warning,
                    );
                }
            }
            KeyCode::Tab => {
                self.tab = self.tab.next();
            }
            KeyCode::BackTab => {
                self.tab = self.tab.previous();
            }
            KeyCode::Char('p') => {
                self.paused = !self.paused;
                if !self.paused {
                    self.scroll_back = 0;
                }
            }
            KeyCode::PageUp => {
                self.paused = true;
                self.scroll_back = self.scroll_back.saturating_add(5);
            }
            KeyCode::PageDown => {
                self.scroll_back = self.scroll_back.saturating_sub(5);
            }
            KeyCode::End => {
                self.paused = false;
                self.scroll_back = 0;
            }
            _ => {}
        }
        None
    }

    fn quit(&mut self, view: &View) -> Option<Action> {
        if view.session_owned
            || matches!(
                view.lifecycle,
                Lifecycle::Starting | Lifecycle::Running | Lifecycle::Stopping
            )
        {
            self.modal = Modal::Confirm(Confirm {
                title: "Stop and quit".into(),
                body: vec![
                    "Stop the controller and wait for confirmation that its RT thread has exited.".into(),
                    "If shutdown cannot be confirmed, exiting the process is the last resort and does not prove the machine is safe.".into(),
                ],
                action: ConfirmAction::Quit,
            });
            None
        } else {
            self.should_quit = true;
            Some(Action::Send(Request::Quit))
        }
    }

    fn confirm_key(&mut self, key: KeyEvent, confirm: Confirm) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                self.notice("Cancelled; nothing was sent", Severity::Normal);
                None
            }
            KeyCode::Enter | KeyCode::Char('y') => match confirm.action {
                ConfirmAction::Stop => Some(Action::Send(Request::Stop)),
                ConfirmAction::Quit => {
                    self.should_quit = true;
                    Some(Action::Send(Request::Quit))
                }
                ConfirmAction::Start(form) => {
                    if form.interface.trim().is_empty() {
                        self.notice("CAN interface must not be empty", Severity::Warning);
                        self.modal = Modal::Start(form);
                        None
                    } else {
                        Some(Action::Send(Request::Start {
                            interface: form.interface.trim().into(),
                            profile: form.profile,
                        }))
                    }
                }
                ConfirmAction::Command(pending) => Some(self.send_command(pending)),
                ConfirmAction::RecoverUnknown { id } => {
                    Some(Action::Send(Request::RecoverUnknown { id }))
                }
            },
            _ => {
                self.modal = Modal::Confirm(confirm);
                None
            }
        }
    }

    fn start_key(&mut self, key: KeyEvent, mut form: StartForm) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.modal = Modal::None;
                None
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
                form.focus_interface = !form.focus_interface;
                self.modal = Modal::Start(form);
                None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                form.focus_interface = !form.focus_interface;
                self.modal = Modal::Start(form);
                None
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h') | KeyCode::Char('l') => {
                if form.focus_interface {
                    form.toggle_interface();
                } else {
                    form.profile = form.profile.toggle();
                }
                self.modal = Modal::Start(form);
                None
            }
            KeyCode::Enter => {
                if form.interface.trim().is_empty() {
                    self.notice("CAN interface must not be empty", Severity::Warning);
                    self.modal = Modal::Start(form);
                    None
                } else {
                    self.modal = Modal::Confirm(Confirm {
                        title: "Start controller".into(),
                        body: vec![
                            format!("Profile: {}", form.profile.label()),
                            format!("CAN interface: {}", form.interface.trim()),
                            "Starting may enable the drives and run their startup sequence.".into(),
                            "Confirm the machine is clear before continuing.".into(),
                        ],
                        action: ConfirmAction::Start(form),
                    });
                    None
                }
            }
            _ => {
                self.modal = Modal::Start(form);
                None
            }
        }
    }

    fn trajectory_key(&mut self, key: KeyEvent, mut form: TrajectoryForm) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.modal = Modal::None;
                None
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
                form.field = (form.field + 1) % 4;
                self.modal = Modal::Trajectory(form);
                None
            }
            KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
                form.field = (form.field + 3) % 4;
                self.modal = Modal::Trajectory(form);
                None
            }
            KeyCode::Left | KeyCode::Char('h') if form.field == 0 => {
                form.axis = (form.axis + 2) % 3;
                self.modal = Modal::Trajectory(form);
                None
            }
            KeyCode::Right | KeyCode::Char('l') if form.field == 0 => {
                form.axis = (form.axis + 1) % 3;
                self.modal = Modal::Trajectory(form);
                None
            }
            KeyCode::Backspace if form.field > 0 => {
                form.field_mut().pop();
                self.modal = Modal::Trajectory(form);
                None
            }
            KeyCode::Char(ch)
                if form.field > 0
                    && (ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+'))
                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                let field = form.field_mut();
                if field.len() < 12 {
                    field.push(ch);
                }
                self.modal = Modal::Trajectory(form);
                None
            }
            KeyCode::Enter => match form.build() {
                Ok(pending) => {
                    let lines = vec![
                        format!("Axis: {}", form.axis_label()),
                        format!("Target position: {} mm", form.target_mm),
                        format!("Maximum velocity: {} mm/s", form.velocity_mm_s),
                        format!("Maximum acceleration: {} mm/s²", form.acceleration_mm_s2),
                        "The RT engine generates a bounded trapezoidal trajectory and stops at the target.".into(),
                        "Verify direction, travel range and limits before confirming.".into(),
                    ];
                    self.modal = Modal::Confirm(Confirm {
                        title: "Run trajectory".into(),
                        body: lines,
                        action: ConfirmAction::Command(pending),
                    });
                    None
                }
                Err(reason) => {
                    self.notice(reason, Severity::Warning);
                    self.modal = Modal::Trajectory(form);
                    None
                }
            },
            _ => {
                self.modal = Modal::Trajectory(form);
                None
            }
        }
    }
    fn profile_key(&mut self, key: KeyEvent, mut form: ProfileForm) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.modal = Modal::None;
                None
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
                form.field = (form.field + 1) % 3;
                self.modal = Modal::Profile(form);
                None
            }
            KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
                form.field = (form.field + 2) % 3;
                self.modal = Modal::Profile(form);
                None
            }
            KeyCode::Left | KeyCode::Char('h') if form.field == 0 => {
                form.axis = (form.axis + 2) % 3;
                self.modal = Modal::Profile(form);
                None
            }
            KeyCode::Right | KeyCode::Char('l') if form.field == 0 => {
                form.axis = (form.axis + 1) % 3;
                self.modal = Modal::Profile(form);
                None
            }
            KeyCode::Backspace if form.field > 0 => {
                form.field_mut().pop();
                self.modal = Modal::Profile(form);
                None
            }
            KeyCode::Char(ch)
                if form.field > 0
                    && (ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+'))
                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                let field = form.field_mut();
                if field.len() < 12 {
                    field.push(ch);
                }
                self.modal = Modal::Profile(form);
                None
            }
            KeyCode::Enter => match form.build() {
                Ok(pending) => {
                    let lines = vec![
                        format!("Axis: {}", form.axis_label()),
                        format!("Absolute target: {} mm", form.target_mm),
                        format!("Profile velocity: {} mm/s", form.velocity_mm_s),
                        "This uses Profile Position mode on the selected axis only.".into(),
                        "The target persists until replaced by another command or the drive is stopped.".into(),
                        "Verify direction, travel range, limits and the selected axis before confirming.".into(),
                    ];
                    self.modal = Modal::Confirm(Confirm {
                        title: "Run profile position".into(),
                        body: lines,
                        action: ConfirmAction::Command(pending),
                    });
                    None
                }
                Err(reason) => {
                    self.notice(reason, Severity::Warning);
                    self.modal = Modal::Profile(form);
                    None
                }
            },
            _ => {
                self.modal = Modal::Profile(form);
                None
            }
        }
    }
}
