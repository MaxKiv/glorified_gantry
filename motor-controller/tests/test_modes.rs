use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use motor_controller::trajectory::{AxisTrajectory, GantryTrajectory};
use motor_controller::{
    consts::cfg::TEST_GANTRY_CFG,
    frontend::{
        CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, cmd::GantryCommand, event::GantryEvent,
    },
    gantry::{cfg::GantryCfg, setpoint::GantrySetpoint},
    oms::{
        OperationMode,
        cyclic_torque::CyclicTorqueSetpoint,
        position::{PositionFlagsCW, PositionSetpoint},
        setpoint::Setpoint,
        torque::TorqueSetpoint,
        velocity::VelocitySetpoint,
    },
    rt::{
        cmd::channel::CmdChannel, engine::RtEngine, event::event_channel, feedback::CycleFeedback,
    },
};
use tokio::sync::broadcast;
use tracing::{info, warn};
use uom::si::{
    acceleration::meter_per_second_squared, f64::Length, length::millimeter, torque::newton_meter,
    velocity::meter_per_second,
};

pub mod common;
use crate::common::setup_tracing_subscriber;

const EVENT_TIMEOUT: Duration = Duration::from_secs(15);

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
        if matches!(event, GantryEvent::Feedback(_)) {
            if let GantryEvent::Feedback(fb) = event {
                on_feedback(fb);
            }
        }
        matches!(event, GantryEvent::CommandCompleted(cmd) if cmd == expected)
    })
    .await
}

fn feedback_axis<'a>(
    feedback: &'a CycleFeedback,
    cfg: &GantryCfg,
    axis: &str,
) -> Result<&'a motor_controller::motor::feedback::MotorFeedback> {
    let gantry = feedback.gantry();
    let af = match axis {
        "x" => gantry.x.as_ref().context("missing x feedback")?,
        "z" => gantry.z.as_ref().context("missing z feedback")?,
        other => bail!("unknown axis {other}"),
    };
    let _ = cfg;
    Ok(&af.master)
}

