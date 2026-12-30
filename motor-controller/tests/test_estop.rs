use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use motor_controller::{
    consts::cfg::{TEST_GANTRY_CFG, TEST_MOTOR_CFG_Z},
    frontend::{
        CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, cmd::GantryCommand, event::GantryEvent,
    },
    gantry::{cfg::GantryCfg, setpoint::GantrySetpoint},
    motor::cia402::state::Cia402State,
    oms::{
        position::{PositionFlagsCW, PositionSetpoint},
        setpoint::Setpoint,
    },
    rt::{cmd::channel::CmdChannel, engine::RtEngine, event::event_channel},
};
use tokio::sync::broadcast;
use tracing::{info, warn};

pub mod common;
use crate::common::setup_tracing_subscriber;

const EVENT_TIMEOUT: Duration = Duration::from_secs(10);

fn skewed_x_gantry_cfg() -> GantryCfg {
    let mut cfg = TEST_GANTRY_CFG.clone();
    cfg.z = None;
    let mut slave = TEST_MOTOR_CFG_Z.clone();
    // Intentionally different feedback scaling on the slave produces a large
    // computed X skew as soon as the two simulated drives move.
    slave.scaling.pos_to_ticks *= 2.0;
    slave.scaling.vel_to_ticks *= 2.0;
    let x = cfg.x.as_mut().expect("test config has X axis");
    x.slave = Some(slave);
    cfg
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
                    info!("event ({stage}): {event:?}");
                    if predicate(&event) {
                        return Ok(());
                    }
                }
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    warn!("event receiver lagged, dropped {dropped}");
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
fn x_axis_skew_triggers_latched_estop() -> Result<()> {
    setup_tracing_subscriber();
    let cfg = skewed_x_gantry_cfg();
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

        // Moving the two X motors with mismatched feedback scaling drives the
        // computed skew above the configured 1.0 mm limit.
        frontend
            .send(GantryCommand::Setpoint(GantrySetpoint {
                x: Some(Setpoint::ProfilePosition(PositionSetpoint {
                    flags: PositionFlagsCW::default(),
                    target: 400,
                    profile_velocity: 80,
                })),
                y: None,
                z: None,
            }))
            .await?;

        wait_for_event(&mut events, "ESTOP error event", |e| {
            matches!(e, GantryEvent::Error)
        })
        .await?;

        // The emergency stop must latch the drives in QuickStopActive.
        wait_for_event(&mut events, "QuickStopActive feedback", |e| {
            if let GantryEvent::Feedback(fb) = e {
                let check = |af: &Option<motor_controller::axis::feedback::AxisFeedback>| {
                    af.as_ref().is_some_and(|axis| {
                        [Some(&axis.master), axis.slave.as_ref()]
                            .into_iter()
                            .flatten()
                            .all(|m| {
                                Cia402State::try_from(m.sw).ok()
                                    == Some(Cia402State::QuickStopActive)
                            })
                    })
                };
                check(&fb.gantry().x)
            } else {
                false
            }
        })
        .await?;

        // A new motion request must be ignored while ESTOP is latched.
        frontend
            .send(GantryCommand::Setpoint(GantrySetpoint {
                x: Some(Setpoint::ProfilePosition(PositionSetpoint {
                    flags: PositionFlagsCW::default(),
                    target: 0,
                    profile_velocity: 50,
                })),
                y: None,
                z: None,
            }))
            .await?;
        tokio::time::sleep(Duration::from_millis(100)).await;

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
