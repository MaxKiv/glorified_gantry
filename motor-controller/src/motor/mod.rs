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
use crate::motor::script::opmode_switch::get_pdo_remap_script;
use crate::motor::script::parametrisation::get_parametrisation_script;
use crate::motor::state::ControllerState;
use crate::motor::state::MotorState;
use crate::motor::targets::Cia402MotorTargets;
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

    /// Sets new motor setpoint
    pub fn new_motor_setpoint(&mut self, new_sp: Setpoint) {
        self.active_setpoint = new_sp;
    }

    pub fn default_parametrisation(&mut self) {
        trace!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "default_parametrisation()"
        );
        let script = get_parametrisation_script(self.id.node_id, self.default_parameters);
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
        use ControllerState::*;

        // Schedule SDO manager work
        self.sdo.tick(ctx);

        // Cia402Motor State machine
        match &mut self.control_state {
            Faulted(e) => {
                // TODO: decide what to do here?
                // GantryAxis should know about this for sure, to prevent skew
                warn!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Faulted: {:?}",
                    e
                );
                panic!("Cia402Motor controller state = Faulted: {:?}", e);
            }

            Operating(sp) => {
                trace!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Control SM: Operating",
                );
                // Check if setpoint is new & requires opmode switch
                if *sp != self.active_setpoint {
                    // Setpoint is new
                    let new_opmode = sp.required_opmode();

                    // Check if this drive must perform script steps before setpoint can be applied
                    let script = if self.cia402_transition_required_for(sp) {
                        let script = get_cia402_transition_script();
                        Some(script)
                    } else if self.motor_state.opmode != new_opmode {
                        // Does this opmode switch warrant a PDO remapping?
                        if switching_opmode_requires_pdo_remapping(
                            &self.motor_state.opmode,
                            &new_opmode,
                        ) {
                            // Get new opmode PDO mapping
                            let new_pdo_cfg = self.pdo_cfg.get_cfg_for_opmode(&new_opmode);

                            // Get script (==all action steps required) to switch opmode
                            let script = get_pdo_remap_script(
                                &self.id,
                                self.active_cfg,
                                new_pdo_cfg,
                                &new_opmode,
                            );

                            Some(script)
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    // If a script is required for this setpoint: Run it
                    if let Some(script) = script {
                        self.run_script(script);
                    }
                }

                let new_opmode = self.active_setpoint.required_opmode();
                if self.motor_state.opmode != new_opmode {
                    // Does this opmode switch warrant a PDO remapping?
                    if switching_opmode_requires_pdo_remapping(
                        &self.motor_state.opmode,
                        &new_opmode,
                    ) {
                        // Get new opmode PDO mapping
                        let new_pdo_cfg = self.pdo_cfg.get_cfg_for_opmode(&new_opmode);

                        // Get script (==all action steps required) to switch opmode
                        let script = get_pdo_remap_script(
                            &self.id,
                            self.active_cfg,
                            new_pdo_cfg,
                            &new_opmode,
                        );

                        self.run_script(script);
                    } else {
                        // No PDO remap required, plain switch -> updated through RPDO later
                        self.motor_state.opmode = new_opmode;
                    }
                }
            }

            Configuring(started) => {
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

                let step = &script.steps[script.cursor];

                if *started {
                    trace!(
                        system = "Cia402Motor",
                        motor = self.id.node_id.u8(),
                        "Control SM: Configuring (step, purpose): ({:?}, {:?})",
                        step,
                        script.purpose
                    );
                    let done = match step {
                        ScriptStep::Nmt { expect, .. } => self.motor_state.nmt == *expect,
                        ScriptStep::Sdo(_) => match self.sdo.poll() {
                            // non-blocking
                            SdoPoll::Done(Ok(_)) => true,
                            SdoPoll::Done(Err(e)) => {
                                let err_script = script.clone();
                                let err_step = step.clone();
                                self.fault(MotorError::ScriptSdoError(err_step, err_script, e));
                                return;
                            }
                            SdoPoll::Busy => false,
                            SdoPoll::Idle => false,
                        },
                        ScriptStep::QuickStop => self.motor_state.cia402.current.is_quick_stopped(), // picked up in rpdo
                        ScriptStep::EnableOperation => {
                            self.motor_state.cia402.current == Cia402State::OperationEnabled // picked up in rpdo
                        }
                        ScriptStep::DisableOperation => {
                            self.motor_state.cia402.current == Cia402State::SwitchOnDisabled // picked up in rpdo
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
                            // Finish current script
                            self.finish_script();
                        } else {
                            // fires the entry action of the new step
                            if let Err(e) = self.perform_step(ctx) {
                                self.fault(e);
                            }
                        }
                    // Check for timeout
                    } else if ctx.now - script.started > step.timeout() {
                        trace!(
                            system = "Cia402Motor",
                            motor = self.id.node_id.u8(),
                            "Script deadline elapsed! (step, purpose): ({:?}, {:?})",
                            step,
                            script.purpose
                        );

                        let err_script = script.clone();
                        let err_step = step.clone();
                        self.fault(MotorError::ScriptTimeout(err_step, err_script.purpose));
                    } else {
                        trace!(
                            system = "Cia402Motor",
                            motor = self.id.node_id.u8(),
                            "Script not done & deadline not elapsed",
                        );
                    }
                } else {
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
                }
            }
        }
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
            ScriptStep::QuickStop | ScriptStep::EnableOperation | ScriptStep::DisableOperation => {
                self.motor_state.cia402.current
            } // via controlword, see below
            ScriptStep::Settle(_) => { // Intentionally empty
            }
        };
        script.started = ctx.now;

        Ok(())
    }

    pub fn on_sync_feedback(&mut self) {
        info!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "on_sync_feedback"
        );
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
                info!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got NMT CONTROL (setpoint) MSG: {:?}",
                    nmt_ctl
                );
            }

            MessageType::NmtMonitor(nmt_mon) => {
                info!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got NMT MONITOR (feedback) MSG: {:?}",
                    nmt_mon
                );

                self.motor_state.nmt = nmt_mon.current_state;
            }

            MessageType::RSDO(s) => {
                info!(
                    system = "Cia402Motor",
                    motor = self.id.node_id.u8(),
                    "Got RSDO {:?}",
                    s
                );
            }

            MessageType::TSDO(s) => {
                info!(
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

                    debug_assert!(
                        self.active_cfg.tpdo[pdo.num].is_some(),
                        "Cia402Motor::process_canopen_msg on unexpected TRDO num {}",
                        pdo.num
                    );

                    // Attempt to parse TPDO
                    match self
                        .active_cfg
                        .parse_tpdo(&pdo, &mut self.motor_state, &self.scaling)
                    {
                        Ok(_) => {
                            info!(
                                system = "Cia402Motor",
                                motor = self.id.node_id.u8(),
                                "RPDO parsing & feedback update success for motor: {}",
                                self.id.node_id.u8()
                            );

                            if self.motor_state.opmode.is_cyclic_synchronous() {
                                // Mark this RPDO as received for this cycle
                                self.tpdo_rx[pdo.num] = true;
                            }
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
        MotorFeedback::from_motor_state(&self.motor_state)
    }

    pub fn on_cycle_start(&mut self) {
        // Reset rdpo rx
        self.tpdo_rx = [false; 4];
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
                out.copy_from_slice(&self.id.device_name.as_bytes()[..8]);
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
                value: ODValue::I32(self.motor_state.pos.get::<millimeter>() as i32),
            },
            PdoSemantic::ActualVelocity => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I32(self.motor_state.vel.get::<meter_per_second>() as i32),
            },
            PdoSemantic::ActualTorque => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I16(self.motor_state.torque.get::<newton_meter>() as i16),
            },
            PdoSemantic::ActualOperationMode => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I8(self.motor_state.opmode.into()),
            },
            PdoSemantic::TargetOperationMode => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I8(self.active_setpoint.required_opmode().into()),
            },
            PdoSemantic::TargetPosition => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I32(self.targets.target_position),
            },
            PdoSemantic::TargetVelocity => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I32(self.targets.target_velocity),
            },
            PdoSemantic::TargetTorque => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::I16(self.targets.target_torque),
            },
            PdoSemantic::ProfileVelocity => PdoValue {
                semantic: semantic.clone(),
                value: ODValue::U32(self.limits.profile_velocity),
            },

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
        warn!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "MOTOR ESTOP TRIGGERED"
        );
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
        let Some(script) = self.active_script.as_mut() else {
            error!(
                system = "Cia402Motor",
                motor = self.id.node_id.u8(),
                "finish_script without active script"
            );
            self.fault(MotorError::Logic);
            return;
        };

        info!(
            system = "Cia402Motor",
            motor = self.id.node_id.u8(),
            "Finished {:?} script - Start Operating",
            script.purpose
        );
        self.control_state = ControllerState::Operating;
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
            if switching_opmode_requires_pdo_remapping(&self.motor_state.opmode, &new_opmode) {
                return true;
            }
        }

        false
    }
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
