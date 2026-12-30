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
