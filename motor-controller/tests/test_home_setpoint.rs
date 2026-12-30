use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use motor_controller::{
    consts::cfg::{DEMO_GANTRY_CFG, TEST_GANTRY_CFG},
    frontend::{
        CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, cmd::GantryCommand, event::GantryEvent,
    },
    gantry::{cfg::GantryCfg, setpoint::GantrySetpoint},
    oms::{
        OperationMode,
        home::HomeFlagsSW,
        position::{PositionFlagsCW, PositionFlagsSW, PositionSetpoint},
        setpoint::Setpoint,
    },
    rt::{
        cmd::channel::CmdChannel, engine::RtEngine, event::event_channel, feedback::CycleFeedback,
    },
    sw::StatusWord,
};
use tokio::sync::broadcast;
use tracing::{info, warn};
use uom::si::{f64::Length, length::millimeter};

pub mod common;

use crate::common::setup_tracing_subscriber;

const EVENT_TIMEOUT: Duration = Duration::from_secs(15);

fn selected_setup() -> (&'static str, GantryCfg) {
    let setup = std::env::var("MOTOR_CONTROLLER_SETUP").unwrap_or_else(|_| "test".to_owned());
    match setup.trim().to_ascii_lowercase().as_str() {
        "" | "test" => ("test", TEST_GANTRY_CFG.clone()),
        "demo" => ("demo", DEMO_GANTRY_CFG.clone()),
        other => panic!("unknown MOTOR_CONTROLLER_SETUP '{other}', expected 'test' or 'demo'"),
    }
}

async fn wait_for_event<F>(
    events: &mut broadcast::Receiver<GantryEvent>,
    stage: &str,
    mut predicate: F,
) -> Result<()>
where
    F: FnMut(&GantryEvent) -> bool,
{
    let fut = async {
        loop {
            match events.recv().await {
                Ok(event) => {
                    info!("async event ({stage}): {event:?}");
                    if predicate(&event) {
                        return Ok(());
                    }
                }
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    warn!("event receiver lagged, dropped {dropped} events");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    bail!("event channel closed while waiting for {stage}")
                }
            }
        }
    };

    tokio::time::timeout(EVENT_TIMEOUT, fut)
        .await
        .with_context(|| format!("timed out waiting for {stage}"))??;
    Ok(())
}

async fn wait_for_command<F>(
    events: &mut broadcast::Receiver<GantryEvent>,
    stage: &str,
    mut on_feedback: F,
    expected: &GantryCommand,
) -> Result<()>
where
    F: FnMut(&CycleFeedback),
{
    wait_for_event(events, stage, |event| {
        if let GantryEvent::Feedback(feedback) = event {
            on_feedback(feedback);
        }
        matches!(event, GantryEvent::CommandCompleted(cmd) if cmd == expected)
    })
    .await
}

fn motor_feedback_axis<'a>(
    feedback: &'a CycleFeedback,
    cfg: &GantryCfg,
    axis: &str,
) -> Result<&'a motor_controller::motor::feedback::MotorFeedback> {
    let gantry = feedback.gantry();
    match axis {
        "x" => {
            if cfg.x.is_some() {
                Ok(&gantry
                    .x
                    .as_ref()
                    .context("feedback missing configured X axis")?
                    .master)
            } else {
                bail!("X axis not configured")
            }
        }
        "z" => {
            if cfg.z.is_some() {
                Ok(&gantry
                    .z
                    .as_ref()
                    .context("feedback missing configured Z axis")?
                    .master)
            } else {
                bail!("Z axis not configured")
            }
        }
        other => bail!("unknown axis {other}"),
    }
}

fn expected_position(cfg: &GantryCfg, axis: &str, ticks: i32) -> Result<Length> {
    let scaling = match axis {
        "x" => &cfg.x.as_ref().context("missing X cfg")?.scaling,
        "z" => &cfg.z.as_ref().context("missing Z cfg")?.scaling,
        other => bail!("unknown axis {other}"),
    };
    Ok(scaling.from_device_pos(ticks))
}

