pub mod cfg;
pub mod cia402;
pub mod ctx;
pub mod error;
pub mod feedback;
pub mod limits;
pub mod scaling;
pub mod script;
pub mod state;
pub mod targets;

use crate::canopen::od::entry::PdoSemantic;
use crate::canopen::od::value::ODValue;
use crate::canopen::pdo::RawRpdo;
use crate::canopen::pdo::mapping::PdoValue;
use crate::canopen::sdo::action::SdoAction;
use crate::canopen::sdo::manager::SdoPoll;
use crate::motor::ControllerState::Faulted;
use crate::motor::cfg::MotorConfig;
use crate::motor::cia402::identifier::Cia402Identifier;
use crate::motor::ctx::TickCtx;
use crate::motor::feedback::MotorFeedback;
use crate::motor::limits::MotorLimits;
use crate::motor::scaling::MotorScaling;
use crate::motor::script::Purpose;
use crate::motor::script::Script;
use crate::motor::script::ScriptStep;
use crate::motor::script::opmode_switch::{get_pdo_remap_script, get_pdo_remap_sdo_steps};
use crate::motor::script::parametrisation::get_parametrisation_script;
use crate::motor::state::ControllerState;
use crate::motor::state::MotorState;
use crate::motor::targets::Cia402MotorTargets;
use crate::oms::home::HomeFlagsSW;
use crate::oms::position::{PositionFlagsCW, PositionFlagsSW};
use crate::oms::torque::TorqueFlagsSW;
use crate::oms::velocity::VelocityFlagsSW;
use crate::telemetry::TrackingError;
use tracing::debug;
use tracing::{error, info, trace, warn};
use uom::si::length::millimeter;
use uom::si::torque::newton_meter;
use uom::si::velocity::meter_per_second;

/// Collection of up to 4 motor specific RPDO
pub type MotorRpdoSet = [Option<RawRpdo>; 4];

use crate::{
    canopen::{
        MessageType,
        frame::CanOpenFrame,
        pdo::{PdoType, mapping::OMSMotorPdoConfig},
        sdo::manager::SdoManager,
    },
    consts::pdo::MotorPdoConfig,
    motor::cia402::state::Cia402State,
    motor::error::MotorError,
    oms::{OperationMode, setpoint::Setpoint},
};

pub struct Cia402Motor {
    pub id: Cia402Identifier,
    targets: Cia402MotorTargets,                       // Profile targets
    limits: MotorLimits,                               // Profile limits
    scaling: MotorScaling, // Scaling from device specific quantity <-> SI units
    default_parameters: &'static [SdoAction<'static>], // All configuration parameters

    sdo: SdoManager,

    active_setpoint: Setpoint,      // Active motor setpoint
    setpoint_dirty: bool,           // Set when a new setpoint was pushed
    profile_trigger_delay: u8,      // SYNC cycles to wait before raising PP new-setpoint bit
    settle_cycles: u8,              // SYNC cycles before a new setpoint may be reported complete
    pdo_remap_pending: bool,        // Suppress target opmode until remap script finishes
    estop_latched: bool,            // Emergency stop remains active until explicitly reset
    control_state: ControllerState, // Current controller state
    pub motor_state: MotorState,    // Current motor state

    tpdo_rx: [bool; 4], // Tracks TPDO arrival per cycle

    pdo_cfg: &'static MotorPdoConfig, // Required Pdo mapping per node
    active_cfg: &'static OMSMotorPdoConfig, // Current Pdo Mapping

    active_script: Option<Script>, // Active Configuration actions
}

impl Cia402Motor {
    pub fn start_parametrised(cfg: MotorConfig) -> Self {
        trace!(
            system = "Cia402Motor",
            motor = cfg.id.node_id.u8(),
            "start_parametrised()"
        );

        let mut out = Self {
            id: cfg.id,
            limits: cfg.limits,
            scaling: cfg.scaling,
            default_parameters: cfg.default_parameters,
            pdo_cfg: cfg.pdo,
            active_cfg: cfg.pdo.get_cfg_for_opmode(&OperationMode::default()),
            active_setpoint: Setpoint::default(),
            setpoint_dirty: false,
            profile_trigger_delay: 0,
            settle_cycles: 0,
            pdo_remap_pending: false,
            estop_latched: false,
            control_state: ControllerState::Configuring(false),
            tpdo_rx: [false; 4],
            sdo: SdoManager::new(),
            targets: Cia402MotorTargets::new(),
            active_script: None,
            motor_state: MotorState::new(),
        };

        // Start parametrised
        out.default_parametrisation();

        out
    }

