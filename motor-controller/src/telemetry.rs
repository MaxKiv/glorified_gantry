//! Telemetry, diagnostics and bus statistics exposed by the RT engine.
//!
//! All values are plain `Copy`/`Clone` snapshots; collecting or publishing
//! telemetry never performs I/O or heap allocation on the RT thread.

use std::time::Duration;

use uom::si::{
    f64::{Length, Torque, Velocity},
    length::millimeter,
    torque::newton_meter,
    velocity::meter_per_second,
};

/// Difference between the active setpoint and measured motor feedback.
///
/// Values are signed (`target - actual`) in SI units. Modes which have no
/// target for a quantity leave that component at zero.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TrackingError {
    pub position: Length,
    pub velocity: Velocity,
    pub torque: Torque,
}

impl TrackingError {
    pub fn zero() -> Self {
        Self::default()
    }

    pub fn position_mm(&self) -> f64 {
        self.position.get::<millimeter>()
    }

    pub fn velocity_mps(&self) -> f64 {
        self.velocity.get::<meter_per_second>()
    }

    pub fn torque_nm(&self) -> f64 {
        self.torque.get::<newton_meter>()
    }

    /// True when every populated tracking error is within the supplied limits.
    pub fn is_within(&self, position: Length, velocity: Velocity, torque: Torque) -> bool {
        self.position.abs() <= position
            && self.velocity.abs() <= velocity
            && self.torque.abs() <= torque
    }
}

impl std::fmt::Display for TrackingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "pos={:.4}mm vel={:.4}m/s torque={:.4}Nm",
            self.position_mm(),
            self.velocity_mps(),
            self.torque_nm()
        )
    }
}

/// Approximate CAN 2.0A frame length on the wire including bit-stuffing worst
/// case is not modelled; this uses the standard fixed overhead formula.
pub const CAN_FRAME_OVERHEAD_BITS: u64 = 47;

/// Cumulative counters maintained by the socketcan/CanOpen layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CanBusCounters {
    pub tx_frames: u64,
    pub tx_bytes: u64,
    pub rx_frames: u64,
    pub rx_bytes: u64,
}

impl CanBusCounters {
    pub fn delta_since(&self, previous: &Self) -> Self {
        Self {
            tx_frames: self.tx_frames.saturating_sub(previous.tx_frames),
            tx_bytes: self.tx_bytes.saturating_sub(previous.tx_bytes),
            rx_frames: self.rx_frames.saturating_sub(previous.rx_frames),
            rx_bytes: self.rx_bytes.saturating_sub(previous.rx_bytes),
        }
    }

    pub fn total_frames(&self) -> u64 {
        self.tx_frames + self.rx_frames
    }

    pub fn wire_bits(&self) -> u64 {
        self.total_frames() * CAN_FRAME_OVERHEAD_BITS + (self.tx_bytes + self.rx_bytes) * 8
    }
}

/// Snapshot of RT bus, timing and error statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusStatistics {
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub can_errors: u64,
    pub feedback_timeouts: u64,
    pub cycle_overruns: u64,
    pub dropped_events: u64,
    /// Instantaneous CAN bus load during the most recent sampling interval, 0..=100.
    pub bus_load_percent: f64,
    /// Highest sampled bus load seen since the engine started.
    pub peak_bus_load_percent: f64,
    /// Configured CAN bitrate used for the busload calculation.
    pub bitrate_bps: u32,
    pub elapsed: Duration,
}

impl Default for BusStatistics {
    fn default() -> Self {
        Self {
            tx_frames: 0,
            rx_frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
            can_errors: 0,
            feedback_timeouts: 0,
            cycle_overruns: 0,
            dropped_events: 0,
            bus_load_percent: 0.0,
            peak_bus_load_percent: 0.0,
            bitrate_bps: 1_000_000,
            elapsed: Duration::ZERO,
        }
    }
}

impl BusStatistics {
    pub fn total_frames(&self) -> u64 {
        self.tx_frames + self.rx_frames
    }

    pub fn bus_load_fraction(&self) -> f64 {
        self.bus_load_percent / 100.0
    }
}

impl std::fmt::Display for BusStatistics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "bus_load={:.2}% (peak {:.2}%) tx={} rx={} errors={} timeouts={} overruns={} dropped_events={}",
            self.bus_load_percent,
            self.peak_bus_load_percent,
            self.tx_frames,
            self.rx_frames,
            self.can_errors,
            self.feedback_timeouts,
            self.cycle_overruns,
            self.dropped_events
        )
    }
}
