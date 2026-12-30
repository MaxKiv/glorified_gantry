//! Synchronous embedding of the driver in another controller (currently the
//! C++ ROS 2 node). The embedding process is the active controller and owns
//! the complete RT/frontend lifecycle until [`EmbeddedDriver::stop`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thiserror::Error;
use tokio::runtime::Runtime;
use tokio::sync::broadcast;
use uom::si::f64::{Length, Torque, Velocity};
use uom::si::length::meter;
use uom::si::torque::newton_meter;
use uom::si::velocity::meter_per_second;

use crate::consts::cfg::{DEMO_GANTRY_CFG, TEST_GANTRY_CFG};
use crate::frontend::cmd::{CommandRequest, GantryCommand};
use crate::frontend::event::GantryEvent;
use crate::frontend::{CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, GantryHandle};
use crate::gantry::cfg::GantryCfg;
use crate::gantry::setpoint::GantrySetpoint;
use crate::lifecycle::{DriverLease, LeaseError};
use crate::oms::cyclic_pos::CyclicPositionSetpoint;
use crate::oms::cyclic_torque::CyclicTorqueSetpoint;
use crate::oms::cyclic_vel::CyclicVelocitySetpoint;
use crate::oms::setpoint::Setpoint;
use crate::rt::cmd::channel::CmdChannel;
use crate::rt::engine::RtEngine;
use crate::rt::event::event_channel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMode {
    Position,
    Velocity,
    Effort,
}

impl ControlMode {
    fn setpoint(self, value: [f64; 3], cfg: &GantryCfg) -> GantrySetpoint {
        let axis = |value: f64, cfg: &Option<crate::axis::cfg::AxisConfig>| {
            let scaling = &cfg.as_ref()?.scaling;
            Some(match self {
                ControlMode::Position => Setpoint::CyclicPosition(CyclicPositionSetpoint {
                    abs_target: scaling.to_device_pos(Length::new::<meter>(value)),
                }),
                ControlMode::Velocity => Setpoint::CyclicVelocity(CyclicVelocitySetpoint {
                    target: scaling.to_device_vel(Velocity::new::<meter_per_second>(value)),
                }),
                ControlMode::Effort => Setpoint::CyclicTorque(CyclicTorqueSetpoint {
                    target: scaling.to_device_torque(Torque::new::<newton_meter>(value)),
                }),
            })
        };
        GantrySetpoint {
            x: axis(value[0], &cfg.x),
            y: axis(value[1], &cfg.y),
            z: axis(value[2], &cfg.z),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DriverSnapshot {
    pub cycle: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub effort: [f64; 3],
    pub feedback_valid: bool,
    pub estop_latched: bool,
    pub watchdog_latched: bool,
    /// `RtState` discriminant: Idle=0, SingleCycle=1, Cyclic=2,
    /// Reconfiguring=3, StartingUp=4, Faulted=5, Shutdown=6.
    pub rt_state: u8,
    pub timeout_ms: u64,
}

#[derive(Debug, Error)]
pub enum EmbedError {
    #[error(transparent)]
    Lease(#[from] LeaseError),
    #[error("driver is not running")]
    NotRunning,
    #[error("unknown profile '{0}' (expected 'test' or 'demo')")]
    Profile(String),
    #[error("control value must be finite")]
    NonFinite,
    #[error("watchdog timeout must be greater than zero")]
    ZeroTimeout,
    #[error("unable to start RT engine: {0}")]
    Rt(String),
}

pub struct EmbeddedDriver {
    lease: Option<DriverLease>,
    cfg: GantryCfg,
    runtime: Runtime,
    handle: Option<GantryHandle>,
    rt_handle: Option<std::thread::JoinHandle<Result<(), crate::rt::error::RtError>>>,
    snapshot: Arc<Mutex<DriverSnapshot>>,
    next_id: AtomicU64,
    timeout: Duration,
    _collector: tokio::task::JoinHandle<()>,
}

impl EmbeddedDriver {
    pub fn start(
        interface: &str,
        profile: &str,
        owner: &str,
        watchdog_ms: u64,
    ) -> Result<Self, EmbedError> {
        if watchdog_ms == 0 {
            return Err(EmbedError::ZeroTimeout);
        }
        let cfg: GantryCfg = match profile {
            "test" => TEST_GANTRY_CFG,
            "demo" => DEMO_GANTRY_CFG,
            other => return Err(EmbedError::Profile(other.to_owned())),
        };
        let lease = DriverLease::acquire(interface, owner)?;

        let (rt_cmd_tx, rt_cmd_rx) =
            CmdChannel::<CMD_CH_SIZE>::new().map_err(|error| EmbedError::Rt(error.to_string()))?;
        let (rt_event_tx, rt_event_rx) =
            event_channel(EVENT_CH_SIZE).map_err(|error| EmbedError::Rt(error.to_string()))?;
        let rt_handle =
            RtEngine::try_start(interface.to_owned(), rt_cmd_rx, rt_event_tx, cfg.clone())
                .map_err(|error| EmbedError::Rt(error.to_string()))?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("gantry-embedded-tokio-runtime")
            .enable_all()
            .build()
            .map_err(|error| EmbedError::Rt(error.to_string()))?;

        let mut handle = GantryFrontend::start_on(runtime.handle(), rt_cmd_tx, rt_event_rx);
        let event_rx = std::mem::replace(&mut handle.event_rx, broadcast::channel(1).1);
        let snapshot = Arc::new(Mutex::new(DriverSnapshot {
            timeout_ms: watchdog_ms,
            ..DriverSnapshot::default()
        }));
        let collector = {
            let snapshot = Arc::clone(&snapshot);
            runtime.spawn(collect_events(event_rx, snapshot))
        };

        Ok(Self {
            lease: Some(lease),
            cfg,
            runtime,
            handle: Some(handle),
            rt_handle: Some(rt_handle),
            snapshot,
            next_id: AtomicU64::new(1),
            timeout: Duration::from_millis(watchdog_ms),
            _collector: collector,
        })
    }

    pub fn snapshot(&self) -> DriverSnapshot {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn send(&self, command: GantryCommand, with_watchdog: bool) -> Result<(), EmbedError> {
        let handle = self.handle.as_ref().ok_or(EmbedError::NotRunning)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut request = CommandRequest::tagged(id, command);
        if with_watchdog {
            request = request.with_timeout(self.timeout);
        }
        self.runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_millis(200), handle.cmd_tx.send(request)).await
            })
            .map_err(|_| EmbedError::NotRunning)?
            .map_err(|_| EmbedError::NotRunning)
    }

    pub fn submit(&self, mode: ControlMode, value: [f64; 3]) -> Result<(), EmbedError> {
        if value.iter().any(|v| !v.is_finite()) {
            return Err(EmbedError::NonFinite);
        }
        let setpoint = mode.setpoint(value, &self.cfg);
        self.send(GantryCommand::CyclicSetpoint(setpoint), true)
    }

    pub fn home(&self) -> Result<(), EmbedError> {
        self.send(GantryCommand::Home, false)
    }

    pub fn idle(&self) -> Result<(), EmbedError> {
        self.send(GantryCommand::Idle, false)
    }

    pub fn reset_estop(&self) -> Result<(), EmbedError> {
        self.send(GantryCommand::ResetEstop, false)
    }

    pub fn stop(&mut self) {
        if let Some(handle) = self.handle.as_ref() {
            // Do not use try_send here. Even when the command queue is full,
            // deactivation must enqueue Idle before asking the RT loop to exit.
            let _ = self.runtime.block_on(async {
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    handle
                        .cmd_tx
                        .send(CommandRequest::untagged(GantryCommand::Idle)),
                )
                .await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    handle
                        .cmd_tx
                        .send(CommandRequest::untagged(GantryCommand::Shutdown)),
                )
                .await;
            });
        }
        if let Some(rt) = self.rt_handle.take() {
            let _ = rt.join();
        }
        self.handle.take();
        self.lease.take();
    }
}