    /// Sets new motor setpoint.
    ///
    /// While an emergency stop is latched only a de-energise setpoint is
    /// accepted; motion requests are ignored until [`Self::reset_estop`] is
    /// called. This mirrors a real safety latch and prevents a queued motion
    /// command from re-enabling a drive after a skew violation.
    pub fn new_motor_setpoint(&mut self, new_sp: Setpoint) {
        if self.estop_latched && !matches!(new_sp, Setpoint::DeEnergised) {
            warn!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "ignoring setpoint while ESTOP is latched: {:?}",
                new_sp
            );
            return;
        }
        if matches!(new_sp, Setpoint::ProfilePosition(_)) {
            // The profile target is mapped to a synchronous RPDO, while the
            // controlword is sent on an on-change RPDO. Wait for the target to
            // be latched on a SYNC before raising the new-setpoint bit.
            self.profile_trigger_delay = 2;
        }
        self.active_setpoint = new_sp;
        self.setpoint_dirty = true;
        // Allow the synchronous target RPDO to be applied and its TPDO
        // feedback to return before completion is reported.
        self.settle_cycles = 2;
    }

    pub fn default_parametrisation(&mut self) {
        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "default_parametrisation()"
        );
        // Perform parameter writes and PDO configuration while the drive is
        // in pre-operational state, before the final NMT StartRemoteNode +
        // EnableOperation steps.
        let script = get_parametrisation_script(self.id.node_id, self.default_parameters);
        let remap_steps = get_pdo_remap_sdo_steps(&self.id, self.active_cfg, self.active_cfg);
        let mut steps = script.steps.into_vec();
        let insert_at = steps.len().saturating_sub(2);
        steps.splice(insert_at..insert_at, remap_steps);
        let script = Script::from_vec(steps, Purpose::Startup);
        self.run_script(script);
    }

    pub fn get_rpdo(&self) -> MotorRpdoSet {
        debug!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "get_rpdo"
        );
        let mut out = [None; 4];

        // Iterate active rpdo mappings
        for (num, rpdo) in self.active_cfg.rpdo.iter().enumerate() {
            if let Some(rpdo) = rpdo {
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "get_rpdo - rpdo #{} mapped",
                    num
                );
                debug_assert!(
                    rpdo.pdo == PdoType::RPDO,
                    "Non-RPDO mapping in self.active_cfg.rpdos.iter()",
                );

                // Iterate RPDO mapping semantics, fetch active value for each
                let semantics = rpdo.get_required_semantics();
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "get_rpdo - required_semantics #{}: {:?}",
                    num,
                    semantics
                );
                let mut values: [Option<PdoValue>; 4] = [const { None }; 4];
                for (semantic_idx, semantic) in semantics.iter().enumerate() {
                    if let Some(semantic) = semantic {
                        let value = self.get_value_from_semantic(semantic);
                        values[semantic_idx] = Some(value);
                    }
                }

                // Encoded active values into a raw rpdo (u64)
                let encoded = rpdo.encode(&values);
                out[num] = Some(encoded);
            } else {
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "get_rpdo - rpdo #{} unmapped",
                    num
                );
            }
        }

        out
    }

    /// Central work scheduler for the Cia402Motor Controller state machine
    /// Schedules non-blocking (== non I/O) work for this motor
    pub fn tick(&mut self, ctx: &mut TickCtx) {
        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "tick()",
        );

        // Schedule SDO manager work
        self.sdo.tick(ctx);

        let control_state =
            std::mem::replace(&mut self.control_state, ControllerState::Configuring(false));
        match control_state {
            ControllerState::Faulted(e) => {
                // Keep the RT thread alive so the gantry can still publish the
                // fault and drive the remaining axes to a safe state. The
                // fault itself was already logged when it was raised.
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Controller is faulted: {:?}",
                    e
                );
                self.control_state = ControllerState::Faulted(e);
            }

            ControllerState::Operating(sp) => {
                self.tick_operating(sp);
            }

            ControllerState::Configuring(started) => {
                self.control_state = ControllerState::Configuring(started);
                self.tick_configuring(ctx, started);
            }
        }

        // Advance the CiA 402 state transition manager and drive the
        // controlword with the flags required for the next transition.
        self.tick_cia402_manager();
    }

    fn tick_operating(&mut self, mut sp: Setpoint) {
        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "Control SM: Operating",
        );

        if self.estop_latched {
            // Do not re-enable or start new scripts while the safety latch is
            // active. The quick-stop controlword flags stay in self.motor_state.cw.
            self.control_state = ControllerState::Operating(self.active_setpoint.clone());
            return;
        }

        if self.setpoint_dirty || sp != self.active_setpoint {
            let target_setpoint = self.active_setpoint.clone();
            let new_opmode = target_setpoint.required_opmode();
            let desired_cia_state = Self::desired_cia402_state(&target_setpoint);
            let needs_cia_transition = self.motor_state.cia402.current != desired_cia_state
                || self.motor_state.cia402.target != desired_cia_state;
            let new_pdo_cfg = self.pdo_cfg.get_cfg_for_opmode(&new_opmode);
            let pdo_mismatch =
                new_opmode != OperationMode::NoChange && !self.active_cfg.equivalent(new_pdo_cfg);
            let script = if needs_cia_transition {
                Some(get_cia402_transition_script(&target_setpoint))
            } else if pdo_mismatch {
                Some(get_pdo_remap_script(
                    &self.id,
                    self.active_cfg,
                    new_pdo_cfg,
                    &new_opmode,
                ))
            } else {
                None
            };

            if let Some(script) = script {
                // Keep setpoint_dirty set so the next pass after this script
                // can still perform a second required stage (for example a
                // CiA402 enable transition followed by a PDO remap).
                self.run_script(script);
                return;
            }
            self.setpoint_dirty = false;
            sp = target_setpoint;
        }

        // Wait for the drive's TPDO ActualOperationMode feedback instead of
        // optimistically updating the reported opmode here.
        self.control_state = ControllerState::Operating(sp);
    }

    fn tick_configuring(&mut self, ctx: &mut TickCtx, started: bool) {
        debug_assert!(self.active_script.is_some());
        let Some(script) = self.active_script.as_mut() else {
            error!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "In Configuring state but no active script"
            );
            self.fault(MotorError::Logic);
            return;
        };

        let step = script.steps[script.cursor].clone();

        if !started {
            trace!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "start new script: (step, purpose): ({:?}, {:?})",
                step,
                script.purpose
            );
            if let Err(e) = self.perform_step(ctx) {
                self.fault(e);
            }
            self.control_state = ControllerState::Configuring(true);
            return;
        }

        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "Control SM: Configuring (step, purpose): ({:?}, {:?})",
            step,
            script.purpose
        );
        let done = match &step {
            ScriptStep::Nmt { expect, .. } => self.motor_state.nmt == *expect,
            ScriptStep::Sdo(_) => match self.sdo.poll() {
                SdoPoll::Done(Ok(_)) => true,
                SdoPoll::Done(Err(e)) => {
                    let err_script = script.clone();
                    self.fault(MotorError::ScriptSdoError(step, err_script, e));
                    return;
                }
                SdoPoll::Busy | SdoPoll::Idle => false,
            },
            ScriptStep::QuickStop => {
                let state = self.motor_state.cia402.current;
                state.is_quick_stopped()
                    || matches!(
                        state,
                        Cia402State::NotReadyToSwitchOn
                            | Cia402State::SwitchOnDisabled
                            | Cia402State::ReadyToSwitchOn
                            | Cia402State::SwitchedOn
                    )
            }
            ScriptStep::EnableOperation => {
                self.motor_state.cia402.current == Cia402State::OperationEnabled
            }
            ScriptStep::DisableOperation => {
                self.motor_state.cia402.current == Cia402State::SwitchOnDisabled
            }
            ScriptStep::Settle(d) => ctx.now - script.started >= *d,
        };

        if done {
            trace!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "Script is done!",
            );
            script.cursor += 1;
            if script.cursor >= script.steps.len() {
                self.finish_script();
            } else if let Err(e) = self.perform_step(ctx) {
                self.fault(e);
            }
        } else if ctx.now - script.started > step.timeout() {
            trace!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "Script deadline elapsed! (step, purpose): ({:?}, {:?})",
                step,
                script.purpose
            );
            let err_script = script.clone();
            self.fault(MotorError::ScriptTimeout(step, err_script.purpose));
        } else {
            trace!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "Script not done & deadline not elapsed",
            );
        }
    }

    fn tick_cia402_manager(&mut self) {
        self.motor_state.cia402.tick();
        if let Some(flags) = self.motor_state.cia402.pending_flags {
            self.motor_state.cw = self.motor_state.cw.with_cia402_flags(&flags);
        }

        self.update_setpoint_acknowledgement();

        // Refresh operation-mode specific controlword flags from the active
        // setpoint (e.g. homing / new-setpoint trigger bit).
        let cw = self.motor_state.cw;
        let cw = cw.with_position_flags(&PositionFlagsCW::empty());
        let mut cw = cw.with_home_flags(&crate::oms::home::HomeFlagsCW::empty());
        match &self.active_setpoint {
            Setpoint::ProfilePosition(sp) => {
                let mut flags = sp.flags;
                // Only raise the new-setpoint trigger once the drive has
                // actually switched to Profile Position and the synchronous
                // target RPDO has been latched. Otherwise the drive can latch
                // a stale target during a mode change.
                if self.profile_trigger_delay > 0
                    || self.pdo_remap_pending
                    || self.motor_state.opmode != OperationMode::ProfilePosition
                    || self.motor_state.cia402.current != Cia402State::OperationEnabled
                {
                    flags.remove(PositionFlagsCW::NEW_SETPOINT);
                }
                cw = cw.with_position_flags(&flags);
            }
            Setpoint::Home(sp) => {
                let mut flags = sp.flags;
                // Trigger homing only after the drive is enabled in Homing
                // mode; otherwise the rising-edge start bit can be consumed
                // by the CiA402 enable transition itself.
                if self.pdo_remap_pending
                    || self.motor_state.opmode != OperationMode::Homing
                    || self.motor_state.cia402.current != Cia402State::OperationEnabled
                {
                    flags.remove(crate::oms::home::HomeFlagsCW::NEW_SETPOINT);
                }
                cw = cw.with_home_flags(&flags);
            }
            _ => {}
        }
        self.motor_state.cw = cw;
    }

    fn update_setpoint_acknowledgement(&mut self) {
        if self.motor_state.cia402.current != Cia402State::OperationEnabled {
            return;
        }

        match &mut self.active_setpoint {
            Setpoint::ProfilePosition(_)
                if self.motor_state.opmode == OperationMode::ProfilePosition
                    && PositionFlagsSW::from_status(self.motor_state.sw)
                        .intersects(PositionFlagsSW::SETPOINT_ACKNOWLEDGE) =>
            {
                self.active_setpoint.acknowledge_setpoint_received();
            }
            Setpoint::Home(_)
                if self.motor_state.opmode == OperationMode::Homing
                    && HomeFlagsSW::from_status(self.motor_state.sw)
                        .intersects(HomeFlagsSW::HOMING_COMPLETED) =>
            {
                self.active_setpoint.acknowledge_setpoint_received();
            }
            _ => {}
        }
    }

    pub fn is_operational(&self) -> bool {
        matches!(self.control_state, ControllerState::Operating(_))
            && self.motor_state.cia402.current == Cia402State::OperationEnabled
            && self.motor_state.nmt == crate::canopen::nmt::NmtState::Operational
    }

    /// True once the drive reports the operation mode required by the active
    /// setpoint (or the setpoint does not request a mode change).
    pub fn is_deenergised(&self) -> bool {
        !self.estop_latched
            && matches!(self.active_setpoint, Setpoint::DeEnergised)
            && self.motor_state.cia402.current == Cia402State::SwitchOnDisabled
    }

    pub fn is_in_active_opmode(&self) -> bool {
        if !self.is_operational() {
            return false;
        }
        let required = self.active_setpoint.required_opmode();
        required == OperationMode::NoChange || self.motor_state.opmode == required
    }

    pub fn is_estopped(&self) -> bool {
        self.estop_latched
    }

    /// Clear a latched emergency stop. The current setpoint is re-evaluated on
    /// the next RT tick and the drive re-enables through the normal CiA402 path.
    pub fn reset_estop(&mut self) {
        if self.estop_latched {
            self.estop_latched = false;
            self.setpoint_dirty = true;
            self.settle_cycles = 2;
        }
    }

    /// Signed difference between active target and feedback in SI units.
    pub fn tracking_error(&self) -> TrackingError {
        use uom::si::f64::{Length, Torque, Velocity};
        let zero_length = Length::new::<millimeter>(0.0);
        let zero_velocity = Velocity::new::<meter_per_second>(0.0);
        let zero_torque = Torque::new::<newton_meter>(0.0);
        match &self.active_setpoint {
            Setpoint::ProfilePosition(sp) => TrackingError {
                position: self.scaling.from_device_pos(sp.target) - self.motor_state.pos,
                velocity: zero_velocity,
                torque: zero_torque,
            },
            Setpoint::CyclicPosition(sp) => TrackingError {
                position: self.scaling.from_device_pos(sp.abs_target) - self.motor_state.pos,
                velocity: zero_velocity,
                torque: zero_torque,
            },
            Setpoint::ProfileVelocity(sp) => TrackingError {
                position: zero_length,
                velocity: self.scaling.from_device_vel(sp.target_velocity) - self.motor_state.vel,
                torque: zero_torque,
            },
            Setpoint::CyclicVelocity(sp) => TrackingError {
                position: zero_length,
                velocity: self.scaling.from_device_vel(sp.target) - self.motor_state.vel,
                torque: zero_torque,
            },
            Setpoint::ProfileTorque(sp) => TrackingError {
                position: zero_length,
                velocity: zero_velocity,
                torque: self.scaling.from_device_torque(sp.target_torque) - self.motor_state.torque,
            },
            Setpoint::CyclicTorque(sp) => TrackingError {
                position: zero_length,
                velocity: zero_velocity,
                torque: self.scaling.from_device_torque(sp.target) - self.motor_state.torque,
            },
            Setpoint::Home(_) | Setpoint::DeEnergised => TrackingError::zero(),
        }
    }

    fn actual_device_pos(&self) -> i32 {
        (self.motor_state.pos.get::<millimeter>() * self.scaling.pos_to_ticks).round() as i32
    }

    fn actual_device_torque(&self) -> i16 {
        (self.motor_state.torque.get::<newton_meter>() * self.scaling.torque_to_raw).round() as i16
    }

    fn actual_device_vel(&self) -> i64 {
        (self.motor_state.vel.get::<meter_per_second>() * self.scaling.vel_to_ticks).round() as i64
    }

    pub fn is_home_complete(&self) -> bool {
        !self.estop_latched
            && self.settle_cycles == 0
            && matches!(self.active_setpoint, Setpoint::Home(_))
            && self.motor_state.opmode == OperationMode::Homing
            && self.motor_state.cia402.current == Cia402State::OperationEnabled
            && HomeFlagsSW::from_status(self.motor_state.sw)
                .intersects(HomeFlagsSW::HOMING_COMPLETED)
    }

    pub fn is_profile_position_complete(&self) -> bool {
        let Setpoint::ProfilePosition(sp) = &self.active_setpoint else {
            return false;
        };
        if self.estop_latched
            || self.settle_cycles != 0
            || self.motor_state.opmode != OperationMode::ProfilePosition
            || self.motor_state.cia402.current != Cia402State::OperationEnabled
            || !PositionFlagsSW::from_status(self.motor_state.sw)
                .intersects(PositionFlagsSW::TARGET_REACHED)
        {
            return false;
        }
        if sp.flags.intersects(PositionFlagsCW::RELATIVE) {
            true
        } else {
            (self.actual_device_pos() - sp.target).abs() <= 1
        }
    }

    pub fn is_profile_velocity_complete(&self) -> bool {
        let Setpoint::ProfileVelocity(sp) = &self.active_setpoint else {
            return false;
        };
        if self.estop_latched
            || self.settle_cycles != 0
            || self.motor_state.opmode != OperationMode::ProfileVelocity
            || self.motor_state.cia402.current != Cia402State::OperationEnabled
        {
            return false;
        }
        let flags = VelocityFlagsSW::from_status(self.motor_state.sw);
        if flags.intersects(VelocityFlagsSW::DEVIATION_ERROR)
            || !flags.intersects(VelocityFlagsSW::TARGET_REACHED)
        {
            return false;
        }
        let target = sp.target_velocity as i64;
        let actual = self.actual_device_vel();
        if target == 0 {
            actual.abs() <= 1 || flags.intersects(VelocityFlagsSW::SPEED_IS_ZERO)
        } else {
            actual != 0 && actual.signum() == target.signum()
        }
    }

    pub fn is_profile_torque_complete(&self) -> bool {
        let Setpoint::ProfileTorque(sp) = &self.active_setpoint else {
            return false;
        };
        if self.estop_latched
            || self.settle_cycles != 0
            || self.motor_state.opmode != OperationMode::ProfileTorque
            || self.motor_state.cia402.current != Cia402State::OperationEnabled
        {
            return false;
        }
        let flags = TorqueFlagsSW::from_status(self.motor_state.sw);
        flags.intersects(TorqueFlagsSW::SETPOINT_REACHED)
            && !flags.intersects(TorqueFlagsSW::LIMIT_EXCEEDED)
            && (self.actual_device_torque() - sp.target_torque).abs() <= 1
    }

    /// True once the active setpoint has been applied and acknowledged by the
    /// drive in feedback. Handles all profile and cyclic operating modes.
    pub fn is_setpoint_complete(&self) -> bool {
        if self.estop_latched || self.settle_cycles > 0 {
            return false;
        }
        match &self.active_setpoint {
            Setpoint::DeEnergised => {
                self.motor_state.cia402.current == Cia402State::SwitchOnDisabled
            }
            Setpoint::ProfilePosition(_) => self.is_profile_position_complete(),
            Setpoint::ProfileVelocity(_) => self.is_profile_velocity_complete(),
            Setpoint::ProfileTorque(_) => self.is_profile_torque_complete(),
            Setpoint::Home(_) => self.is_home_complete(),
            Setpoint::CyclicPosition(sp) => {
                self.motor_state.opmode == OperationMode::CyclicSynchronousPosition
                    && self.motor_state.cia402.current == Cia402State::OperationEnabled
                    && (self.actual_device_pos() - sp.abs_target).abs() <= 1
            }
            Setpoint::CyclicVelocity(sp) => {
                if self.motor_state.opmode != OperationMode::CyclicSynchronousVelocity
                    || self.motor_state.cia402.current != Cia402State::OperationEnabled
                {
                    return false;
                }
                let flags =
                    crate::oms::cyclic_vel::CyclicVelFlagsSW::from_status(self.motor_state.sw);
                if !flags.intersects(crate::oms::cyclic_vel::CyclicVelFlagsSW::IS_FOLLOWING_TARGET)
                {
                    return false;
                }
                let target = sp.target as i64;
                let actual = self.actual_device_vel();
                if target == 0 {
                    actual.abs() <= 1
                } else {
                    actual != 0 && actual.signum() == target.signum()
                }
            }
            Setpoint::CyclicTorque(sp) => {
                self.motor_state.opmode == OperationMode::CyclicSynchronousTorque
                    && self.motor_state.cia402.current == Cia402State::OperationEnabled
                    && (self.actual_device_torque() - sp.target).abs() <= 1
            }
        }
    }

    /// Backwards-compatible alias for the generic target reached predicate.
    pub fn is_target_reached(&self) -> bool {
        self.is_setpoint_complete()
    }

    /// Performs a single [ScriptStep], this is the only place that can happen
    fn perform_step(&mut self, ctx: &mut TickCtx) -> Result<(), MotorError> {
        debug_assert!(self.active_script.is_some());
        let Some(script) = self.active_script.as_mut() else {
            error!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "In Configuring state but no active script"
            );
            return Err(MotorError::Logic);
        };
        let step = &script.steps[script.cursor];
        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "perform_step: {:?} - purpose: {:?}",
            step,
            script.purpose
        );

        match step {
            // Send NMT command directly on CAN
            ScriptStep::Nmt { cmd, .. } => {
                // Install the new encoder/decoder configuration immediately
                // before starting the drive again. The drive will send its
                // first Operational TPDOs with the new mapping right away.
                if matches!(
                    cmd,
                    crate::canopen::nmt::NmtCommandSpecifier::StartRemoteNode
                ) && let Purpose::OpModeSwitch(mode) = script.purpose.clone()
                {
                    self.active_cfg = self.pdo_cfg.get_cfg_for_opmode(&mode);
                    self.pdo_remap_pending = false;
                }
                ctx.can
                    .send_nmt(*cmd, &self.id)
                    .map_err(|e| MotorError::ScriptCANOpenError(e, step.clone(), script.clone()))?;
            }
            ScriptStep::Sdo(cmd) => {
                // Ask SDO manager to send out SDO at earliest convienence
                self.sdo
                    .new_cmd(cmd.clone())
                    .map_err(|e| MotorError::SDOManagerError(e, step.clone(), script.clone()))?;
            }
            ScriptStep::QuickStop => {
                if self.motor_state.cia402.current == Cia402State::OperationEnabled {
                    let _ = self
                        .motor_state
                        .cia402
                        .set_new_target(Cia402State::QuickStopActive);
                }
            }
            ScriptStep::EnableOperation => {
                if let Err(err) = self
                    .motor_state
                    .cia402
                    .set_new_target(Cia402State::OperationEnabled)
                {
                    trace!(
                        system = "Cia402Motor",
                        "EnableOperation target deferred: {err:?}"
                    );
                }
            }
            ScriptStep::DisableOperation => {
                if let Err(err) = self
                    .motor_state
                    .cia402
                    .set_new_target(Cia402State::SwitchOnDisabled)
                {
                    trace!(
                        system = "Cia402Motor",
                        "DisableOperation target deferred: {err:?}"
                    );
                }
            }
            ScriptStep::Settle(_) => { // Intentionally empty
            }
        };
        script.started = ctx.now;

        Ok(())
    }

    pub fn on_sync_feedback(&mut self) {
        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "on_sync_feedback"
        );
        self.profile_trigger_delay = self.profile_trigger_delay.saturating_sub(1);
        self.settle_cycles = self.settle_cycles.saturating_sub(1);
    }

    pub fn process_canopen_msg(&mut self, parsed: CanOpenFrame) {
        tracing::trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "process_canopen_msg({:?})",
            parsed
        );
        debug_assert!(
            parsed
                .node_id
                .map(|id| id == self.id.node_id)
                .is_some_and(|out| out),
            "Cia402Motor::process_canopen_msg called msg that contains no node_id: {:?}",
            parsed
        );

        match parsed.msg {
            MessageType::EMCY(emcy) => {
                warn!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got EMCY msg: {:?}",
                    emcy
                );
            }

            MessageType::NmtControl(nmt_ctl) => {
                debug!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got NMT CONTROL (setpoint) MSG: {:?}",
                    nmt_ctl
                );
            }

            MessageType::NmtMonitor(nmt_mon) => {
                debug!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got NMT MONITOR (feedback) MSG: {:?}",
                    nmt_mon
                );

                self.motor_state.nmt = nmt_mon.current_state;
            }

            MessageType::RSDO(s) => {
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got RSDO {:?}",
                    s
                );
            }

            MessageType::TSDO(s) => {
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got TSDO {:?}",
                    s
                );
                self.sdo.on_tsdo(s);
            }

            MessageType::PDO(pdo) => {
                // TPDO are sent by the motors, RPDO are received by the motors
                // When processing CANOpen messages, we only care about the motor feedback: TPDO
                if pdo.pdo_type == PdoType::TPDO {
                    debug_assert!(
                        pdo.node_id == self.id.node_id,
                        "Cia402Motor::process_canopen_msg on TPDO with wrong node id {}",
                        pdo.node_id.u8()
                    );

                    if self
                        .active_cfg
                        .tpdo
                        .get(pdo.num)
                        .and_then(|m| m.as_ref())
                        .is_none()
                    {
                        trace!(
                            system = "Cia402Motor",
                            motor = self.id.node_id.u8(),
                            "Ignoring unmapped TPDO #{}",
                            pdo.num + 1
                        );
                        return;
                    }

                    // Attempt to parse TPDO
                    match self
                        .active_cfg
                        .parse_tpdo(&pdo, &mut self.motor_state, &self.scaling)
                    {
                        Ok(_) => {
                            trace!(
                                system = "Cia402Motor",
                                motor = self.id.node_id.u8(),
                                "TPDO parsing & feedback update success for motor: {}",
                                self.id.node_id.u8()
                            );
                            self.tick_cia402_manager();

                            // Mark this TPDO as received for the current cycle.
                            self.tpdo_rx[pdo.num] = true;
                        }
                        Err(e) => {
                            error!(
                                system = "Cia402Motor",
                                motor = self.id.node_id.u8(),
                                "Failed to parse RPDO: {}",
                                e
                            );
                        }
                    }
                }
            }

            MessageType::Sync(_) => {
                // Intentionally empty
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "parsed SYNC"
                );
            }
            MessageType::Unknown(msg) => {
                warn!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Unknown CAN dataframe: {:?} - ignoring",
                    msg
                );
            }
        }
    }

    pub fn get_feedback(&self) -> MotorFeedback {
        MotorFeedback::from_motor_state_with_tracking(&self.motor_state, self.tracking_error())
    }

    pub fn on_cycle_start(&mut self) {
        // Reset rdpo rx
        self.tpdo_rx = [false; 4];
    }

    /// Did this motor receive at least one mapped TPDO in the current cycle?
    /// A drive with no mapped TPDOs is never reported as having live feedback.
    pub fn has_current_feedback(&self) -> bool {
        self.active_cfg
            .tpdo
            .iter()
            .enumerate()
            .any(|(i, mapping)| mapping.is_some() && self.tpdo_rx[i])
            && self.all_cycle_tpdo_received()
    }

    // Are all current cycle TPDO received for this motor?
    pub fn all_cycle_tpdo_received(&self) -> bool {
        for (i, pdo_mapping) in self.active_cfg.tpdo.iter().enumerate() {
            if pdo_mapping.is_some() {
                if !self.tpdo_rx[i] {
                    return false;
                }
            }
        }
        true
    }

    fn get_value_from_semantic(&self, semantic: &PdoSemantic) -> PdoValue {
        let out = match semantic {
            PdoSemantic::DeviceType => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::U32(0x0004_0192), // CiA 402 drive hardcoded
            },
            PdoSemantic::DeviceName => {
                let mut out = [0u8; 8];
                let bytes = self.id.device_name.as_bytes();
                let n = bytes.len().min(out.len());
                out[..n].copy_from_slice(&bytes[..n]);
                PdoValue {
                    semantic: semantic.clone(),
                    value: ODValue::VisibleString(out),
                }
            }
            PdoSemantic::Statusword => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::U16(self.motor_state.sw.bits()),
            },
            PdoSemantic::Controlword => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::U16(self.motor_state.cw.bits()),
            },
            PdoSemantic::ActualPosition => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I32(self.actual_device_pos()),
            },
            PdoSemantic::ActualVelocity => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I32(self.actual_device_vel() as i32),
            },
            PdoSemantic::ActualTorque => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I16(self.actual_device_torque()),
            },
            PdoSemantic::ActualOperationMode => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I8(self.motor_state.opmode.into()),
            },
            PdoSemantic::TargetOperationMode => {
                // While a PDO remap script is running the drive is in
                // pre-operational state and still uses the old mapping; keep
                // its current mode until the new mapping is installed.
                let opmode = if self.pdo_remap_pending {
                    self.motor_state.opmode
                } else {
                    self.active_setpoint.required_opmode()
                };
                PdoValue {
                    semantic: semantic.clone(),
                    value: ODValue::I8(opmode.into()),
                }
            }
            PdoSemantic::TargetPosition => {
                let target = match &self.active_setpoint {
                    Setpoint::ProfilePosition(sp) => sp.target,
                    Setpoint::CyclicPosition(sp) => sp.abs_target,
                    _ => self.targets.target_position,
                };
                PdoValue {
                    semantic: semantic.clone(),
                    value: ODValue::I32(target),
                }
            }
            PdoSemantic::TargetVelocity => {
                let target = match &self.active_setpoint {
                    Setpoint::ProfileVelocity(sp) => sp.target_velocity,
                    Setpoint::CyclicVelocity(sp) => sp.target,
                    _ => self.targets.target_velocity,
                };
                PdoValue {
                    semantic: semantic.clone(),
                    value: ODValue::I32(target),
                }
            }
            PdoSemantic::TargetTorque => {
                let target = match &self.active_setpoint {
                    Setpoint::ProfileTorque(sp) => sp.target_torque,
                    Setpoint::CyclicTorque(sp) => sp.target,
                    _ => self.targets.target_torque,
                };
                PdoValue {
                    semantic: semantic.clone(),
                    value: ODValue::I16(target),
                }
            }
            PdoSemantic::ProfileVelocity => {
                let velocity = match &self.active_setpoint {
                    Setpoint::ProfilePosition(sp) if sp.profile_velocity != 0 => {
                        sp.profile_velocity
                    }
                    _ => self.limits.profile_velocity,
                };
                PdoValue {
                    semantic: semantic.clone(),
                    value: ODValue::U32(velocity),
                }
            }

            PdoSemantic::ProfileAcceleration => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::U32(self.limits.profile_acceleration),
            },
            PdoSemantic::ProfileDecceleration => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::U32(self.limits.profile_decceleration),
            },
            PdoSemantic::Other => {
                warn!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "get_value_from_semantic() for PdoSemantic::Other"
                );
                panic!("get_value_from_semantic() for PdoSemantic::Other");
            }
        };

        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "get_value_from_semantic() for {:?} returns {:?}",
            semantic,
            out
        );
        out
    }

    pub fn do_e_stop(&mut self) {
        if self.estop_latched {
            return;
        }
        warn!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "MOTOR ESTOP TRIGGERED"
        );
        self.estop_latched = true;
        // Immediately command zero torque/velocity where the active mode
        // supports it; position modes stop through the quick-stop transition.
        match &mut self.active_setpoint {
            Setpoint::ProfileTorque(sp) => sp.target_torque = 0,
            Setpoint::CyclicTorque(sp) => sp.target = 0,
            Setpoint::ProfileVelocity(sp) => sp.target_velocity = 0,
            Setpoint::CyclicVelocity(sp) => sp.target = 0,
            _ => {}
        }
        self.setpoint_dirty = false;
        // TODO: avoid rebuilding at runtime by allowing for const scripts
        let estop_script = Script::from_vec(
            script::estop::ESTOP_STEPS.iter().cloned().collect(),
            Purpose::Estop,
        );
        self.run_script(estop_script);
    }

    fn run_script(&mut self, script: Script) {
        debug!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "{:?} -> Running script {:?}",
            script.purpose,
            script
        );
        self.pdo_remap_pending = matches!(script.purpose, Purpose::OpModeSwitch(_));
        self.active_script = Some(script);
        self.control_state = ControllerState::Configuring(false);
    }

    fn fault(&mut self, error: MotorError) {
        error!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "FAULT - {:?}",
            error
        );
        self.do_e_stop();

        self.control_state = Faulted(error);
    }

    fn finish_script(&mut self) {
        debug_assert!(self.active_script.is_some());
        let Some(script) = self.active_script.take() else {
            error!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "finish_script without active script"
            );
            self.fault(MotorError::Logic);
            return;
        };

        if let Purpose::OpModeSwitch(ref mode) = script.purpose {
            // The drive has accepted every SDO and is back in Operational
            // state with the new mapping: install it atomically for the RT
            // encode/decode path.
            self.active_cfg = self.pdo_cfg.get_cfg_for_opmode(mode);
        }
        self.pdo_remap_pending = false;
        info!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "Finished {:?} script - Start Operating",
            script.purpose
        );
        self.control_state = ControllerState::Operating(self.active_setpoint.clone());
    }

    /// Desired CiA 402 state for a given setpoint.
    fn desired_cia402_state(setpoint: &Setpoint) -> Cia402State {
        match setpoint {
            Setpoint::DeEnergised => Cia402State::SwitchOnDisabled,
            _ => Cia402State::OperationEnabled,
        }
    }

    /// Whether a CiA 402 state transition must be performed before applying
    /// the given setpoint.
    fn cia402_transition_required_for(&self, setpoint: &Setpoint) -> bool {
        let desired = Self::desired_cia402_state(setpoint);
        self.motor_state.cia402.current != desired || self.motor_state.cia402.target != desired
    }

    /// Check if a new script must first be ran for this new setpoint
    /// This can only happen if the new setpoint:
    /// - requests a Cia402State change
    /// - requests a cyclic <-> non-cyclic OperationMode switch
    fn configuration_required(&self, new_setpoint: &mut Setpoint) -> bool {
        if self.cia402_transition_required_for(new_setpoint) {
            return true;
        }
        let new_opmode = new_setpoint.required_opmode();

        if self.motor_state.opmode != new_opmode {
            // Does this opmode switch warrant a PDO remapping?
            let new_cfg = self.pdo_cfg.get_cfg_for_opmode(&new_opmode);
            if switching_opmode_requires_pdo_remapping(&self.motor_state.opmode, &new_opmode)
                || !self.active_cfg.equivalent(new_cfg)
            {
                return true;
            }
        }

        false
    }
}

