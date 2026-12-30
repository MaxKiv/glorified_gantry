//! Trajectory generation utilities for cyclic synchronous operating modes.
//!
//! The motor-controller public setpoint types use device units, while this
//! module works in SI units so trajectories can be shared between axes with
//! different scalings. Use [`TrapezoidalTrajectory::sample`] with the elapsed
//! time since the start of motion and convert the result with the axis
//! [`crate::axis::scaling::AxisScaling`] if raw ticks are required.
//!
//! For streaming from a non-RT frontend, use [`TrajectoryStream`] which turns
//! a trajectory into a sequence of [`crate::oms::setpoint::Setpoint`] values.

use std::time::Duration;

use uom::si::{
    acceleration::meter_per_second_squared,
    f64::{Acceleration, Length, Velocity},
    length::meter,
    velocity::meter_per_second,
};

use crate::oms::cyclic_pos::CyclicPositionSetpoint;
use crate::oms::cyclic_torque::CyclicTorqueSetpoint;
use crate::oms::cyclic_vel::CyclicVelocitySetpoint;
use crate::oms::setpoint::Setpoint;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrajectorySample {
    /// Position at the sample time.
    pub position: Length,
    /// Velocity at the sample time.
    pub velocity: Velocity,
    /// Acceleration at the sample time.
    pub acceleration: Acceleration,
}