impl Drop for EmbeddedDriver {
    fn drop(&mut self) {
        if self.rt_handle.is_some() {
            self.stop();
        }
    }
}

async fn collect_events(
    mut rx: broadcast::Receiver<GantryEvent>,
    snapshot: Arc<Mutex<DriverSnapshot>>,
) {
    loop {
        match rx.recv().await {
            Ok(event) => {
                let mut snapshot = snapshot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match event {
                    GantryEvent::Feedback(feedback) => {
                        snapshot.cycle = feedback.cycle().cycle_number();
                        snapshot.feedback_valid = true;
                        for (idx, axis) in [
                            feedback.gantry().x.as_ref(),
                            feedback.gantry().y.as_ref(),
                            feedback.gantry().z.as_ref(),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if let Some(axis) = axis {
                                snapshot.position[idx] = axis.master.pos.get::<meter>();
                                snapshot.velocity[idx] = axis.master.vel.get::<meter_per_second>();
                                snapshot.effort[idx] = axis.master.torque.get::<newton_meter>();
                            }
                        }
                    }
                    GantryEvent::Nodes(nodes) => {
                        snapshot.estop_latched = nodes.estop_latched;
                        snapshot.watchdog_latched = nodes.watchdog_latched;
                        snapshot.rt_state = nodes.rt_state as u8;
                        snapshot.feedback_valid =
                            nodes.nodes.iter().any(|node| node.feedback_valid);
                    }
                    GantryEvent::Error => snapshot.feedback_valid = false,
                    GantryEvent::Shutdown => snapshot.rt_state = 6,
                    _ => {}
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}
