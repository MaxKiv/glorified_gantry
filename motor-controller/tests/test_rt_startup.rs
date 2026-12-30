use tracing::*;

pub mod common;

#[cfg(test)]
mod tests {
    use motor_controller::{
        consts::{RT_CONFIG, cfg::TEST_GANTRY_CFG},
        frontend::cmd::GantryCommand,
        rt::{cmd::channel::CmdChannel, engine::RtEngine, event::event_channel},
    };

    use crate::common::setup_tracing_subscriber;

    use super::*;

    pub const CMD_CH_SIZE: usize = RT_CONFIG.cmd_channel_size;
    pub const EVENT_CH_SIZE: usize = RT_CONFIG.event_channel_size;

    #[test]
    fn test_rt_engine() -> anyhow::Result<()> {
        setup_tracing_subscriber();

        let gantry_cfg = &TEST_GANTRY_CFG;

        let (rt_cmd_tx, rt_cmd_rx) = CmdChannel::<CMD_CH_SIZE>::new()?;
        let (rt_event_tx, rt_event_rx) = event_channel(EVENT_CH_SIZE)?;

        info!("Starting tokio reactor");
        let tokio = std::thread::spawn(move || {
            let tokio_rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            tokio_rt.block_on(async move {
                // Allow the CiA 402 startup script to bring both drives into
                // OperationEnabled (a few 500 ms SYNC cycles), then send Idle
                // and finally a clean shutdown command.
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                info!("tokio sending Idle");
                rt_cmd_tx
                    .send(&GantryCommand::Idle)
                    .expect("failed to notify RT");

                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                info!("tokio sending Shutdown");
                let _ = rt_cmd_tx.send(&GantryCommand::Shutdown);
            });
        });

        info!("Starting RT engine");
        let rt_engine = RtEngine::start(
            common::can_interface(),
            rt_cmd_rx,
            rt_event_tx,
            gantry_cfg.clone(),
        );

        if let Err(err) = rt_engine.join() {
            anyhow::bail!("failed to join rt engine thread: {err:?}");
        }
        if let Err(err) = tokio.join() {
            anyhow::bail!("failed to join tokio reactor thread: {err:?}");
        }

        Ok(())
    }
}