#[test]
fn home_setpoint_shutdown_reports_success_through_async_events() -> Result<()> {
    setup_tracing_subscriber();

    let (setup_name, gantry_cfg) = selected_setup();
    info!("starting motor-controller RT + async frontend with {setup_name} setup");

    let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()?;
    let (rt_event_tx, rt_event_rx) = event_channel(EVENT_CH_SIZE)?;

    let rt_handle = RtEngine::start(
        common::can_interface(),
        rt_cmd_rx,
        rt_event_tx,
        gantry_cfg.clone(),
    );

    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let frontend = GantryFrontend::start_on(tokio_rt.handle(), rt_cmd_tx, rt_event_rx);
    let mut events = frontend.event_rx.resubscribe();

    tokio_rt.block_on(async {
        // 1. Startup reaches Operational through the async event bridge.
        let mut startup_feedback: Option<CycleFeedback> = None;
        wait_for_event(&mut events, "startup Operational", |event| {
            if let GantryEvent::Feedback(feedback) = event {
                startup_feedback = Some(feedback.clone());
            }
            matches!(event, GantryEvent::Operational)
        })
        .await?;
        let startup_feedback = startup_feedback.context("no feedback before Operational event")?;
        for axis in ["x", "z"] {
            let motor = motor_feedback_axis(&startup_feedback, &gantry_cfg, axis)?;
            assert!(
                motor.sw.contains(StatusWord::OPERATION_ENABLED),
                "{setup_name} {axis} motor not OperationEnabled at startup: {:?}",
                motor.sw
            );
        }

        // 2. Home command completes and both axes report homing complete.
        let home_cmd = GantryCommand::Home;
        frontend.send(home_cmd.clone()).await?;
        let mut home_feedback: Option<CycleFeedback> = None;
        wait_for_command(
            &mut events,
            "Home completion",
            |feedback| home_feedback = Some(feedback.clone()),
            &home_cmd,
        )
        .await?;
        let home_feedback = home_feedback.context("no feedback before Home completion")?;
        for axis in ["x", "z"] {
            let motor = motor_feedback_axis(&home_feedback, &gantry_cfg, axis)?;
            assert_eq!(motor.opmode, OperationMode::Homing);
            assert!(
                HomeFlagsSW::from_status(motor.sw).intersects(HomeFlagsSW::HOMING_COMPLETED),
                "{setup_name} {axis} homing not completed: {:?}",
                motor.sw
            );
            assert!(
                motor.pos.get::<millimeter>().abs() < 1e-6,
                "{setup_name} {axis} not at home position: {:?}",
                motor.pos
            );
            assert!(motor.sw.contains(StatusWord::OPERATION_ENABLED));
        }

        // 3. Profile position Setpoint completes and both axes reach their targets.
        let target_x = 400;
        let target_z = 600;
        let setpoint = GantrySetpoint {
            x: Some(Setpoint::ProfilePosition(PositionSetpoint {
                flags: PositionFlagsCW::default(),
                target: target_x,
                profile_velocity: 50,
            })),
            y: None,
            z: Some(Setpoint::ProfilePosition(PositionSetpoint {
                flags: PositionFlagsCW::default(),
                target: target_z,
                profile_velocity: 50,
            })),
        };
        let setpoint_cmd = GantryCommand::Setpoint(setpoint);
        frontend.send(setpoint_cmd.clone()).await?;
        let mut setpoint_feedback: Option<CycleFeedback> = None;
        wait_for_command(
            &mut events,
            "Setpoint completion",
            |feedback| setpoint_feedback = Some(feedback.clone()),
            &setpoint_cmd,
        )
        .await?;
        let setpoint_feedback =
            setpoint_feedback.context("no feedback before Setpoint completion")?;
        for (axis, target_ticks) in [("x", target_x), ("z", target_z)] {
            let motor = motor_feedback_axis(&setpoint_feedback, &gantry_cfg, axis)?;
            assert_eq!(motor.opmode, OperationMode::ProfilePosition);
            assert!(
                PositionFlagsSW::from_status(motor.sw).intersects(PositionFlagsSW::TARGET_REACHED),
                "{setup_name} {axis} target not reached: {:?}",
                motor.sw
            );
            assert!(motor.sw.contains(StatusWord::OPERATION_ENABLED));

            let expected = expected_position(&gantry_cfg, axis, target_ticks)?;
            let actual_mm = motor.pos.get::<millimeter>();
            let expected_mm = expected.get::<millimeter>();
            assert!(
                (actual_mm - expected_mm).abs() < 1e-6,
                "{setup_name} {axis} position mismatch: actual={actual_mm}mm expected={expected_mm}mm"
            );
        }

        // 4. Shutdown is acknowledged through an async event and the RT thread exits.
        frontend.send(GantryCommand::Shutdown).await?;
        wait_for_event(&mut events, "Shutdown", |event| {
            matches!(event, GantryEvent::Shutdown)
        })
        .await?;

        Ok::<(), anyhow::Error>(())
    })?;

    let rt_result = rt_handle
        .join()
        .map_err(|_| anyhow!("RT engine thread panicked"))?;
    rt_result.map_err(|err| anyhow!("RT engine returned error: {err:?}"))?;

    info!("home -> setpoint -> shutdown integration test passed ({setup_name} setup)");
    Ok(())
}
