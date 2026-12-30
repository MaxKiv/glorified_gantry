use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use gantry_tui::app::{Action, App, Modal, TrajectoryForm};
use gantry_tui::model::{
    BusView, CommandRecord, CommandState, Lifecycle, LogEntry, NodeView, Profile, Request,
    Severity, TimingView, View,
};
use gantry_tui::supervisor::ControllerHandle;
use gantry_tui::ui;
use motor_controller::frontend::cmd::GantryCommand;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn node() -> NodeView {
    NodeView {
        node_id: 1,
        axis: "X".into(),
        role: "master".into(),
        device_name: "PD4-test".into(),
        nmt: "Operational".into(),
        cia402: "OperationEnabled".into(),
        mode: "ProfilePosition".into(),
        position_mm: 12.5,
        velocity_mm_s: 0.0,
        torque_nm: 0.2,
        error_mm: 0.01,
        feedback_valid: true,
        estop_latched: false,
    }
}

fn running_view(received: Option<Instant>) -> View {
    View {
        revision: 1,
        lifecycle: Lifecycle::Running,
        session_owned: true,
        generation: 1,
        profile: Some(Profile::Test),
        interface: "vcan0".into(),
        session_started: Some(Instant::now()),
        rt_state: Some(motor_controller::rt::engine::RtState::Cyclic),
        estop_latched: Some(false),
        nodes: vec![node()],
        cycle: Some(42),
        nodes_received: received,
        bus: Some(BusView {
            load_percent: 12.0,
            peak_load_percent: 17.0,
            tx_frames: 100,
            rx_frames: 200,
            can_errors: 0,
            feedback_timeouts: 0,
            cycle_overruns: 0,
            dropped_events: 0,
            bitrate_bps: 1_000_000,
        }),
        timing: Some(TimingView {
            cycle: 42,
            expected_ns: 1_000_000,
            actual_ns: 900_000,
            jitter_ns: 1000,
            execution_ns: 300_000,
            missed_periods: 0,
            overrun: false,
        }),
        command: None,
        events: vec![LogEntry {
            seq: 1,
            at: Instant::now(),
            severity: Severity::Info,
            text: "Controller session 1 running".into(),
        }],
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn sent(action: Option<Action>) -> Request {
    match action {
        Some(Action::Send(request)) => request,
        other => panic!("expected request, got {other:?}"),
    }
}

fn render(view: &View, app: &App, now: Instant) -> String {
    let backend = TestBackend::new(110, 32);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| ui::draw(frame, view, app, now))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn freshness_and_unresolved_commands_gate_motion() {
    let now = Instant::now();
    let fresh = running_view(Some(now));
    assert!(fresh.fresh(now));
    assert!(fresh.motion_allowed(now));

    let stale = running_view(Some(now - Duration::from_secs(1)));
    assert!(!stale.fresh(now));
    assert!(
        !stale.motion_allowed(now),
        "stale observations must lock motion"
    );
    assert!(
        stale.lifecycle == Lifecycle::Running,
        "stale retains lifecycle"
    );

    for state in [
        CommandState::Submitted,
        CommandState::Accepted,
        CommandState::OutcomeUnknown("lost reply".into()),
    ] {
        let mut view = running_view(Some(now));
        view.command = Some(CommandRecord {
            id: 1,
            label: "Home".into(),
            summary: "all".into(),
            command: GantryCommand::Home,
            state,
            at: now,
        });
        assert!(
            !view.motion_allowed(now),
            "unresolved request must block motion"
        );
    }

    let mut view = running_view(Some(now));
    view.command = Some(CommandRecord {
        id: 1,
        label: "Home".into(),
        summary: "all".into(),
        command: GantryCommand::Home,
        state: CommandState::Completed,
        at: now,
    });
    assert!(view.motion_allowed(now));
}

#[test]
fn reset_is_only_offered_for_live_latched_estop() {
    let now = Instant::now();
    let mut view = running_view(Some(now));
    assert!(!view.reset_allowed(now));
    view.estop_latched = Some(true);
    assert!(view.reset_allowed(now));
    let mut stale = view.clone();
    stale.nodes_received = Some(now - Duration::from_secs(2));
    assert!(!stale.reset_allowed(now));

    let mut app = App::new(false);
    assert!(
        app.handle_key(key(KeyCode::Char('r')), &view, now)
            .is_none()
    );
    assert!(matches!(app.modal, Modal::Confirm(_)));
    let request = sent(app.handle_key(key(KeyCode::Enter), &view, now));
    assert!(matches!(
        request,
        Request::Command {
            command: GantryCommand::ResetEstop,
            ..
        }
    ));
}

#[test]
fn motion_requires_confirmation_and_current_observations() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    assert!(
        app.handle_key(key(KeyCode::Char('h')), &view, now)
            .is_none()
    );
    assert!(
        matches!(app.modal, Modal::Confirm(_)),
        "home opens a confirmation first"
    );
    let request = sent(app.handle_key(key(KeyCode::Enter), &view, now));
    match request {
        Request::Command { command, label, .. } => {
            assert_eq!(command, GantryCommand::Home);
            assert_eq!(label, "Home");
        }
        other => panic!("unexpected {other:?}"),
    }

    let mut app = App::new(false);
    let stale = running_view(Some(now - Duration::from_secs(1)));
    assert!(
        app.handle_key(key(KeyCode::Char('h')), &stale, now)
            .is_none()
    );
    assert!(matches!(app.modal, Modal::None));
    let notice = app.notice.expect("motion rejection is shown");
    assert!(notice.text.contains("stale"));
}

#[test]
fn idle_is_allowed_when_the_view_is_stale_but_not_while_pending() {
    let now = Instant::now();
    let stale = running_view(Some(now - Duration::from_secs(1)));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('i')), &stale, now);
    assert!(matches!(app.modal, Modal::Confirm(_)));
    let request = sent(app.handle_key(key(KeyCode::Enter), &stale, now));
    assert!(matches!(
        request,
        Request::Command {
            command: GantryCommand::Idle,
            ..
        }
    ));

    let mut pending = running_view(Some(now));
    pending.command = Some(CommandRecord {
        id: 7,
        label: "Trajectory".into(),
        summary: "running".into(),
        command: GantryCommand::Home,
        state: CommandState::Submitted,
        at: now,
    });
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('i')), &pending, now);
    assert!(matches!(app.modal, Modal::None));
    assert!(app.notice.unwrap().text.contains("unresolved"));
}

