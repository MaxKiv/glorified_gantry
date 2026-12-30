# nanotec-pd4-sim

A CANopen / CiA 402 simulator for the **Nanotec PD4-C6018L4204-E-08** stepper
controller, written in Rust for x86_64 Linux and SocketCAN virtual interfaces
(`vcan`). It implements the CANopen slave side of the drive so the rest of this
repository (or any CANopen master/tool) can talk to it on a virtual CAN bus.

## Features

- **NMT slave**: boot-up frame, Start / Stop / Pre-Operational / Reset Node /
  Reset Communication, broadcast node-ID `0`, node guarding via RTR, and
  producer heartbeat (`0x1017`, in ms).
- **SDO server**: expedited and segmented transfers, 1/2/4-byte objects,
  segmented device name upload, standard abort codes, and access/state checks.
- **PDO configuration**: all 8 RPDO/TPDO communication and mapping objects
  (`0x1400`–`0x1407`, `0x1600`–`0x1607`, `0x1800`–`0x1807`,
  `0x1A00`–`0x1A07`), PDO valid bit, mapping validation (including the
  8-byte limit), SYNC / event-driven / RTR-only transmission modes, event
  timers, inhibit times, and asynchronous/synchronous RPDOs.
- **PD4 preset PDO mapping** from the Nanotec manual:
  - RPDO1 `0x201`: `6040:00` controlword, `6060:00` mode of operation
  - RPDO2 `0x301`: `607A:00` target position, `6081:00` profile velocity
  - RPDO3 `0x401`: `6042:00` target velocity
  - RPDO4 `0x501`: `60FE:01` digital outputs
  - TPDO1 `0x181`: `6041:00` statusword, `6061:00` mode display
  - TPDO2 `0x281`: `6064:00` position actual value
  - TPDO3 `0x381`: `6044:00` velocity actual value
  - TPDO4 `0x481`: `60FD:00` digital inputs
- **CiA 402 state machine**: Not Ready / Switch On Disabled / Ready / Switched
  On / Operation Enabled / Quick Stop Active / Fault / Fault Reset and the
  standard controlword/statusword bit layout.
- **Operating modes**:
  - Profile Position (handshake bits 4/12, absolute, relative, target reached)
  - Profile Velocity (`60FF` / `6042`, halt)
  - Profile Torque (`6071` / `6072` / `6073`, limit exceeded)
  - Homing (`6098`, simulated completion, status bits 10/12/13)
  - Cyclic Synchronous Position / Velocity / Torque (8/9/10)
- **PD4 object dictionary subset**: identity/device name, CiA 402 drive
  parameters, homing/limit-switch/IO parameters, heartbeat, and diagnostic
  objects used by the repository (`0x1000` = `0x00040192`, product code
  `0x000000BB`, vendor `0x0000026C`, software version `FIR-v2213-B1029645`).

## Build and run

```bash
# create vcan0 once (needs root/capability)
sudo modprobe vcan
sudo ip link add dev vcan0 type vcan
sudo ip link set dev vcan0 up

cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 1
```

With `--trace`, received and transmitted CAN frames are logged:

```text
TX 701 [1] 00
RX 601 [8] 40 00 10 00 00 00 00 00
TX 581 [8] 43 00 10 00 92 01 04 00
```

### Options

```
-i, --interface <IFACE>     SocketCAN interface (default: vcan0)
-n, --node-id <1..127>      CANopen node ID (default: 1)
    --device-name <NAME>    Device name in 0x1008 (default: PD4-C6018L4204-E-08)
    --homing-ms <MS>        Simulated homing duration (default: 25)
    --velocity-scale <N>    Encoder counts/s per velocity unit (default: 60)
    --no-state-notifications
                            Do not send 0x700+node after NMT transitions
    --trace                 Log RX/TX frames
-h, --help
-V, --version
```

The simulator sends the boot-up frame (`0x700+node` with `0x00`) on startup.
Because some masters in this workspace wait for an NMT monitor frame as an
acknowledgement of a state-change command, it also sends a `0x700+node` state
frame after each NMT transition by default. Use `--no-state-notifications` to
match a strictly heartbeat/boot-up-only device.

### Running integration tests against the simulator

The workspace integration tests accept the CAN interface through the
`CAN_INTERFACE` environment variable (`CAN_IFACE` is also accepted) and default
to `can0` when it is not set. The `gantry-cia402` / `gantry-axis` tests expect
node ID `1` and device name `PD4-E591L42-E-65-2`, so start the simulator with
that device name when using `vcan0`:

```bash
# terminal 1: create vcan0 once (needs root/capability)
just setup-vcan

# terminal 1: run the simulator on vcan0
cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 1 \
    --device-name PD4-E591L42-E-65-2
```

Then run a driver integration test in another terminal:

```bash
# Run the profile-position test against the simulator on vcan0
CAN_INTERFACE=vcan0 cargo test -p gantry-cia402 --test pos -- --nocapture

# Other examples
CAN_INTERFACE=vcan0 cargo test -p gantry-cia402 --test cia
CAN_INTERFACE=vcan0 cargo test -p gantry-cia402 --test home
CAN_INTERFACE=vcan0 cargo test -p gantry-cia402 --test torque
```

`scripts/can-test` wraps `cargo test` and accepts an explicit `--interface`
flag, passing the selected interface via `CAN_INTERFACE`:

```bash
scripts/can-test --interface vcan0 -p gantry-cia402 --test pos -- --nocapture
scripts/can-test -i can0 -p gantry-axis --test pos
```

Rust's built-in test harness rejects unknown command-line options, so use
`CAN_INTERFACE=...` or the `scripts/can-test` wrapper rather than passing
`--interface` directly to a test binary.

Note: when the master configures a bitrate, the workspace CANopen layer may
briefly bring the interface down/up. The simulator tolerates that and keeps
running on the same interface.

## Protocol examples with can-utils

```bash
# read device type 0x1000:00 (C6018 -> 00 04 01 92 little-endian = 0x00040192)
cansend vcan0 601#4000100000000000
# expect: 581#4300100092010400

# read device name 0x1008:00 (segmented, 19 bytes)
cansend vcan0 601#4008100000000000
# expect: 581#4108100013000000, then segment requests 601#6000000000000000
# and 581#0010442d43363031384c343230342d452d3038...
```

## Tests

```bash
cargo test -p nanotec-pd4-sim
```

Workspace integration tests can be pointed at either `can0` or `vcan0` with
`CAN_INTERFACE=<iface>` (or `scripts/can-test --interface <iface> ...`). See
[Running integration tests against the simulator](#running-integration-tests-against-the-simulator).

The protocol test-suite runs entirely in memory and covers NMT/heartbeat/node
guarding, SDO expedited/segmented transfers and abort codes, PDO mapping
validation and remapping, RPDO/TPDO exchange, CiA 402 transitions, profile
position handshake/motion, homing, torque limits, CYCLIC modes and NMT resets.

## Limitations

- The motion model is intentionally kinematic/simple (no closed-loop current
  or encoder simulation and no following-error dynamics).
- Homing completes after `--homing-ms` without requiring physical limit/index
  switch edges; `0x60FD` digital inputs stay at `0`.
- LSS, block SDO transfers, and automatic EMCY generation for internal faults
  are not implemented. The object-dictionary entries and SDO abort responses
  that are implemented follow the standard codes and the PD4 manual.
- SDO writes accept up to 4 data bytes for expedited objects and truncate or
  zero-extend to the object's type width. This keeps compatibility with older
  workspace parametrisation tables that wrote e.g. 4 bytes to the 16-bit
  producer-heartbeat object.
