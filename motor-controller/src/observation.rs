//! Coherent, read-only observations for operator interfaces and loggers.
//!
//! These values are produced by the RT engine from the current control cycle.
//! A display must not try to reconstruct node validity from last-known values:
//! [`NodeObservation::feedback_valid`] states whether the node contributed
//! feedback to the cycle that produced the snapshot.

use crate::axis::Axis;
use crate::canopen::nmt::NmtState;
use crate::motor::cia402::state::Cia402State;
use crate::oms::OperationMode;
use crate::rt::engine::RtState;
use crate::telemetry::TrackingError;
use uom::si::f64::{Length, Torque, Velocity};

/// Maximum number of drives managed by one gantry (three axes, master + slave).
pub const MAX_NODES: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRole {
    Master,
    Slave,
}

impl std::fmt::Display for NodeRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            NodeRole::Master => "master",
            NodeRole::Slave => "slave",
        })
    }
}

/// Last reported state of one configured CANopen drive.
///
/// `feedback_valid` only describes the cycle in this snapshot. Values remain
/// present when it is false so an operator can inspect the last known state,
/// but they must be presented as invalid/stale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeObservation {
    pub node_id: u8,
    pub axis: Axis,
    pub role: NodeRole,
    pub device_name: &'static str,
    pub nmt_state: NmtState,
    pub cia402_state: Cia402State,
    pub opmode: OperationMode,
    pub position: Length,
    pub velocity: Velocity,
    pub torque: Torque,
    pub tracking_error: TrackingError,
    pub feedback_valid: bool,
    pub estop_latched: bool,
}

/// Fixed-capacity node list; constructing it does not allocate on the RT thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeList {
    nodes: [Option<NodeObservation>; MAX_NODES],
}

impl Default for NodeList {
    fn default() -> Self {
        Self::new()
    }
}

impl NodeList {
    pub const fn new() -> Self {
        Self {
            nodes: [None; MAX_NODES],
        }
    }

    pub fn push(&mut self, node: NodeObservation) {
        if let Some(slot) = self.nodes.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(node);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &NodeObservation> {
        self.nodes.iter().flatten()
    }

    pub fn len(&self) -> usize {
        self.nodes.iter().flatten().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Snapshot published at telemetry cadence alongside the bus statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeSnapshot {
    pub cycle: u64,
    pub rt_state: RtState,
    pub estop_latched: bool,
    pub watchdog_latched: bool,
    pub nodes: NodeList,
}

impl NodeSnapshot {
    pub fn node(&self, node_id: u8) -> Option<&NodeObservation> {
        self.nodes.iter().find(|node| node.node_id == node_id)
    }
}