fn get_cia402_transition_script(setpoint: &Setpoint) -> Script {
    let step = match setpoint {
        Setpoint::DeEnergised => ScriptStep::DisableOperation,
        _ => ScriptStep::EnableOperation,
    };
    Script::from_vec(vec![step], Purpose::Startup)
}

fn switching_opmode_requires_pdo_remapping(old: &OperationMode, new: &OperationMode) -> bool {
    if *new == OperationMode::NoChange {
        return false;
    }

    if new.is_cyclic_synchronous() {
        *old != *new
    } else {
        old.is_cyclic_synchronous()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estop_latches_and_ignores_new_motion_setpoints() {
        use crate::consts::cfg::TEST_MOTOR_CFG_X;
        let mut motor = Cia402Motor::start_parametrised(TEST_MOTOR_CFG_X);
        assert!(!motor.is_estopped());
        motor.do_e_stop();
        assert!(motor.is_estopped());
        motor.new_motor_setpoint(Setpoint::ProfileTorque(
            crate::oms::torque::TorqueSetpoint { target_torque: 100 },
        ));
        // Motion setpoints are rejected while the safety latch is active.
        assert!(matches!(motor.active_setpoint, Setpoint::DeEnergised));
        motor.do_e_stop();
        assert!(motor.is_estopped());
        motor.reset_estop();
        assert!(!motor.is_estopped());
        motor.new_motor_setpoint(Setpoint::ProfileTorque(
            crate::oms::torque::TorqueSetpoint { target_torque: 100 },
        ));
        assert!(matches!(
            motor.active_setpoint,
            Setpoint::ProfileTorque(crate::oms::torque::TorqueSetpoint { target_torque: 100 })
        ));
    }

    #[test]
    fn test_opmode_requires_parametrisation() {
        use OperationMode::*;

        let cases = [
            (Homing, ProfileTorque, false),
            (ProfileTorque, ProfilePosition, false),
            (ProfileTorque, CyclicSynchronousTorque, true),
            (CyclicSynchronousTorque, CyclicSynchronousTorque, false),
            (CyclicSynchronousTorque, CyclicSynchronousPosition, true),
            (CyclicSynchronousTorque, CyclicSynchronousVelocity, true),
            (CyclicSynchronousVelocity, CyclicSynchronousTorque, true),
            (CyclicSynchronousPosition, CyclicSynchronousVelocity, true),
        ];

        for (old, new, switch_expected) in cases {
            if switch_expected {
                debug_assert_eq!(
                    switching_opmode_requires_pdo_remapping(&old, &new),
                    true,
                    "switching opmode from {:?} -> {:?} should require switch",
                    old,
                    new,
                );
            } else {
                debug_assert_eq!(
                    switching_opmode_requires_pdo_remapping(&old, &new),
                    false,
                    "switching opmode from {:?} -> {:?} should require switch",
                    old,
                    new,
                );
            }
        }
    }
}
