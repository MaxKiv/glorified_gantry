use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use motor_controller::{
    consts::cfg::TEST_GANTRY_CFG,
    frontend::{
        CMD_CH_SIZE, EVENT_CH_SIZE, GantryFrontend, cmd::GantryCommand, event::GantryEvent,
    },
    gantry::setpoint::GantrySetpoint,
    oms::{OperationMode, cyclic_torque::CyclicTorqueSetpoint, setpoint::Setpoint},
    rt::{
        cmd::channel::CmdChannel, engine::RtEngine, event::event_channel, feedback::CycleFeedback,
    },
};
use tokio::sync::broadcast;
use tracing::{info, warn};
use uom::si::{torque::newton_meter, velocity::millimeter_per_second};

pub mod common;
use crate::common::setup_tracing_subscriber;

const EVENT_TIMEOUT: Duration = Duration::from_secs(15);
const TEST_TORQUE_RAW: i16 = 120;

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

fn cyclic_torque_command(target: i16) -> GantryCommand {
    GantryCommand::CyclicSetpoint(GantrySetpoint {
        x: Some(Setpoint::CyclicTorque(CyclicTorqueSetpoint { target })),
        y: None,
        z: Some(Setpoint::CyclicTorque(CyclicTorqueSetpoint { target })),
    })
}

fn expected_torque() -> f64 {
    // TEST_AXIS_SCALING maps 1000 raw torque units to 3.1 Nm.
    TEST_TORQUE_RAW as f64 / (1000.0 / 3.1)
}

#[test]
fn test_cyclic_setpoint() -> Result<()> {
    setup_tracing_subscriber();
    let gantry_cfg = TEST_GANTRY_CFG.clone();
    let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()?;
    let (rt_event_tx, rt_event_rx) = event_channel(EVENT_CH_SIZE)?;
    let rt_handle = RtEngine::start(common::can_interface(), rt_cmd_rx, rt_event_tx, gantry_cfg);
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let frontend = GantryFrontend::start_on(tokio_rt.handle(), rt_cmd_tx, rt_event_rx);
    let mut events = frontend.event_rx.resubscribe();

    tokio_rt.block_on(async {
        wait_for_event(&mut events, "startup Operational", |event| {
            matches!(event, GantryEvent::Operational)
        })
        .await?;

        // Home first so the test can run repeatedly against the same simulators.
        let home = GantryCommand::Home;
        frontend.send(home.clone()).await?;
        wait_for_command(&mut events, "Home", |_| {}, &home).await?;

        // Stream a few cyclic torque setpoints; the latest value wins at the
        // next RT cycle and must be reflected in TPDO feedback.
        for target in [60i16, -60, TEST_TORQUE_RAW] {
            frontend.send(cyclic_torque_command(target)).await?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let final_cmd = cyclic_torque_command(TEST_TORQUE_RAW);
        let mut last_feedback: Option<CycleFeedback> = None;
        wait_for_command(
            &mut events,
            "Cyclic Torque completion",
            |feedback| last_feedback = Some(feedback.clone()),
            &final_cmd,
        )
        .await?;
        let feedback = last_feedback.context("no feedback before cyclic torque completion")?;

        for (axis_name, af) in [
            ("x", feedback.gantry().x.as_ref()),
            ("z", feedback.gantry().z.as_ref()),
        ] {
            let axis = af.with_context(|| format!("missing {axis_name} axis feedback"))?;
            for (role, motor) in [
                ("master", Some(&axis.master)),
                ("slave", axis.slave.as_ref()),
            ]
            .into_iter()
            .filter_map(|(role, motor)| motor.map(|m| (role, m)))
            {
                assert_eq!(
                    motor.opmode,
                    OperationMode::CyclicSynchronousTorque,
                    "{axis_name} {role} opmode"
                );
                let torque_nm = motor.torque.get::<newton_meter>();
                assert!(
                    (torque_nm - expected_torque()).abs() < 0.02,
                    "{axis_name} {role} torque={torque_nm}Nm expected={}Nm",
                    expected_torque()
                );
                assert!(
                    motor.tracking_error.torque.get::<newton_meter>().abs() < 0.02,
                    "{axis_name} {role} tracking error={:?}",
                    motor.tracking_error
                );
                assert!(motor.vel.get::<millimeter_per_second>().abs() < 1e-6);
            }
        }

        // Telemetry/statistics are populated during cyclic operation.
        let stats = feedback.bus_statistics();
        assert!(stats.total_frames() > 0);
        assert!(stats.tx_frames > 0 && stats.rx_frames > 0);
        assert!(stats.bus_load_percent >= 0.0 && stats.bus_load_percent <= 100.0);
        assert!(feedback.cycle().cycle_execution_ns() > 0);

        frontend.send(GantryCommand::Shutdown).await?;
        wait_for_event(&mut events, "Shutdown", |event| {
            matches!(event, GantryEvent::Shutdown)
        })
        .await?;
        Ok::<(), anyhow::Error>(())
    })?;

    rt_handle
        .join()
        .map_err(|_| anyhow!("RT engine thread panicked"))?
        .map_err(|err| anyhow!("RT engine returned error: {err:?}"))?;
    Ok(())
}
