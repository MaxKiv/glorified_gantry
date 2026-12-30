# motor-controller

Real-time CiA 402 / CANopen driver for single- and multi-axis gantries on
SocketCAN-capable Linux targets.

## Capabilities

- **Startup / parametrisation** – NMT pre-operational entry, SDO parameter
  download, PDO mapping validation/remapping, NMT start and CiA 402 enable.
- **Operating modes** – Homing, Profile Position, Profile Velocity,
  Profile Torque, and Cyclic Synchronous Position/Velocity/Torque, including
  automatic PDO remapping when switching between modes.
- **Cyclic torque / trajectory streaming** – cyclic setpoints use latest-value
  semantics at the 200 Hz RT SYNC boundary; `trajectory::TrapezoidalTrajectory`,
  `trajectory::TorqueRamp`, `trajectory::AxisTrajectory` and
  `GantryCommand::Trajectory` generate time-parameterised cyclic setpoints.
- **Safety** – latched ESTOP when axis master/slave skew exceeds
  `RT_CONFIG.max_axis_skew_mm`; drives are commanded to QuickStopActive and new
  motion commands are ignored until `GantryCommand::ResetEstop`.
- **Telemetry and logging** – every `CycleFeedback` carries `CycleTiming`,
  per-motor `TrackingError` and CAN `BusStatistics` (bus load, frame counts,
  feedback timeouts, overruns, dropped events). Periodic
  `GantryEvent::Telemetry` snapshots and structured tracing logs are emitted.
- **RT architecture** – one `poll()` loop owning SocketCAN RX/TX, SYNC timer,
  feedback deadline timer, command eventfd and SPSC queues; no blocking I/O in
  the motor state machines.

## Public entry points

```rust
use motor_controller::{
    frontend::{GantryFrontend, cmd::GantryCommand, event::GantryEvent},
    rt::{cmd::channel::CmdChannel, engine::RtEngine, event::event_channel},
};
```

Build a `GantryCfg` from `consts::cfg`, start `RtEngine::start(...)` on its
dedicated RT thread, and bridge commands/events with `GantryFrontend`.

## Validation against nanotec-pd4-sim

```bash
# Start one simulator per configured node (test setup uses node 1 and 3)
cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 1 --device-name PD4-E591L42-E-65-2 &
cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 3 --device-name PD4-E591L42-E-65-2 &

CAN_INTERFACE=vcan0 cargo test -p motor-controller
```

The integration tests cover startup, homing, profile position/velocity/torque,
cyclic synchronous torque streaming, RT trajectory generation, skew ESTOP
latching, single-drive control, and telemetry/statistics.
