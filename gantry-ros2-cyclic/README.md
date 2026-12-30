# gantry_ros2_cyclic

A small lifecycle ROS 2 node that embeds the Rust `motor-controller` driver.
The node is the full owner of the driver while active: it opens the CAN
interface, starts the RT/frontend threads, accepts cyclic commands, and stops
the engine before releasing the cross-process ownership lease.

## Interface

The node has one control mode per activation, selected by the `control_mode`
parameter:

| mode | command topic | units |
| --- | --- | --- |
| `position` | `~/command/position` (`std_msgs/Float64MultiArray`, x/y/z) | m |
| `velocity` | `~/command/velocity` | m/s |
| `effort` | `~/command/effort` | N·m |

Actual position, velocity and effort are published as `sensor_msgs/JointState`
on `joint_states` at 50 Hz. The state uses the `joint_names` parameter (three
names, default `x`, `y`, `z`). Feedback is not published when the latest cycle
is invalid.

Services while active:

- `~/idle` — de-energise the axes and re-arm a watchdog latch.
- `~/home` — queue homing.
- `~/reset_estop` — clear a latched emergency stop. It never resumes motion.

All three return when the request is queued by the controller. They are not
completion acknowledgements.

## Watchdog

Every cyclic command carries a deadline set to `watchdog_ms`. The RT thread,
not the ROS callback thread, checks the deadline. If commands stop arriving,
it commands Idle and latches the watchdog. New cyclic commands are refused
until an explicit Idle, Home or Setpoint clears the latch. A lost ROS process
still depends on the drive/CAN safety mechanism if the entire RT process dies.

## Ownership

The TUI and ROS node both acquire the same non-blocking lease in
`motor-controller::lifecycle` before starting an engine. Activation fails if
the other controller is active. Deactivation sends Idle, stops the RT thread,
and only then releases the lease. The same lease is released automatically on
process death.

## Build and run

Build the package with colcon from a workspace containing this repository and
the ROS 2 Jazzy dependencies. Cargo is a build-time dependency; CMake builds
the Rust static library and links it into the C++ node.

```bash
colcon build --packages-select gantry_ros2_cyclic
source install/setup.bash
ros2 launch gantry_ros2_cyclic gantry.launch.py
```

Configure and activate manually when needed:

```bash
ros2 lifecycle set /gantry configure
ros2 lifecycle set /gantry activate
ros2 topic pub -r 10 /gantry/command/position \
  std_msgs/msg/Float64MultiArray '{data: [0.01, 0.0, 0.0]}'
```

Stop streaming and the watchdog will trip after 500 ms. Call
`ros2 service call /gantry/idle std_srvs/srv/Trigger '{}'` before streaming
again.

## Simulation test setup

With vcan and the simulator running for nodes 1 and 3 (`test` profile):

```bash
ros2 run nanotec-pd4-sim --interface vcan0 --node-id 1
ros2 run nanotec-pd4-sim --interface vcan0 --node-id 3
```

The node was verified in position, velocity and effort modes against these
simulators, including watchdog trip/re-arm and refusal to activate while
another process held the lease.
