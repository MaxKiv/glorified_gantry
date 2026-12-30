//! Conversion and validation of operator intents into domain commands.
//!
//! Keeping scaling here means an operator interface can accept physical units
//! without duplicating the device-unit rules owned by the controller.

use crate::{
    axis::Axis,
    frontend::cmd::GantryCommand,
    gantry::{cfg::GantryCfg, setpoint::GantrySetpoint},
    oms::{
        position::{PositionFlagsCW, PositionSetpoint},
        setpoint::Setpoint,
    },
};
use uom::si::{
    f64::{Length, Velocity},
    length::millimeter,
    velocity::meter_per_second,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OperatorError {
    #[error("axis {0:?} is not configured in this gantry")]
    AxisNotConfigured(Axis),
    #[error("{field} must be a finite number")]
    NotFinite { field: &'static str },
    #[error("{field} must be greater than zero")]
    NotPositive { field: &'static str },
    #[error("{field} is outside the device range")]
    OutOfRange { field: &'static str },
}

/// Build an absolute Profile Position command for one configured axis.
///
/// The target and profile velocity are supplied in physical units and scaled
/// with the selected axis' configuration. Only the selected axis is included;
/// other axes keep their current setpoint.
pub fn profile_position(
    cfg: &GantryCfg,
    axis: Axis,
    target: Length,
    profile_velocity: Velocity,
) -> Result<GantryCommand, OperatorError> {
    let axis_cfg = match axis {
        Axis::X => cfg.x.as_ref(),
        Axis::Y => cfg.y.as_ref(),
        Axis::Z => cfg.z.as_ref(),
    }
    .ok_or(OperatorError::AxisNotConfigured(axis))?;

    let target_mm = target.get::<millimeter>();
    let velocity_mps = profile_velocity.get::<meter_per_second>();
    if !target_mm.is_finite() {
        return Err(OperatorError::NotFinite { field: "target" });
    }
    if !velocity_mps.is_finite() {
        return Err(OperatorError::NotFinite {
            field: "profile velocity",
        });
    }
    if velocity_mps <= 0.0 {
        return Err(OperatorError::NotPositive {
            field: "profile velocity",
        });
    }

    let target_ticks = target_mm * axis_cfg.scaling.pos_to_ticks;
    if !target_ticks.is_finite() || target_ticks < i32::MIN as f64 || target_ticks > i32::MAX as f64
    {
        return Err(OperatorError::OutOfRange { field: "target" });
    }
    let velocity_ticks = velocity_mps * axis_cfg.scaling.vel_to_ticks;
    if !velocity_ticks.is_finite() || velocity_ticks < 1.0 || velocity_ticks > u32::MAX as f64 {
        return Err(OperatorError::OutOfRange {
            field: "profile velocity",
        });
    }

    let setpoint = Setpoint::ProfilePosition(PositionSetpoint {
        flags: PositionFlagsCW::absolute(),
        target: target_ticks.round() as i32,
        profile_velocity: velocity_ticks.round() as u32,
    });
    let (x, y, z) = match axis {
        Axis::X => (Some(setpoint), None, None),
        Axis::Y => (None, Some(setpoint), None),
        Axis::Z => (None, None, Some(setpoint)),
    };
    Ok(GantryCommand::Setpoint(GantrySetpoint { x, y, z }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::cfg::TEST_GANTRY_CFG;
    use uom::si::length::meter;

    #[test]
    fn profile_position_scales_target_and_speed_for_the_selected_axis() {
        let target = Length::new::<millimeter>(10.0);
        let velocity = Velocity::new::<meter_per_second>(0.05);
        let command = profile_position(&TEST_GANTRY_CFG, Axis::X, target, velocity).unwrap();
        let GantryCommand::Setpoint(setpoint) = command else {
            panic!("expected Setpoint");
        };
        assert!(setpoint.y.is_none() && setpoint.z.is_none());
        let Some(Setpoint::ProfilePosition(position)) = setpoint.x else {
            panic!("expected profile position");
        };
        let scaling = &TEST_GANTRY_CFG.x.unwrap().scaling;
        assert_eq!(position.target, scaling.to_device_pos(target));
        assert_eq!(
            position.profile_velocity,
            scaling.to_device_abs_vel(velocity)
        );
        assert_eq!(position.flags, PositionFlagsCW::absolute());
    }

    #[test]
    fn profile_position_rejects_unconfigured_axis_and_invalid_values() {
        assert_eq!(
            profile_position(
                &TEST_GANTRY_CFG,
                Axis::Y,
                Length::new::<millimeter>(1.0),
                Velocity::new::<meter_per_second>(0.01),
            ),
            Err(OperatorError::AxisNotConfigured(Axis::Y))
        );
        assert_eq!(
            profile_position(
                &TEST_GANTRY_CFG,
                Axis::X,
                Length::new::<millimeter>(f64::NAN),
                Velocity::new::<meter_per_second>(0.01),
            ),
            Err(OperatorError::NotFinite { field: "target" })
        );
        assert_eq!(
            profile_position(
                &TEST_GANTRY_CFG,
                Axis::X,
                Length::new::<millimeter>(1.0),
                Velocity::new::<meter_per_second>(0.0),
            ),
            Err(OperatorError::NotPositive {
                field: "profile velocity"
            })
        );
        assert_eq!(
            profile_position(
                &TEST_GANTRY_CFG,
                Axis::X,
                Length::new::<meter>(1e20),
                Velocity::new::<meter_per_second>(0.01),
            ),
            Err(OperatorError::OutOfRange { field: "target" })
        );
    }
}
