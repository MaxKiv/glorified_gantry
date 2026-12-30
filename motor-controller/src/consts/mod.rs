pub mod cfg;
pub mod params;
pub mod pdo;

use std::time::Duration;

use crate::motor::limits::MotorLimits;

pub const MAX_NODE_ID: usize = 4;

pub struct RtConfig {
    /// RT Thread SYNC cycle period
    pub cycle_period: Duration,

    /// RT Thread max feedback period
    pub feedback_period: Duration,

    /// Tokio -> RT thread cmd queue size
    /// No more consecutive commands can be handled
    pub cmd_channel_size: usize,

    /// RT <-> async command queue size
    /// No more consecutive commands can be handled
    pub cmd_queue_size: usize,

    /// RT <-> async event queue size
    /// No more consecutive events can be observed
    pub event_channel_size: usize,

    /// TODO: determine this, although it seems can.read_frame()
    /// always returns io::error::WouldBlock after 1 call when
    /// CAN.set_nonblocking(true)
    pub can_frames_per_poll: usize,

    /// Maximum tolerated axis skew
    pub max_axis_skew_mm: f64,

    /// Nominal CAN bitrate used for busload statistics.
    pub can_bitrate_bps: u32,

    /// Interval for periodic telemetry events / logs.
    pub telemetry_period: Duration,
}

// --- Tunable constants ---
pub const RT_CONFIG: RtConfig = RtConfig {
    // 1 kHz SYNC / cyclic setpoint cadence (matches the CiA 402 design goal).
    cycle_period: Duration::from_millis(5),
    feedback_period: Duration::from_millis(20),
    cmd_queue_size: 64,
    cmd_channel_size: 8,
    event_channel_size: 64,
    can_frames_per_poll: 64,
    max_axis_skew_mm: 1.0,
    can_bitrate_bps: 1_000_000,
    telemetry_period: Duration::from_millis(100),
};

pub const DEMO_LIMITS: MotorLimits = MotorLimits {
    profile_velocity: 30u32,       // Revs/minute
    profile_acceleration: 20_000,  // Counts/s^2
    profile_decceleration: 20_000, // Counts/s^2
};

pub const TEST_LIMITS: MotorLimits = MotorLimits {
    profile_velocity: 15u32,       // Revs/minute
    profile_acceleration: 20_000,  // Counts/s^2
    profile_decceleration: 20_000, // Counts/s^2
};
