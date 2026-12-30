use uom::si::{
    f64::{Length, Torque, Velocity},
    length::millimeter,
    torque::newton_meter,
    velocity::millimeter_per_second,
};

pub use crate::telemetry::TrackingError;
use crate::{motor::state::MotorState, oms::OperationMode, sw::StatusWord};

#[derive(Debug, Clone, PartialEq)]
pub struct MotorFeedback {
    pub sw: StatusWord,
    pub pos: Length,
    pub vel: Velocity,
    pub torque: Torque,
    pub opmode: OperationMode,
    /// Signed target - actual error in SI units for the active setpoint.
    pub tracking_error: TrackingError,
}

impl MotorFeedback {
    pub fn new() -> Self {
        Self {
            sw: StatusWord::default(),
            pos: Length::new::<millimeter>(0.0),
            vel: Velocity::new::<millimeter_per_second>(0.0),
            torque: Torque::new::<newton_meter>(0.0),
            opmode: OperationMode::default(),
            tracking_error: TrackingError::zero(),
        }
    }

    pub fn from_motor_state(state: &MotorState) -> MotorFeedback {
        Self::from_motor_state_with_tracking(state, TrackingError::zero())
    }

    pub fn from_motor_state_with_tracking(
        state: &MotorState,
        tracking_error: TrackingError,
    ) -> MotorFeedback {
        MotorFeedback {
            sw: state.sw,
            pos: state.pos,
            vel: state.vel,
            torque: state.torque,
            opmode: state.opmode,
            tracking_error,
        }
    }
}
