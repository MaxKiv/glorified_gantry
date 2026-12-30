use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use motor_controller::{
    consts::cfg::{TEST_AXIS_SCALING, TEST_MOTOR_CFG_X},
    frontend::{
        CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, cmd::GantryCommand, event::GantryEvent,
    },
    gantry::{cfg::GantryCfg, setpoint::GantrySetpoint},
    motor::cia402::state::Cia402State,
    oms::{OperationMode, setpoint::Setpoint, torque::TorqueSetpoint},
    rt::{
        cmd::channel::CmdChannel, engine::RtEngine, event::event_channel, feedback::CycleFeedback,
    },
};
use tokio::sync::broadcast;
use tracing::{info, warn};

pub mod common;
use crate::common::setup_tracing_subscriber;

const EVENT_TIMEOUT: Duration = Duration::from_secs(10);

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
                    info!("event ({stage}): {event:?}");
                    if predicate(&event) {
                        return Ok(());
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!("event receiver lagged, dropped {n}");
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

#[test]
fn single_drive_startup_torque_idle_shutdown() -> Result<()> {
    setup_tracing_subscriber();
    let cfg = GantryCfg {
        x: Some(motor_controller::axis::cfg::AxisConfig {
            axis: motor_controller::axis::Axis::X,
            master: TEST_MOTOR_CFG_X,
            slave: None,
            scaling: TEST_AXIS_SCALING,
        }),
        y: None,
        z: None,
    };
    let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()?;
    let (rt_event_tx, rt_event_rx) = event_channel(EVENT_CH_SIZE)?;
    let rt_handle = RtEngine::start(common::can_interface(), rt_cmd_rx, rt_event_tx, cfg);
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

        let torque_cmd = GantryCommand::Setpoint(GantrySetpoint {
            x: Some(Setpoint::ProfileTorque(TorqueSetpoint {
                target_torque: -80,
            })),
            y: None,
            z: None,
        });
        let mut last_fb: Option<CycleFeedback> = None;
        frontend.send(torque_cmd.clone()).await?;
        wait_for_event(&mut events, "torque complete", |e| {
            if let GantryEvent::Feedback(fb) = e {
                last_fb = Some(fb.clone());
            }
            matches!(e, GantryEvent::CommandCompleted(cmd) if *cmd == torque_cmd)
        })
        .await?;
        let fb = last_fb.context("missing torque feedback")?;
        let motor = &fb.gantry().x.as_ref().context("missing x feedback")?.master;
        assert_eq!(motor.opmode, OperationMode::ProfileTorque);
        assert!(motor.torque.get::<uom::si::torque::newton_meter>() < 0.0);

        // Idle de-energises the single drive.
        frontend.send(GantryCommand::Idle).await?;
        wait_for_event(&mut events, "Idle disabled", |e| {
            if let GantryEvent::Feedback(fb) = e {
                fb.gantry().x.as_ref().is_some_and(|axis| {
                    Cia402State::try_from(axis.master.sw).ok()
                        == Some(Cia402State::SwitchOnDisabled)
                })
            } else {
                false
            }
        })
        .await?;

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
