pub mod emcy;
pub mod frame;
pub mod nmt;
pub mod od;
pub mod pdo;
pub mod sdo;
pub mod sync;

use crate::canopen::frame::NodeId;
use crate::canopen::pdo::RawRpdo;
use crate::canopen::pdo::frame::RpdoFrame;
use crate::canopen::sdo::manager::SdoManagerRequest;
use crate::canopen::{emcy::EmergencyMessage, pdo::message::RawPdoMessage, sdo::SdoResponse};
use crate::fifo::Fifo;
use crate::motor::MotorRpdoSet;
use crate::{
    canopen::{
        nmt::{NmtCommandSpecifier, NmtControlMessage, NmtFrame, NmtMonitorMessage},
        sdo::{SdoDownload, SdoRequest, SdoUpload, frame::SdoFrame},
        sync::SyncMessage,
    },
    motor::cia402::state::Cia402Identifier,
};
use socketcan::{CanDataFrame, CanFrame, CanSocket, Frame, Socket};
use std::os::fd::{AsRawFd, RawFd};
use tracing::{debug, error, info, trace};

const SDO_EVENT_Q_SIZE: usize = 64;

#[derive(Debug)]
pub enum MessageType {
    NmtControl(NmtControlMessage),
    Sync(SyncMessage), // No node id
    EMCY(EmergencyMessage),
    TSDO(SdoResponse),
    RSDO(SdoRequest),
    PDO(RawPdoMessage),
    NmtMonitor(NmtMonitorMessage),
    Unknown(CanDataFrame), // No node id
}

#[derive(Debug, thiserror::Error)]
pub enum CanOpenError {
    #[error("Unable to write sync")]
    Sync,
    #[error("Unable to send NMT cmd {0:?} to {1:?}")]
    Nmt(NmtCommandSpecifier, Cia402Identifier),
    #[error("Unable to send Sdo Frame {0:?} to {1:?}")]
    SdoSend(CanFrame, NodeId),
    #[error("Unable to enqueue Sdo Manager Request {0:?}")]
    SdoQueue(SdoManagerRequest),
    #[error("Unable to send Rpdo Frame {0:?} to {1:?}")]
    RpdoSend(RpdoFrame, Cia402Identifier),
    #[error("Invalid RPDO frame: {0:?}")]
    RpdoFrame(RawRpdo),
}

/// Thin socketcan wrapper for CANOpen primitives
pub struct CanOpen {
    can: socketcan::CanSocket,
    sync_frame: CanFrame,
    pending_sdo: Fifo<SdoManagerRequest, SDO_EVENT_Q_SIZE>,
}

impl CanOpen {
    pub fn new(can: CanSocket) -> Self {
        const SYNC_ID: u32 = 0x080;
        let sync_frame: CanFrame =
            CanFrame::from_raw_id(SYNC_ID, &[]).expect("failed to construct SYNC frame");

        Self {
            can,
            sync_frame,
            pending_sdo: Fifo::new(),
        }
    }

    pub fn read_raw_frame(&self) -> socketcan::IoResult<CanFrame> {
        let frame = self.can.read_raw_frame()?;
        Ok(frame.into())
    }

    pub fn raw_fd(&self) -> RawFd {
        self.can.as_raw_fd()
    }

    pub fn send_sync(&self) -> Result<(), CanOpenError> {
        debug!(system = "CANOpen", "send SYNC",);
        self.can
            .write_frame(&self.sync_frame)
            .map_err(|_| CanOpenError::Sync)
    }

    pub fn send_nmt(
        &self,
        cmd: nmt::NmtCommandSpecifier,
        motor: &Cia402Identifier,
    ) -> Result<(), CanOpenError> {
        let frame = NmtFrame::new_cmd_to_node(cmd, motor);
        debug!(
            system = "CANOpen",
            motor = motor.node_id.u8(),
            "send_nmt {:?}",
            cmd
        );

        self.can
            .write_frame(&frame.inner)
            .map_err(|_| CanOpenError::Nmt(cmd, motor.clone()))?;

        Ok(())
    }

    pub fn send_motor_rpdoset(
        &self,
        rpdoset: MotorRpdoSet,
        motor: &Cia402Identifier,
    ) -> Result<(), CanOpenError> {
        debug!(
            system = "CANOpen",
            "transmit_rpdoset() - rpdoset {:?} - node {}",
            rpdoset,
            motor.node_id.u8()
        );
        for (num, raw_rpdo) in rpdoset.iter().enumerate() {
            if let Some(raw_rpdo) = raw_rpdo {
                self.send_single_rpdo(*raw_rpdo, num as u16, motor)?;
            }
        }

        Ok(())
    }

    fn send_single_rpdo(
        &self,
        raw_rpdo: RawRpdo,
        num: u16,
        motor: &Cia402Identifier,
    ) -> Result<(), CanOpenError> {
        let frame = RpdoFrame::new_from_raw_rpdo(raw_rpdo, num as u16, motor.node_id)?;

        debug!(
            system = "CANOpen",
            motor = motor.node_id.u8(),
            "send RPDO {:?}",
            frame
        );

        self.can
            .write_frame(&frame.inner)
            .map_err(|_| CanOpenError::RpdoSend(frame, motor.clone()))?;

        Ok(())
    }

    fn send_sdo_download(&self, sdo: &SdoDownload) -> Result<(), CanOpenError> {
        let frame = SdoFrame::new_write(sdo);
        trace!(system = "CANOpen", "send_sdo_download({:?})", frame);

        self.can
            .write_frame(&frame.inner)
            .map_err(|_| CanOpenError::SdoSend(frame.inner, frame.node))?;

        Ok(())
    }

    fn send_sdo_upload(&self, sdo: &SdoUpload) -> Result<(), CanOpenError> {
        let frame = SdoFrame::new_read(sdo);
        trace!(system = "CANOpen", "send_sdo_upload({:?})", frame);

        self.can
            .write_frame(&frame.inner)
            .map_err(|_| CanOpenError::SdoSend(frame.inner, frame.node))?;

        Ok(())
    }

    pub fn send_single_sdo(&mut self) {
        trace!(system = "CANOpen", "send_single_sdo()");

        if let Ok(sdo) = self.pending_sdo.pop() {
            trace!(system = "CANOpen", "pending_sdo: {:?}", sdo);

            match sdo {
                SdoManagerRequest::Upload(sdo_upload) => self.send_sdo_upload(&sdo_upload),
                SdoManagerRequest::Download(sdo_download) => self.send_sdo_download(&sdo_download),
            };
        } else {
            trace!(system = "CANOpen", "no SDO pending");
        }
    }

    pub fn queue_sdo(&mut self, request: SdoManagerRequest) -> Result<(), CanOpenError> {
        info!(system = "CANOpen", "pushing SDO request: {:?}", request);
        if let Err(e) = self.pending_sdo.push(request.clone()) {
            error!(
                system = "CANOpen",
                "Unable to push CANOpen SDO Request: {:?}", e
            );

            return Err(CanOpenError::SdoQueue(request));
        }

        Ok(())
    }

    fn send_sdo_request(&self, request: &SdoManagerRequest) -> Result<(), CanOpenError> {
        match request {
            SdoManagerRequest::Upload(sdo) => self.send_sdo_upload(sdo)?,
            SdoManagerRequest::Download(sdo) => self.send_sdo_download(sdo)?,
        }

        Ok(())
    }
}
