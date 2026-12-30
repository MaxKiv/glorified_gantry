use socketcan::{CanDataFrame, EmbeddedFrame};

use crate::canopen::{
    frame::{CanOpenParseError, CobId, NodeId},
    pdo::PdoType,
};

#[derive(Debug)]
pub struct RawPdoMessage {
    pub node_id: NodeId,
    pub num: usize,
    pub pdo_type: PdoType,
    pub data: [u8; 8],
    pub dlc: usize,
}

impl RawPdoMessage {
    pub fn try_from_can_frame(
        cob_id: CobId,
        frame: CanDataFrame,
    ) -> Result<Self, CanOpenParseError> {
        // `num` is the zero-based PDO slot index (TPDO1 -> 0, RPDO1 -> 0, ...)
        // so it can index the 4-element mapping arrays directly.
        let (pdo_type, num, base) = match cob_id.0 {
            0x180..=0x1FF => (PdoType::TPDO, 0, 0x180),
            0x200..=0x21F => (PdoType::RPDO, 0, 0x200),
            0x280..=0x2FF => (PdoType::TPDO, 1, 0x280),
            0x300..=0x31F => (PdoType::RPDO, 1, 0x300),
            0x380..=0x3FF => (PdoType::TPDO, 2, 0x380),
            0x400..=0x41F => (PdoType::RPDO, 2, 0x400),
            0x480..=0x4FF => (PdoType::TPDO, 3, 0x480),
            0x500..=0x51F => (PdoType::RPDO, 3, 0x500),
            _ => {
                return Err(CanOpenParseError::PdoNumRange(frame));
            }
        };
        let node = NodeId::new((cob_id.0 - base) as u8);
        let dlc = frame.dlc();
        if dlc > 8 {
            return Err(CanOpenParseError::WrongDLC(dlc));
        }

        let mut data = [0u8; 8];
        let payload = frame.data();
        data[..payload.len().min(8)].copy_from_slice(&payload[..payload.len().min(8)]);

        let msg = RawPdoMessage {
            node_id: node,
            num,
            pdo_type,
            data,
            dlc,
        };

        Ok(msg)
    }
}