#[test]
fn cancelled_confirmation_sends_nothing() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('h')), &view, now);
    assert!(app.handle_key(key(KeyCode::Esc), &view, now).is_none());
    assert!(matches!(app.modal, Modal::None));
}

#[test]
fn trajectory_form_validates_inputs_and_builds_a_bounded_command() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('t')), &view, now);
    let Modal::Trajectory(form) = &mut app.modal else {
        panic!("trajectory form should be open");
    };
    form.target_mm = "25".into();
    form.velocity_mm_s = "40".into();
    form.acceleration_mm_s2 = "800".into();
    let built = form.build().unwrap();
    assert_eq!(built.label, "Trajectory X");
    assert!(built.summary.contains("25 mm"));
    let GantryCommand::Trajectory(trajectory) = built.command else {
        panic!("wrong command");
    };
    assert!(trajectory.x.is_some() && trajectory.y.is_none() && trajectory.z.is_none());

    let invalid = TrajectoryForm {
        axis: 0,
        field: 0,
        target_mm: "10".into(),
        velocity_mm_s: "0".into(),
        acceleration_mm_s2: "500".into(),
    };
    assert!(invalid.build().unwrap_err().contains("greater than zero"));

    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('t')), &view, now);
    if let Modal::Trajectory(form) = &mut app.modal {
        form.velocity_mm_s = "0".into();
    }
    assert!(app.handle_key(key(KeyCode::Enter), &view, now).is_none());
    assert!(
        matches!(app.modal, Modal::Trajectory(_)),
        "invalid form stays open"
    );
    assert!(app.notice.unwrap().text.contains("greater than zero"));
}

#[test]
fn rendering_distinguishes_current_stale_and_latched_state() {
    let now = Instant::now();
    let mut view = running_view(Some(now));
    let mut app = App::new(false);
    let text = render(&view, &app, now);
    assert!(text.contains("OBSERVATIONS CURRENT"));
    assert!(text.contains("VALID"));
    assert!(text.contains("Configured CANopen nodes (1)"));
    assert!(text.contains("Controller session 1 running"));

    view.nodes_received = Some(now - Duration::from_secs(1));
    view.estop_latched = Some(true);
    let text = render(&view, &app, now);
    assert!(text.contains("OBSERVATIONS STALE"));
    assert!(text.contains("not live"));
    assert!(text.contains("ESTOP LATCHED"));

    app.handle_key(key(KeyCode::Char('h')), &view, now);
    assert!(matches!(app.modal, Modal::None));
    assert!(app.notice.as_ref().unwrap().text.contains("stale"));
    let text = render(&view, &app, now);
    assert!(
        text.contains("not live"),
        "notice explains why motion is unavailable"
    );
}