#[test]
fn velocity_torque_cyclic_and_telemetry() -> Result<()> {
    setup_tracing_subscriber();
    let gantry_cfg = TEST_GANTRY_CFG.clone();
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
        wait_for_event(&mut events, "Operational", |e| {
            matches!(e, GantryEvent::Operational)
        })
        .await?;

        // Home first so position is known.
        let home = GantryCommand::Home;
        frontend.send(home.clone()).await?;
        wait_for_command(&mut events, "Home", |_| {}, &home).await?;

        // Profile velocity setpoint.
        let vel_setpoint = GantryCommand::Setpoint(GantrySetpoint {
            x: Some(Setpoint::ProfileVelocity(VelocitySetpoint {
                target_velocity: 20,
            })),
            y: None,
            z: Some(Setpoint::ProfileVelocity(VelocitySetpoint {
                target_velocity: 20,
            })),
        });
        let mut last_fb = None;
        frontend.send(vel_setpoint.clone()).await?;
        wait_for_command(
            &mut events,
            "ProfileVelocity",
            |fb| last_fb = Some(fb.clone()),
            &vel_setpoint,
        )
        .await?;
        let fb = last_fb.context("no feedback for velocity")?;
        for axis in ["x", "z"] {
            let m = feedback_axis(&fb, &gantry_cfg, axis)?;
            assert_eq!(m.opmode, OperationMode::ProfileVelocity, "{axis}");
            assert!(
                m.vel.get::<uom::si::velocity::millimeter_per_second>() > 0.0,
                "{axis} vel={:?}",
                m.vel
            );
            assert!(fb.bus_statistics().total_frames() > 0);
        }
        assert!(fb.cycle().cycle_execution_ns() > 0);
        assert!(fb.bus_load_percent() >= 0.0 && fb.bus_load_percent() <= 100.0);

        // Profile torque setpoint.
        let torque_cmd = GantryCommand::Setpoint(GantrySetpoint {
            x: Some(Setpoint::ProfileTorque(TorqueSetpoint {
                target_torque: 100,
            })),
            y: None,
            z: Some(Setpoint::ProfileTorque(TorqueSetpoint {
                target_torque: 100,
            })),
        });
        let mut last_fb = None;
        frontend.send(torque_cmd.clone()).await?;
        wait_for_command(
            &mut events,
            "ProfileTorque",
            |fb| last_fb = Some(fb.clone()),
            &torque_cmd,
        )
        .await?;
        let fb = last_fb.context("no feedback for torque")?;
        for axis in ["x", "z"] {
            let m = feedback_axis(&fb, &gantry_cfg, axis)?;
            assert_eq!(m.opmode, OperationMode::ProfileTorque, "{axis}");
            assert!(
                (m.torque.get::<newton_meter>() - (100.0 / (1000.0 / 3.1))).abs() < 0.01,
                "{axis} torque={:?}",
                m.torque
            );
            assert!(m.tracking_error.torque.get::<newton_meter>().abs() < 0.01);
        }

        // Cyclic synchronous torque stream: send several targets; latest wins.
        for target in [150i16, -150, 250] {
            let cyc = GantryCommand::CyclicSetpoint(GantrySetpoint {
                x: Some(Setpoint::CyclicTorque(CyclicTorqueSetpoint { target })),
                y: None,
                z: Some(Setpoint::CyclicTorque(CyclicTorqueSetpoint { target })),
            });
            frontend.send(cyc).await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        let mut last_fb = None;
        wait_for_event(&mut events, "CyclicTorque feedback", |e| {
            if let GantryEvent::Feedback(fb) = e {
                last_fb = Some(fb.clone());
                let x = fb
                    .gantry()
                    .x
                    .as_ref()
                    .map(|a| a.master.torque.get::<newton_meter>());
                x.is_some_and(|t| (t - (250.0 / (1000.0 / 3.1))).abs() < 0.02)
            } else {
                false
            }
        })
        .await?;
        let fb = last_fb.context("no cyclic torque feedback")?;
        for axis in ["x", "z"] {
            let m = feedback_axis(&fb, &gantry_cfg, axis)?;
            assert_eq!(m.opmode, OperationMode::CyclicSynchronousTorque, "{axis}");
        }

        // Back to profile position and verify mode switching after cyclic mode.
        let pos_cmd = GantryCommand::Setpoint(GantrySetpoint {
            x: Some(Setpoint::ProfilePosition(PositionSetpoint {
                flags: PositionFlagsCW::default(),
                target: 100,
                profile_velocity: 50,
            })),
            y: None,
            z: Some(Setpoint::ProfilePosition(PositionSetpoint {
                flags: PositionFlagsCW::default(),
                target: 100,
                profile_velocity: 50,
            })),
        });
        let mut last_fb = None;
        frontend.send(pos_cmd.clone()).await?;
        wait_for_command(
            &mut events,
            "ProfilePosition again",
            |fb| last_fb = Some(fb.clone()),
            &pos_cmd,
        )
        .await?;
        let fb = last_fb.context("no feedback for pp")?;
        for axis in ["x", "z"] {
            let m = feedback_axis(&fb, &gantry_cfg, axis)?;
            assert_eq!(m.opmode, OperationMode::ProfilePosition, "{axis}");
            let mm = m.pos.get::<millimeter>();
            assert!((mm - 10.0).abs() < 0.01, "{axis} pos={mm}mm");
        }

        // Cyclic position trajectory generation in the RT engine.
        let trajectory_cmd = GantryCommand::Trajectory(GantryTrajectory {
            x: Some(AxisTrajectory::CyclicPosition {
                target: Length::new::<millimeter>(5.0),
                max_velocity: uom::si::f64::Velocity::new::<meter_per_second>(0.1),
                max_acceleration: uom::si::f64::Acceleration::new::<meter_per_second_squared>(1.0),
            }),
            y: None,
            z: Some(AxisTrajectory::CyclicPosition {
                target: Length::new::<millimeter>(5.0),
                max_velocity: uom::si::f64::Velocity::new::<meter_per_second>(0.1),
                max_acceleration: uom::si::f64::Acceleration::new::<meter_per_second_squared>(1.0),
            }),
        });
        let mut last_fb = None;
        frontend.send(trajectory_cmd.clone()).await?;
        wait_for_command(
            &mut events,
            "Trajectory",
            |fb| last_fb = Some(fb.clone()),
            &trajectory_cmd,
        )
        .await?;
        let fb = last_fb.context("no feedback for trajectory")?;
        for axis in ["x", "z"] {
            let m = feedback_axis(&fb, &gantry_cfg, axis)?;
            assert_eq!(m.opmode, OperationMode::CyclicSynchronousPosition, "{axis}");
            let mm = m.pos.get::<millimeter>();
            assert!((mm - 5.0).abs() < 0.01, "{axis} trajectory pos={mm}mm");
        }

        // Shutdown.
        frontend.send(GantryCommand::Shutdown).await?;
        wait_for_event(&mut events, "Shutdown", |e| {
            matches!(e, GantryEvent::Shutdown)
        })
        .await?;
        Ok::<(), anyhow::Error>(())
    })?;

    rt_handle
        .join()
        .map_err(|_| anyhow!("RT thread panicked"))?
        .map_err(|e| anyhow!("RT error: {e:?}"))?;
    Ok(())
}
