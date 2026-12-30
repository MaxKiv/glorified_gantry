# gantry-tui

Operator TUI for `motor-controller`, built with ratatui. It manages the RT
engine and frontend task lifecycle, shows configured CANopen nodes and bus
diagnostics, and sends operator-selected `GantryCommand`s.

The TUI is an operator interface, **not a safety device**. Physical emergency
stops and machine guarding remain the protection against hazardous motion.

## Running

```bash
# Start with no controller; press s to choose interface/profile
cargo run -p gantry-tui

# Preselect the start dialog (Enter still confirms starting the drives)
cargo run -p gantry-tui -- --interface vcan0 --profile test --start

# Against the PD4 simulator
cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 1 --device-name PD4-E591L42-E-65-2 &
cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 3 --device-name PD4-E591L42-E-65-2 &
cargo run -p gantry-tui -- --interface vcan0 --profile test --start
```

`--profile test` uses the test gantry (nodes 1 and 3); `--profile demo` uses
the demo gantry. The start dialog switches between `vcan0` and `can0` and
defaults to `vcan0`. `--interface` likewise accepts only those two values.
`CAN_INTERFACE=can0` can change the dialog's initial selection.

## Keys

| Key | Action |
| --- | --- |
| `s` | Configure and start a stopped/failed session |
| `x` | Orderly stop; waits for the RT thread to exit |
| `h` | Home all axes (confirmation required) |
| `m` | Absolute Profile Position target on one axis (confirmation required) |
| `t` | Bounded RT trajectory on one axis (confirmation required) |
| `a` | Acknowledge an unknown command outcome after physical inspection |
| `i` | De-energise all drives with `GantryCommand::Idle`; not an E-stop |
| `r` | Reset a latched ESTOP when observations are current |
| `p` | Pause/resume activity log; PgUp/PgDn scroll, End resumes |
| `?` | Help |
| `Tab` / `Shift+Tab` | Switch between Overview and Graphs |
| `q` | Stop if needed and quit |

Menus also support vim-style navigation: `j`/`k` move between fields,
`h`/`l` change the selected value or axis, and `y`/`n` confirm/cancel a
confirmation. Enter and Esc continue to work.

`GantryCommand::Shutdown` is handled by the lifecycle controls rather than the
motion palette. Cyclic setpoint streaming, raw controlwords, SDOs and CAN frames
are deliberately not exposed.

## Behaviour

- The controller supervisor runs on its own thread and exclusively owns the
  engine thread, frontend task set, event receivers and command sender. The UI
  only submits requests and samples an immutable view.
- Start failure is reported with its cause and does not leave a session
  claiming ownership. A new session can be started after failure.
- Stopping is only complete after the RT thread has been joined and frontend
  tasks cancelled. A stop that does not complete within three seconds is shown
  as an unconfirmed failure, not as stopped; a new session cannot start while
  the old engine thread is unjoined.
- Node snapshots include NMT state, CiA 402 state, mode, measurements and
  whether feedback was valid in the producing RT cycle. The display separately
  marks the whole observation as stale when no new snapshot has arrived for
  750 ms.
- Motion and reset are disabled when observations are stale, ESTOP is latched
  (for motion) or an earlier request is unresolved. `Idle` remains available
  because it does not depend on displayed measurements.
- Only one operator command is in flight. Every request carries an id through
  the frontend bridge and RT command queue. The RT engine reports _accepted_,
  _completed_, _rejected_ (for example because ESTOP is latched), _failed_
  before execution, or _superseded_ by a later request/shutdown against that
  exact id. _Submitted_ only means the frontend queue accepted the request;
  completion includes both the tagged outcome and the legacy drive-feedback
  completion event as a fallback if the outcome was lost from the event ring.
- There is no automatic retry. An error, stop or observation loss while
  waiting produces an _outcome unknown_ result, which locks motion. Once fresh
  observations are available, `a` offers an explicit acknowledgement: it
  unlocks motion without claiming the old command succeeded or failed, so the
  confirmation requires physical inspection. Sending `Idle` afterwards is
  suggested before another motion request. A late RT outcome can still resolve
  an unknown request before it is acknowledged.
- Profile Position inputs are physical millimetres and millimetres/second and
  are validated and scaled by `motor_controller::operator` for the selected
  profile and axis. The command is an absolute target with a persistent drive
  target, unlike the bounded RT trajectory. Unconfigured axes are rejected.
- The activity log and charts are display-rate samples, not a complete RT
  trace. The Graphs tab plots retained samples of bus load, cumulative bus
  fault counters, per-node positions and tracking errors; history is cleared
  for each new session. The graphs are not cycle-accurate recordings.
- Cycle overruns count whole SYNC periods missed by the kernel timer
  (coalesced timerfd expirations). Positive start-to-start jitter alone is
  shown as jitter, not as an overrun: with an absolute periodic timer a
  slightly late wake-up does not move the next deadline. The cumulative
  missed-period count is shown in the bus counters.
- Single-axis Profile Position, cyclic setpoint and trajectory commands only
  wait for completion on the axes they actually address. An untouched axis
  with a different or de-energised setpoint no longer keeps the command
  pending forever, so a new position target can be entered after a move or
  trajectory.
- Terminal state is restored on normal exit, errors and panics. Tracing does
  not write to the terminal.

## Structure

- `src/supervisor.rs` — session ownership, lifecycle, command policy, observation
  folding and freshness. Does not depend on ratatui.
- `src/model.rs` — plain view and request types.
- `src/app.rs` — keyboard/modal state and command construction; no terminal I/O.
- `src/ui.rs` — ratatui rendering only.
- `src/terminal.rs` — alternate-screen/raw-mode guard.

The test suite uses `TestBackend` for rendering, direct key input for safety
gates, and the real supervisor for lifecycle tests. A simulator-backed test is
ignored by default:

```bash
cargo test -p gantry-tui
# With vcan0 and both PD4 simulators running:
cargo test -p gantry-tui --test app simulator_observations -- --ignored --nocapture
```