#[test]
fn rendering_a_confirmation_never_optimistically_changes_node_state() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('h')), &view, now);
    let before = render(&view, &app, now);
    assert!(before.contains("nothing has been sent yet"));
    app.handle_key(key(KeyCode::Enter), &view, now);
    let after = render(&view, &app, now);
    assert!(
        after.contains("OperationEnabled"),
        "node state still comes from the snapshot"
    );
    assert!(after.contains("No command sent in this session."));
}

#[test]
fn invalid_interface_fails_without_owning_a_session_and_can_be_retried() {
    let controller = ControllerHandle::spawn();
    assert!(controller.send(Request::Start {
        interface: "gantry-no-such-interface".into(),
        profile: Profile::Test,
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    let view = loop {
        let view = controller.view();
        if matches!(view.lifecycle, Lifecycle::Failed(_)) {
            break view;
        }
        assert!(
            Instant::now() < deadline,
            "startup failure was not reported"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let Lifecycle::Failed(reason) = &view.lifecycle else {
        unreachable!()
    };
    assert!(reason.contains("CAN interface gantry-no-such-interface"));
    assert!(!view.session_owned);
    assert!(view.can_start());
    assert!(!view.motion_allowed(Instant::now()));
    controller.shutdown();
}

#[test]
fn shutdown_without_a_session_joins_promptly() {
    let controller = ControllerHandle::spawn();
    assert!(controller.send(Request::Quit));
    controller.shutdown();
}

#[test]
fn vcan_session_starts_and_shutdown_is_confirmed_by_joining_the_engine() {
    if !std::path::Path::new("/sys/class/net/vcan0").exists() {
        eprintln!("skipping: vcan0 is not present");
        return;
    }
    let controller = ControllerHandle::spawn();
    assert!(controller.send(Request::Start {
        interface: "vcan0".into(),
        profile: Profile::Test,
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let view = controller.view();
        match &view.lifecycle {
            Lifecycle::Running if view.session_owned => break,
            Lifecycle::Failed(reason) => panic!("vcan0 start failed: {reason}"),
            _ => {}
        }
        assert!(Instant::now() < deadline, "session did not start");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(controller.send(Request::Stop));
    let deadline = Instant::now() + Duration::from_secs(4);
    let view = loop {
        let view = controller.view();
        if view.lifecycle == Lifecycle::Stopped {
            break view;
        }
        assert!(
            Instant::now() < deadline,
            "shutdown was not confirmed: {:?}",
            view.lifecycle
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(!view.session_owned);
    assert_eq!(view.rt_state, None);
    assert!(
        view.events
            .iter()
            .any(|event| event.text.contains("RT thread joined")),
        "stop only completes after the RT thread has joined"
    );
    controller.shutdown();
}

#[test]
#[ignore = "requires vcan0 and two nanotec-pd4-sim processes"]
fn simulator_observations_populate_node_view() {
    let controller = ControllerHandle::spawn();
    assert!(controller.send(Request::Start {
        interface: "vcan0".into(),
        profile: Profile::Test,
    }));
    let deadline = Instant::now() + Duration::from_secs(8);
    let view = loop {
        let view = controller.view();
        if view.nodes.len() == 2 && view.nodes.iter().all(|node| node.feedback_valid) {
            break view;
        }
        assert!(
            Instant::now() < deadline,
            "no valid node snapshot; lifecycle {:?}, nodes {:?}",
            view.lifecycle,
            view.nodes
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    eprintln!("observed nodes: {:#?}", view.nodes);
    assert_eq!(view.nodes[0].node_id, 1);
    assert_eq!(view.nodes[1].node_id, 3);
    assert!(view.nodes_received.is_some());
    assert!(view.fresh(Instant::now()));

    assert!(controller.send(Request::Command {
        id: 1,
        label: "Idle".into(),
        summary: "de-energise all axes".into(),
        command: GantryCommand::Idle,
    }));
    let deadline = Instant::now() + Duration::from_secs(8);
    let view = loop {
        let view = controller.view();
        if let Some(command) = &view.command
            && command.state == CommandState::Completed
        {
            break view;
        }
        assert!(
            Instant::now() < deadline,
            "Idle completion was not observed; command {:?}",
            view.command
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        view.events
            .iter()
            .any(|event| event.text.contains("accepted by RT")),
        "the RT acceptance outcome must be observed for the tagged request"
    );
    assert!(
        view.events
            .iter()
            .any(|event| event.text.contains("completed (RT outcome)")),
        "completion must be attributed to the RT outcome protocol"
    );

    assert!(controller.send(Request::Stop));
    let deadline = Instant::now() + Duration::from_secs(4);
    while controller.view().lifecycle != Lifecycle::Stopped {
        assert!(Instant::now() < deadline, "stop not confirmed");
        std::thread::sleep(Duration::from_millis(10));
    }
    controller.shutdown();
}

#[test]
fn preselected_start_uses_the_supplied_interface_and_profile() {
    let app = App::new(true).with_start(Some("can0".into()), Some(Profile::Demo));
    let Modal::Confirm(confirm) = &app.modal else {
        panic!("auto-start must still ask for confirmation");
    };
    let body = confirm.body.join(" ");
    assert!(body.contains("can0"));
    assert!(body.contains("demo"), "profile label should be shown");
    assert!(body.contains("machine is clear"));
}

#[test]
fn narrow_terminal_keeps_node_identity_and_validity_visible() {
    let now = Instant::now();
    let mut view = running_view(Some(now));
    view.nodes[0].feedback_valid = false;
    let app = App::new(false);
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| ui::draw(frame, &view, &app, now))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("1 X/M"));
    assert!(text.contains("INVALID"));
    assert!(text.contains("OBSERVATIONS CURRENT"));
}

#[test]
fn profile_position_form_uses_physical_units_and_profile_scaling() {
    use gantry_tui::app::ProfileForm;
    use motor_controller::oms::setpoint::Setpoint;

    let form = ProfileForm {
        profile: Profile::Test,
        axis: 0,
        field: 0,
        target_mm: "10".into(),
        velocity_mm_s: "50".into(),
    };
    let pending = form.build().unwrap();
    assert_eq!(pending.label, "ProfilePosition X");
    assert!(pending.summary.contains("absolute target 10 mm"));
    let GantryCommand::Setpoint(setpoint) = pending.command else {
        panic!("expected a profile setpoint");
    };
    assert!(setpoint.y.is_none() && setpoint.z.is_none());
    let Some(Setpoint::ProfilePosition(position)) = setpoint.x else {
        panic!("expected profile position on X");
    };
    // TEST_AXIS_SCALING has 10 ticks/mm and 10_000 ticks/s per m/s.
    assert_eq!(position.target, 100);
    assert_eq!(position.profile_velocity, 500);

    let unconfigured_y = ProfileForm {
        profile: Profile::Test,
        axis: 1,
        field: 0,
        target_mm: "10".into(),
        velocity_mm_s: "50".into(),
    };
    assert!(
        unconfigured_y
            .build()
            .unwrap_err()
            .contains("axis Y is not configured")
    );
}

#[test]
fn profile_position_requires_confirmation_and_revalidates_on_enter() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('m')), &view, now);
    assert!(matches!(app.modal, Modal::Profile(_)));
    assert!(app.handle_key(key(KeyCode::Enter), &view, now).is_none());
    assert!(matches!(app.modal, Modal::Confirm(_)));
    let request = sent(app.handle_key(key(KeyCode::Enter), &view, now));
    assert!(matches!(
        request,
        Request::Command {
            command: GantryCommand::Setpoint(_),
            ..
        }
    ));
}

#[test]
fn accepted_command_blocks_motion_and_unknown_outcome_can_be_explicitly_acknowledged() {
    use gantry_tui::model::CommandRecord;

    let now = Instant::now();
    let mut view = running_view(Some(now));
    view.command = Some(CommandRecord {
        id: 42,
        label: "Home".into(),
        summary: "all".into(),
        command: GantryCommand::Home,
        state: CommandState::Accepted,
        at: now,
    });
    assert!(!view.motion_allowed(now));
    assert!(!view.recovery_allowed(now));

    view.command.as_mut().unwrap().state =
        CommandState::OutcomeUnknown("RT event ring overflowed".into());
    assert!(view.recovery_allowed(now));
    assert!(!view.motion_allowed(now));

    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('a')), &view, now);
    assert!(matches!(app.modal, Modal::Confirm(_)));
    let request = sent(app.handle_key(key(KeyCode::Enter), &view, now));
    assert!(matches!(request, Request::RecoverUnknown { id: 42 }));

    let mut stale = view.clone();
    stale.nodes_received = Some(now - Duration::from_secs(2));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('a')), &stale, now);
    assert!(matches!(app.modal, Modal::None));
    assert!(app.notice.unwrap().text.contains("current observations"));
}

fn wait_for_terminal_command(controller: &ControllerHandle, id: u64, timeout: Duration) -> View {
    let deadline = Instant::now() + timeout;
    loop {
        let view = controller.view();
        if let Some(command) = &view.command
            && command.id == id
            && !command.state.is_pending()
        {
            return (*view).clone();
        }
        assert!(
            Instant::now() < deadline,
            "command #{id} did not reach a terminal state: {:?}",
            view.command
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "requires vcan0 and two nanotec-pd4-sim processes"]
fn single_axis_profile_targets_complete_before_and_after_a_trajectory() {
    use motor_controller::axis::Axis;
    use motor_controller::consts::cfg::TEST_GANTRY_CFG;
    use motor_controller::operator;
    use motor_controller::trajectory::{AxisTrajectory, GantryTrajectory};
    use uom::si::acceleration::meter_per_second_squared;
    use uom::si::f64::{Acceleration, Length, Velocity};
    use uom::si::length::millimeter;
    use uom::si::velocity::meter_per_second;

    let controller = ControllerHandle::spawn();
    assert!(controller.send(Request::Start {
        interface: "vcan0".into(),
        profile: Profile::Test,
    }));
    let deadline = Instant::now() + Duration::from_secs(8);
    while {
        let view = controller.view();
        !(view.nodes.len() == 2 && view.nodes.iter().all(|node| node.feedback_valid))
    } {
        assert!(
            Instant::now() < deadline,
            "node observations did not arrive"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let profile = |target_mm: f64| {
        operator::profile_position(
            &TEST_GANTRY_CFG,
            Axis::X,
            Length::new::<millimeter>(target_mm),
            Velocity::new::<meter_per_second>(0.02),
        )
        .unwrap()
    };
    let trajectory = |target_mm: f64| {
        GantryCommand::Trajectory(GantryTrajectory {
            x: Some(AxisTrajectory::CyclicPosition {
                target: Length::new::<millimeter>(target_mm),
                max_velocity: Velocity::new::<meter_per_second>(0.02),
                max_acceleration: Acceleration::new::<meter_per_second_squared>(0.2),
            }),
            y: None,
            z: None,
        })
    };

    let sequence = [
        ("ProfilePosition X #1", profile(5.0)),
        ("Trajectory X #2", trajectory(8.0)),
        ("ProfilePosition X #3", profile(2.0)),
        ("Trajectory X #4", trajectory(0.0)),
    ];
    for (index, (label, command)) in sequence.into_iter().enumerate() {
        let id = index as u64 + 1;
        assert!(controller.send(Request::Command {
            id,
            label: label.into(),
            summary: label.into(),
            command,
        }));
        let view = wait_for_terminal_command(&controller, id, Duration::from_secs(15));
        assert_eq!(
            view.command.as_ref().unwrap().state,
            CommandState::Completed,
            "{label} should complete even though the other axis was not part of the command"
        );
    }

    assert!(controller.send(Request::Stop));
    let deadline = Instant::now() + Duration::from_secs(4);
    while controller.view().lifecycle != Lifecycle::Stopped {
        assert!(Instant::now() < deadline, "stop not confirmed");
        std::thread::sleep(Duration::from_millis(10));
    }
    controller.shutdown();
}

#[test]
fn start_dialog_defaults_to_vcan0_and_switches_interfaces_with_vim_keys() {
    let now = Instant::now();
    let view = View::default();
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('s')), &view, now);
    let Modal::Start(form) = &app.modal else {
        panic!("start dialog should be open");
    };
    assert_eq!(form.interface, "vcan0");
    assert!(form.focus_interface);

    app.handle_key(key(KeyCode::Char('l')), &view, now);
    let Modal::Start(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.interface, "can0");
    app.handle_key(key(KeyCode::Char('h')), &view, now);
    let Modal::Start(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.interface, "vcan0");

    app.handle_key(key(KeyCode::Char('j')), &view, now);
    let Modal::Start(form) = &app.modal else {
        panic!()
    };
    assert!(!form.focus_interface);
    app.handle_key(key(KeyCode::Char('l')), &view, now);
    let Modal::Start(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.profile, Profile::Demo);
    app.handle_key(key(KeyCode::Char('k')), &view, now);
    let Modal::Start(form) = &app.modal else {
        panic!()
    };
    assert!(form.focus_interface);

    app.handle_key(key(KeyCode::Enter), &view, now);
    let Modal::Confirm(confirm) = &app.modal else {
        panic!("start asks for confirmation");
    };
    let body = confirm.body.join(" ");
    assert!(body.contains("vcan0") && body.contains("demo"));

    // Vim y confirms, n cancels without sending anything.
    let request = sent(app.handle_key(key(KeyCode::Char('y')), &view, now));
    assert!(
        matches!(request, Request::Start { interface, profile: Profile::Demo } if interface == "vcan0")
    );
    app.handle_key(key(KeyCode::Char('s')), &view, now);
    app.handle_key(key(KeyCode::Enter), &view, now);
    assert!(
        app.handle_key(key(KeyCode::Char('n')), &view, now)
            .is_none()
    );
    assert!(matches!(app.modal, Modal::None));
}

#[test]
fn tab_and_shift_tab_switch_to_history_graphs_with_bus_and_motor_series() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    app.observe(&view);
    assert_eq!(app.history.len(), 1);
    assert_eq!(app.tab, gantry_tui::model::Tab::Overview);

    app.handle_key(key(KeyCode::Tab), &view, now);
    assert_eq!(app.tab, gantry_tui::model::Tab::Graph);
    let text = render(&view, &app, now);
    assert!(text.contains("History graphs") || text.contains("Graphs"));
    assert!(text.contains("Bus load %"));
    assert!(text.contains("Bus fault counters"));
    assert!(text.contains("Node position (mm) over time"));
    assert!(text.contains("Node tracking error (mm) over time"));

    app.handle_key(key(KeyCode::BackTab), &view, now);
    assert_eq!(app.tab, gantry_tui::model::Tab::Overview);

    let mut next_session = view.clone();
    next_session.generation = 2;
    next_session.revision += 1;
    app.observe(&next_session);
    assert_eq!(
        app.history.len(),
        1,
        "new session clears old history and starts with only its first sample"
    );
}

#[test]
fn jitter_is_not_rendered_as_an_overrun_unless_a_period_was_missed() {
    let now = Instant::now();
    let mut view = running_view(Some(now));
    view.timing.as_mut().unwrap().actual_ns = 5_100_000;
    view.timing.as_mut().unwrap().expected_ns = 5_000_000;
    view.timing.as_mut().unwrap().jitter_ns = 100_000;
    view.timing.as_mut().unwrap().missed_periods = 0;
    view.timing.as_mut().unwrap().overrun = false;
    let app = App::new(false);
    let text = render(&view, &app, now);
    assert!(text.contains("missed periods 0"));
    assert!(!text.contains("OVERRUN"));

    view.timing.as_mut().unwrap().missed_periods = 1;
    view.timing.as_mut().unwrap().overrun = true;
    let text = render(&view, &app, now);
    assert!(text.contains("OVERRUN"));
}

#[test]
fn trajectory_menu_accepts_vim_navigation_keys() {
    let now = Instant::now();
    let view = running_view(Some(now));
    let mut app = App::new(false);
    app.handle_key(key(KeyCode::Char('t')), &view, now);
    let Modal::Trajectory(form) = &app.modal else {
        panic!("trajectory form should be open");
    };
    assert_eq!((form.field, form.axis), (0, 0));

    app.handle_key(key(KeyCode::Char('l')), &view, now);
    let Modal::Trajectory(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.axis, 1);
    app.handle_key(key(KeyCode::Char('h')), &view, now);
    let Modal::Trajectory(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.axis, 0);

    app.handle_key(key(KeyCode::Char('j')), &view, now);
    let Modal::Trajectory(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.field, 1);
    app.handle_key(key(KeyCode::Char('k')), &view, now);
    let Modal::Trajectory(form) = &app.modal else {
        panic!()
    };
    assert_eq!(form.field, 0);
    app.handle_key(key(KeyCode::Char('q')), &view, now);
    assert!(matches!(app.modal, Modal::None));
}