impl TrajectorySample {
    pub fn zero() -> Self {
        Self {
            position: Length::new::<meter>(0.0),
            velocity: Velocity::new::<meter_per_second>(0.0),
            acceleration: Acceleration::new::<meter_per_second_squared>(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TrajectoryError {
    #[error("trajectory limits must be strictly positive")]
    InvalidLimits,
}

/// Closed-form, time-parameterised trapezoidal (or triangular, when the
/// target cannot be reached at max velocity) position trajectory.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrapezoidalTrajectory {
    start: Length,
    target: Length,
    max_velocity: Velocity,
    max_acceleration: Acceleration,
    max_deceleration: Acceleration,
    direction: f64,
    accel_time: f64,
    cruise_time: f64,
    decel_time: f64,
    accel_distance: f64,
    cruise_distance: f64,
    total_distance: f64,
}

impl TrapezoidalTrajectory {
    pub fn new(
        start: Length,
        target: Length,
        max_velocity: Velocity,
        max_acceleration: Acceleration,
    ) -> Result<Self, TrajectoryError> {
        let max_deceleration = max_acceleration;
        Self::with_deceleration(
            start,
            target,
            max_velocity,
            max_acceleration,
            max_deceleration,
        )
    }

    pub fn with_deceleration(
        start: Length,
        target: Length,
        max_velocity: Velocity,
        max_acceleration: Acceleration,
        max_deceleration: Acceleration,
    ) -> Result<Self, TrajectoryError> {
        let vmax = max_velocity.get::<meter_per_second>().abs();
        let amax = max_acceleration.get::<meter_per_second_squared>().abs();
        let dmax = max_deceleration.get::<meter_per_second_squared>().abs();
        if vmax <= 0.0
            || amax <= 0.0
            || dmax <= 0.0
            || !vmax.is_finite()
            || !amax.is_finite()
            || !dmax.is_finite()
        {
            return Err(TrajectoryError::InvalidLimits);
        }

        let start_m = start.get::<meter>();
        let target_m = target.get::<meter>();
        let delta = target_m - start_m;
        let direction = if delta >= 0.0 { 1.0 } else { -1.0 };
        let distance = delta.abs();

        // Shortest possible triangular profile.
        let triangular_peak = (2.0 * distance * amax * dmax / (amax + dmax)).sqrt();
        let peak_velocity = vmax.min(triangular_peak);

        let accel_time = peak_velocity / amax;
        let decel_time = peak_velocity / dmax;
        let accel_distance = 0.5 * accel_time * peak_velocity;
        let decel_distance = 0.5 * decel_time * peak_velocity;
        let cruise_distance = (distance - accel_distance - decel_distance).max(0.0);
        let cruise_time = if peak_velocity > 0.0 {
            cruise_distance / peak_velocity
        } else {
            0.0
        };

        Ok(Self {
            start,
            target,
            max_velocity,
            max_acceleration,
            max_deceleration,
            direction,
            accel_time,
            cruise_time,
            decel_time,
            accel_distance,
            cruise_distance,
            total_distance: distance,
        })
    }

    pub fn start(&self) -> Length {
        self.start
    }

    pub fn target(&self) -> Length {
        self.target
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64((self.accel_time + self.cruise_time + self.decel_time).max(0.0))
    }

    pub fn is_finished_at(&self, elapsed: Duration) -> bool {
        elapsed >= self.duration()
    }

    /// Sample the trajectory at `elapsed` time after motion start.
    pub fn sample(&self, elapsed: Duration) -> TrajectorySample {
        let t = elapsed.as_secs_f64().max(0.0);
        let amax = self
            .max_acceleration
            .get::<meter_per_second_squared>()
            .abs();
        let dmax = self
            .max_deceleration
            .get::<meter_per_second_squared>()
            .abs();
        let vmax = self.max_velocity.get::<meter_per_second>().abs();

        let total_time = self.accel_time + self.cruise_time + self.decel_time;
        if total_time <= f64::EPSILON || t >= total_time {
            return TrajectorySample {
                position: self.target,
                velocity: Velocity::new::<meter_per_second>(0.0),
                acceleration: Acceleration::new::<meter_per_second_squared>(0.0),
            };
        }

        let (distance, velocity, accel) = if t < self.accel_time {
            let v = amax * t;
            (0.5 * amax * t * t, v, amax)
        } else if t < self.accel_time + self.cruise_time {
            let peak_velocity = amax * self.accel_time;
            (
                self.accel_distance + peak_velocity * (t - self.accel_time),
                peak_velocity,
                0.0,
            )
        } else {
            let td = t - self.accel_time - self.cruise_time;
            let peak_velocity = dmax * self.decel_time;
            let distance = self.accel_distance + self.cruise_distance + peak_velocity * td
                - 0.5 * dmax * td * td;
            let velocity = (peak_velocity - dmax * td).max(0.0);
            (distance, velocity, -dmax)
        };

        let distance = distance.clamp(0.0, self.total_distance);
        let start_m = self.start.get::<meter>();
        let position = Length::new::<meter>(start_m + self.direction * distance);
        let velocity = Velocity::new::<meter_per_second>(self.direction * velocity.min(vmax));
        let acceleration = Acceleration::new::<meter_per_second_squared>(self.direction * accel);

        TrajectorySample {
            position,
            velocity,
            acceleration,
        }
    }

    /// Convenience for cyclic position mode device ticks.
    pub fn sample_ticks(&self, elapsed: Duration, ticks_per_meter: f64) -> i32 {
        let sample = self.sample(elapsed);
        (sample.position.get::<meter>() * ticks_per_meter).round() as i32
    }
}

/// Turns a trajectory into cyclic position setpoints for a given number of
/// samples at a fixed period. This is useful for frontends that stream
/// `GantryCommand::CyclicSetpoint` values to the RT engine.
pub struct TrajectoryStream {
    trajectory: TrajectorySampleSource,
    period: Duration,
    elapsed: Duration,
    ticks_per_meter: f64,
}

enum TrajectorySampleSource {
    Position(TrapezoidalTrajectory),
}

impl TrajectoryStream {
    pub fn position(
        trajectory: TrapezoidalTrajectory,
        period: Duration,
        ticks_per_meter: f64,
    ) -> Self {
        Self {
            trajectory: TrajectorySampleSource::Position(trajectory),
            period,
            elapsed: Duration::ZERO,
            ticks_per_meter,
        }
    }

    pub fn period(&self) -> Duration {
        self.period
    }
}

impl Iterator for TrajectoryStream {
    type Item = Setpoint;

    fn next(&mut self) -> Option<Self::Item> {
        let TrajectorySampleSource::Position(trajectory) = &self.trajectory;
        if self.elapsed > trajectory.duration() {
            return None;
        }
        let ticks = trajectory.sample_ticks(self.elapsed, self.ticks_per_meter);
        self.elapsed += self.period;
        Some(Setpoint::CyclicPosition(CyclicPositionSetpoint {
            abs_target: ticks,
        }))
    }
}

/// Build a cyclic torque setpoint from a raw device torque value.
pub fn cyclic_torque_setpoint(target: i16) -> Setpoint {
    Setpoint::CyclicTorque(CyclicTorqueSetpoint { target })
}

/// Build a cyclic velocity setpoint from a raw device velocity value.
pub fn cyclic_velocity_setpoint(target: i32) -> Setpoint {
    Setpoint::CyclicVelocity(CyclicVelocitySetpoint { target })
}

/// Convert a sampled velocity into a raw cyclic velocity setpoint.
pub fn cyclic_velocity_from_sample(
    sample: TrajectorySample,
    ticks_per_meter_per_second: f64,
) -> Setpoint {
    let target =
        (sample.velocity.get::<meter_per_second>() * ticks_per_meter_per_second).round() as i32;
    cyclic_velocity_setpoint(target)
}

/// Linear torque ramp sampled for cyclic synchronous torque mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TorqueRamp {
    start: f64,
    target: f64,
    duration: Duration,
}

impl TorqueRamp {
    pub fn new(start: f64, target: f64, duration: Duration) -> Self {
        Self {
            start,
            target,
            duration,
        }
    }

    pub fn sample_raw(&self, elapsed: Duration) -> i16 {
        if self.duration.is_zero() || elapsed >= self.duration {
            return self.target.round() as i16;
        }
        let t = (elapsed.as_secs_f64() / self.duration.as_secs_f64()).clamp(0.0, 1.0);
        (self.start + (self.target - self.start) * t).round() as i16
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }
}

use uom::si::f64::Torque;

use crate::axis::scaling::AxisScaling;

/// Per-axis cyclic trajectory command accepted by the RT engine.
#[derive(Debug, Clone, PartialEq)]
pub enum AxisTrajectory {
    /// Trapezoidal position trajectory from the current feedback position to
    /// `target`, executed in cyclic synchronous position mode.
    CyclicPosition {
        target: Length,
        max_velocity: Velocity,
        max_acceleration: Acceleration,
    },
    /// Linear velocity ramp in cyclic synchronous velocity mode.
    CyclicVelocity {
        target: Velocity,
        duration: Duration,
    },
    /// Linear torque ramp in cyclic synchronous torque mode.
    CyclicTorque { target: Torque, duration: Duration },
}

impl AxisTrajectory {
    pub fn duration(&self, start_position: Length) -> Duration {
        match self {
            AxisTrajectory::CyclicPosition {
                target,
                max_velocity,
                max_acceleration,
            } => TrapezoidalTrajectory::new(
                start_position,
                *target,
                *max_velocity,
                *max_acceleration,
            )
            .map(|t| t.duration())
            .unwrap_or(Duration::ZERO),
            AxisTrajectory::CyclicVelocity { duration, .. } => *duration,
            AxisTrajectory::CyclicTorque { duration, .. } => *duration,
        }
    }

    pub fn sample(
        &self,
        start_position: Length,
        elapsed: Duration,
        scaling: &AxisScaling,
    ) -> Setpoint {
        match self {
            AxisTrajectory::CyclicPosition {
                target,
                max_velocity,
                max_acceleration,
            } => {
                let ticks = TrapezoidalTrajectory::new(
                    start_position,
                    *target,
                    *max_velocity,
                    *max_acceleration,
                )
                .map(|t| {
                    let sample = t.sample(elapsed);
                    scaling.to_device_pos(sample.position)
                })
                .unwrap_or_else(|_| scaling.to_device_pos(*target));
                Setpoint::CyclicPosition(CyclicPositionSetpoint { abs_target: ticks })
            }
            AxisTrajectory::CyclicVelocity { target, duration } => {
                let target_raw = scaling.to_device_vel(*target) as f64;
                let raw = if duration.is_zero() {
                    target_raw.round() as i32
                } else {
                    let t = (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0);
                    (target_raw * t).round() as i32
                };
                cyclic_velocity_setpoint(raw)
            }
            AxisTrajectory::CyclicTorque { target, duration } => {
                let target_raw = scaling.to_device_torque(*target) as f64;
                let raw = if duration.is_zero() {
                    target_raw.round() as i16
                } else {
                    let t = (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0);
                    (target_raw * t).round() as i16
                };
                cyclic_torque_setpoint(raw)
            }
        }
    }
}

/// Multi-axis trajectory command for the RT engine.
#[derive(Debug, Clone, PartialEq)]
pub struct GantryTrajectory {
    pub x: Option<AxisTrajectory>,
    pub y: Option<AxisTrajectory>,
    pub z: Option<AxisTrajectory>,
}

impl GantryTrajectory {
    pub fn duration(&self, x: Option<Length>, y: Option<Length>, z: Option<Length>) -> Duration {
        [
            self.x
                .as_ref()
                .map(|t| t.duration(x.unwrap_or(Length::new::<meter>(0.0)))),
            self.y
                .as_ref()
                .map(|t| t.duration(y.unwrap_or(Length::new::<meter>(0.0)))),
            self.z
                .as_ref()
                .map(|t| t.duration(z.unwrap_or(Length::new::<meter>(0.0)))),
        ]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(Duration::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uom::si::acceleration::meter_per_second_squared;
    use uom::si::length::millimeter;
    use uom::si::velocity::meter_per_second;

    #[test]
    fn trapezoidal_profile_reaches_target_and_respects_limits() {
        let start = Length::new::<millimeter>(0.0);
        let target = Length::new::<millimeter>(10.0);
        let vmax = Velocity::new::<meter_per_second>(0.05);
        let amax = Acceleration::new::<meter_per_second_squared>(0.5);
        let trajectory = TrapezoidalTrajectory::new(start, target, vmax, amax).unwrap();
        assert!(trajectory.duration() > Duration::ZERO);

        let first = trajectory.sample(Duration::ZERO);
        assert!((first.position.get::<millimeter>()).abs() < 1e-9);
        assert!(first.velocity.get::<meter_per_second>().abs() < 1e-9);

        let mut last = 0.0;
        for i in 0..100 {
            let t = trajectory.duration().mul_f64(i as f64 / 99.0);
            let sample = trajectory.sample(t);
            let pos = sample.position.get::<millimeter>();
            assert!(pos >= last - 1e-6);
            last = pos;
            assert!(sample.velocity.get::<meter_per_second>().abs() <= 0.0501);
            assert!(sample.acceleration.get::<meter_per_second_squared>().abs() <= 0.5001);
        }
        let end = trajectory.sample(trajectory.duration());
        assert!((end.position.get::<millimeter>() - 10.0).abs() < 1e-6);
        assert!(trajectory.is_finished_at(trajectory.duration()));
    }

    #[test]
    fn triangle_profile_when_target_is_close() {
        let start = Length::new::<millimeter>(0.0);
        let target = Length::new::<millimeter>(0.1);
        let vmax = Velocity::new::<meter_per_second>(10.0);
        let amax = Acceleration::new::<meter_per_second_squared>(0.01);
        let trajectory = TrapezoidalTrajectory::new(start, target, vmax, amax).unwrap();
        let mid = trajectory.sample(trajectory.duration() / 2);
        assert!(mid.velocity.get::<meter_per_second>() < 10.0);
        let end = trajectory.sample(trajectory.duration());
        assert!((end.position.get::<millimeter>() - 0.1).abs() < 1e-6);
    }

    #[test]
    fn torque_ramp_interpolates() {
        let ramp = TorqueRamp::new(0.0, 100.0, Duration::from_millis(100));
        assert_eq!(ramp.sample_raw(Duration::ZERO), 0);
        assert_eq!(ramp.sample_raw(Duration::from_millis(50)), 50);
        assert_eq!(ramp.sample_raw(Duration::from_millis(100)), 100);
        assert_eq!(ramp.sample_raw(Duration::from_millis(500)), 100);
    }

    #[test]
    fn trajectory_stream_emits_cyclic_position_setpoints() {
        let start = Length::new::<millimeter>(0.0);
        let target = Length::new::<millimeter>(1.0);
        let trajectory = TrapezoidalTrajectory::new(
            start,
            target,
            Velocity::new::<meter_per_second>(1.0),
            Acceleration::new::<meter_per_second_squared>(10.0),
        )
        .unwrap();
        let points: Vec<_> =
            TrajectoryStream::position(trajectory, Duration::from_millis(10), 1000.0).collect();
        assert!(points.len() >= 2);
        assert!(matches!(points[0], Setpoint::CyclicPosition(_)));
        assert!(matches!(points.last(), Some(Setpoint::CyclicPosition(_))));
    }
}
