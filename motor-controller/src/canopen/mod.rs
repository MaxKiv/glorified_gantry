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
    motor::cia402::identifier::Cia402Identifier,
};
use socketcan::{CanDataFrame, CanFrame, CanSocket, EmbeddedFrame, Frame, Socket};
use std::cell::Cell;
use std::os::fd::{AsRawFd, RawFd};
use tracing::{debug, error, trace};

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
    tx_frames: Cell<u64>,
    tx_bytes: Cell<u64>,
    rx_frames: Cell<u64>,
    rx_bytes: Cell<u64>,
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
            tx_frames: Cell::new(0),
            tx_bytes: Cell::new(0),
            rx_frames: Cell::new(0),
            rx_bytes: Cell::new(0),
        }
    }

    fn record_tx(&self, frame: &CanFrame) {
        self.tx_frames.set(self.tx_frames.get() + 1);
        self.tx_bytes
            .set(self.tx_bytes.get() + frame.data().len() as u64);
    }

    /// Snapshot of frame counters maintained by this socket wrapper.
    pub fn io_counters(&self) -> crate::telemetry::CanBusCounters {
        crate::telemetry::CanBusCounters {
            tx_frames: self.tx_frames.get(),
            tx_bytes: self.tx_bytes.get(),
            rx_frames: self.rx_frames.get(),
            rx_bytes: self.rx_bytes.get(),
        }
    }

    pub fn read_raw_frame(&self) -> socketcan::IoResult<CanFrame> {
        let frame: CanFrame = self.can.read_raw_frame()?.into();
        self.rx_frames.set(self.rx_frames.get() + 1);
        self.rx_bytes
            .set(self.rx_bytes.get() + frame.data().len() as u64);
        Ok(frame)
    }

    pub fn raw_fd(&self) -> RawFd {
        self.can.as_raw_fd()
    }

    pub fn send_sync(&self) -> Result<(), CanOpenError> {
        debug!(system = "CANOpen", "send SYNC",);
        self.can
            .write_frame(&self.sync_frame)
            .map_err(|_| CanOpenError::Sync)?;
        self.record_tx(&self.sync_frame);
        Ok(())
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
        self.record_tx(&frame.inner);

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

        if self.can.write_frame(&frame.inner).is_err() {
            return Err(CanOpenError::RpdoSend(frame, motor.clone()));
        }
        self.record_tx(&frame.inner);

        Ok(())
    }

    fn send_sdo_download(&self, sdo: &SdoDownload) -> Result<(), CanOpenError> {
        let frame = SdoFrame::new_write(sdo);
        trace!(system = "CANOpen", "send_sdo_download({:?})", frame);

        self.can
            .write_frame(&frame.inner)
            .map_err(|_| CanOpenError::SdoSend(frame.inner, frame.node))?;
        self.record_tx(&frame.inner);

        Ok(())
    }

    fn send_sdo_upload(&self, sdo: &SdoUpload) -> Result<(), CanOpenError> {
        let frame = SdoFrame::new_read(sdo);
        trace!(system = "CANOpen", "send_sdo_upload({:?})", frame);

        self.can
            .write_frame(&frame.inner)
            .map_err(|_| CanOpenError::SdoSend(frame.inner, frame.node))?;
        self.record_tx(&frame.inner);

        Ok(())
    }

    pub fn send_single_sdo(&mut self) {
        trace!(system = "CANOpen", "send_single_sdo()");

        if let Ok(sdo) = self.pending_sdo.pop() {
            trace!(system = "CANOpen", "pending_sdo: {:?}", sdo);

            let result = match sdo {
                SdoManagerRequest::Upload(sdo_upload) => self.send_sdo_upload(&sdo_upload),
                SdoManagerRequest::Download(sdo_download) => self.send_sdo_download(&sdo_download),
            };
            if let Err(err) = result {
                error!(system = "CANOpen", "unable to send SDO frame: {err:?}");
            }
        } else {
            trace!(system = "CANOpen", "no SDO pending");
        }
    }

    pub fn queue_sdo(&mut self, request: SdoManagerRequest) -> Result<(), CanOpenError> {
        debug!(system = "CANOpen", "pushing SDO request: {:?}", request);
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
