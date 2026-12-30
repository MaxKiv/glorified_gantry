use std::time::Duration;

use anyhow::{Context, Result, bail};
use motor_controller::{
    consts::cfg::{TEST_GANTRY_CFG, TEST_MOTOR_CFG_Z},
    frontend::{
        CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend,
        cmd::{
            CommandDisposition, CommandOutcome, CommandRejection, CommandRequest, GantryCommand,
            SupersededBy,
        },
        event::GantryEvent,
    },
    gantry::{cfg::GantryCfg, setpoint::GantrySetpoint},
    oms::{
        position::{PositionFlagsCW, PositionSetpoint},
        setpoint::Setpoint,
    },
    rt::{cmd::channel::CmdChannel, engine::RtEngine, event::event_channel},
};
use tokio::sync::broadcast;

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
    tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            match events.recv().await {
                Ok(event) if predicate(&event) => return Ok(()),
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    bail!("event channel closed while waiting for {stage}")
                }
            }
        }
    })
    .await
    .with_context(|| format!("timed out waiting for {stage}"))?
}

#[test]
fn tagged_commands_report_acceptance_completion_and_supersession() -> Result<()> {
    setup_tracing_subscriber();
    let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()?;
    let (rt_event_tx, rt_event_rx) = event_channel(EVENT_CH_SIZE)?;
    let rt_handle = RtEngine::try_start(
        common::can_interface(),
        rt_cmd_rx,
        rt_event_tx,
        TEST_GANTRY_CFG.clone(),
    )?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let frontend = GantryFrontend::start_on(runtime.handle(), rt_cmd_tx, rt_event_rx);
    let mut events = frontend.event_rx.resubscribe();

    let result: Result<()> = runtime.block_on(async {
        wait_for_event(&mut events, "Operational", |event| {
            matches!(event, GantryEvent::Operational)
        })
        .await?;

        frontend
            .send_request(CommandRequest::tagged(101, GantryCommand::Idle))
            .await?;
        wait_for_event(&mut events, "Idle #101 accepted", |event| {
            matches!(
                event,
                GantryEvent::CommandOutcome(CommandOutcome {
                    id: 101,
                    disposition: CommandDisposition::Accepted,
                    ..
                })
            )
        })
        .await?;
        wait_for_event(&mut events, "Idle #101 completed", |event| {
            matches!(
                event,
                GantryEvent::CommandOutcome(CommandOutcome {
                    id: 101,
                    disposition: CommandDisposition::Completed,
                    ..
                })
            )
        })
        .await?;

        // Queue Home followed by Idle. Home is accepted, then superseded by
        // the accepted Idle request before it can complete.
        frontend
            .send_request(CommandRequest::tagged(201, GantryCommand::Home))
            .await?;
        frontend
            .send_request(CommandRequest::tagged(202, GantryCommand::Idle))
            .await?;
        wait_for_event(&mut events, "Home #201 superseded by #202", |event| {
            matches!(
                event,
                GantryEvent::CommandOutcome(CommandOutcome {
                    id: 201,
                    disposition: CommandDisposition::Superseded(SupersededBy::Request(Some(202))),
                    ..
                })
            )
        })
        .await?;
        wait_for_event(&mut events, "Idle #202 accepted", |event| {
            matches!(
                event,
                GantryEvent::CommandOutcome(CommandOutcome {
                    id: 202,
                    disposition: CommandDisposition::Accepted,
                    ..
                })
            )
        })
        .await?;
        wait_for_event(&mut events, "Idle #202 completed", |event| {
            matches!(
                event,
                GantryEvent::CommandOutcome(CommandOutcome {
                    id: 202,
                    disposition: CommandDisposition::Completed,
                    ..
                })
            )
        })
        .await?;

        Ok::<(), anyhow::Error>(())
    });
    // Always drive the frontend bridge so cleanup also runs after a failed assertion.
    runtime.block_on(async {
        let _ = frontend.send(GantryCommand::Shutdown).await;
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_event(&mut events, "Shutdown", |event| {
                matches!(event, GantryEvent::Shutdown)
            }),
        )
        .await;
    });
    let joined = rt_handle
        .join()
        .map_err(|_| anyhow::anyhow!("RT thread panicked"))?;
    result?;
    joined?;
    Ok(())
}

fn skewed_x_gantry_cfg() -> GantryCfg {
    let mut cfg = TEST_GANTRY_CFG.clone();
    cfg.z = None;
    let mut slave = TEST_MOTOR_CFG_Z.clone();
    slave.scaling.pos_to_ticks *= 2.0;
    slave.scaling.vel_to_ticks *= 2.0;
    cfg.x.as_mut().expect("test config has X axis").slave = Some(slave);
    cfg
}

#[test]
fn tagged_command_is_rejected_while_estop_is_latched() -> Result<()> {
    setup_tracing_subscriber();
    let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()?;
    let (rt_event_tx, rt_event_rx) = event_channel(EVENT_CH_SIZE)?;
    let rt_handle = RtEngine::try_start(
        common::can_interface(),
        rt_cmd_rx,
        rt_event_tx,
        skewed_x_gantry_cfg(),
    )?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let frontend = GantryFrontend::start_on(runtime.handle(), rt_cmd_tx, rt_event_rx);
    let mut events = frontend.event_rx.resubscribe();

    let result: Result<()> = runtime.block_on(async {
        wait_for_event(&mut events, "Operational", |event| {
            matches!(event, GantryEvent::Operational)
        })
        .await?;
        frontend
            .send_request(CommandRequest::tagged(
                1,
                GantryCommand::Setpoint(GantrySetpoint {
                    x: Some(Setpoint::ProfilePosition(PositionSetpoint {
                        flags: PositionFlagsCW::default(),
                        target: 400,
                        profile_velocity: 80,
                    })),
                    y: None,
                    z: None,
                }),
            ))
            .await?;
        // Skew is detected from the first feedback after the motion request
        // (or immediately if the simulated drives still hold a skewed pose).
        // Allow a few control cycles for the latch before issuing the probe.
        tokio::time::sleep(Duration::from_millis(250)).await;

        frontend
            .send_request(CommandRequest::tagged(2, GantryCommand::Home))
            .await?;
        wait_for_event(&mut events, "Home #2 rejected by ESTOP", |event| {
            matches!(
                event,
                GantryEvent::CommandOutcome(CommandOutcome {
                    id: 2,
                    disposition: CommandDisposition::Rejected(CommandRejection::EstopLatched),
                    ..
                })
            )
        })
        .await?;

        Ok::<(), anyhow::Error>(())
    });
    runtime.block_on(async {
        let _ = frontend.send(GantryCommand::Shutdown).await;
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_event(&mut events, "Shutdown", |event| {
                matches!(event, GantryEvent::Shutdown)
            }),
        )
        .await;
    });
    let joined = rt_handle
        .join()
        .map_err(|_| anyhow::anyhow!("RT thread panicked"))?;
    result?;
    joined?;
    Ok(())
}
