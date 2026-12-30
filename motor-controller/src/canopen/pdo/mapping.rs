use tracing::trace;
use uom::si::{length::millimeter, torque::newton_meter, velocity::millimeter_per_second};

use crate::{
    canopen::{
        od::{
            entry::{ODEntry, PdoSemantic},
            value::ODValue,
        },
        pdo::{PdoType, RawRpdo, TransmissionType, message::RawPdoMessage},
    },
    motor::{scaling::MotorScaling, state::MotorState},
    sw::StatusWord,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Represents a single T/RPDO mapping
pub struct PdoMapping {
    // PDO type and number
    pub pdo: PdoType,
    // Values to map
    pub sources: &'static [PdoMappingSource],
    // When to transmit this PDO
    pub transmission_type: TransmissionType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Values to map onto T/RPDO
pub struct PdoMappingSource {
    // The entry to map
    pub entry: &'static ODEntry,
    // Start of bitrange of PDO mapping
    pub start: u8,
    // Length of bitrange of PDO mapping
    pub len: u8,
}

impl PdoMapping {
    // Encodes the given values into the given buffer, ready to be sent over the wire as RPDO
    // NOTE: this opportunistically encodes values, it is the users responsibility to
    // provide &[`PdoValue`] with the same order and semantic meaning as defined in this mapping
    pub fn encode(&self, values: &[Option<PdoValue>; 4]) -> RawRpdo {
        trace!(system = "Pdo", "encoding {:?}", values);
        let mut out: RawRpdo = 0;
        for (i, src) in self.sources.iter().enumerate() {
            let val = values[i].as_ref().expect(
            "provide &[`PdoValue`] with the same order and semantic meaning as defined in this mapping",
        );
            trace!(system = "Pdo", "encoding #{}", i);
            assert_eq!(
                src.entry.semantic, val.semantic,
                "provide &[`PdoValue`] with the same order and semantic meaning as defined in this mapping"
            );

            let mask = if src.len == 64 {
                u64::MAX
            } else {
                ((1u64 << src.len) - 1) << src.start
            };
            let raw = val.as_raw();

            out |= (raw << src.start) & mask;
            trace!(
                system = "Pdo",
                "encoding {:?} - (raw, mask) ({:X}, {:X}) into {:X}", val, raw, mask, out
            );
        }
        trace!(system = "Pdo", "encoded {:?} into {:X}", values, out);

        out
    }

    /// Decodes a TPDO into PdoValues
    pub fn decode(&self, raw: RawRpdo) -> [Option<PdoValue>; 4] {
        trace!(system = "Pdo", "decoding {:X}", raw);
        let mut out = [const { None }; 4];

        for (i, src) in self.sources.iter().enumerate() {
            trace!(system = "Pdo", "decoding #{}", i);
            let mask = if src.len == 64 {
                u64::MAX
            } else {
                ((1u64 << src.len) - 1) << src.start
            };
            let val = (raw & mask) >> src.start;
            trace!(
                system = "Pdo",
                "decoded #{} {:X} & {:X} >> {}: into {:X}", i, raw, mask, src.len, val
            );

            let pdo_val = PdoValue::from_raw_semantic(&val, src.entry.semantic);
            out[i] = Some(pdo_val);
        }

        trace!(system = "Pdo", "decoded {:?} into {:?}", raw, out);

        out
    }

    pub fn get_required_semantics(&self) -> [Option<PdoSemantic>; 4] {
        let mut out = [const { None }; 4];

        for (i, src) in self.sources.iter().enumerate() {
            let semantic = src.entry.semantic;
            out[i] = Some(semantic);
        }

        out
    }
}

impl PdoMappingSource {
    pub const fn from_od_entry(od_entry: &'static ODEntry, start: u8) -> Self {
        PdoMappingSource {
            entry: &od_entry,
            start,
            len: od_entry.get_num_bits(),
        }
    }
}

/// Operation Mode Specific pdo mapping for a single node
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OMSMotorPdoConfig {
    pub tpdo: [Option<PdoMapping>; 4],
    pub rpdo: [Option<PdoMapping>; 4],
}

impl OMSMotorPdoConfig {
    /// Semantic equality of the active PDO mappings. Used to avoid an
    /// unnecessary NMT pre-operational + SDO remap cycle when two operating
    /// modes share the same PDO layout (for example Homing and Profile
    /// Position).
    pub fn equivalent(&self, other: &Self) -> bool {
        self.tpdo == other.tpdo && self.rpdo == other.rpdo
    }

    pub fn parse_tpdo(
        &self,
        tpdo: &RawPdoMessage,
        state: &mut MotorState,
        scaling: &MotorScaling,
    ) -> anyhow::Result<()> {
        match tpdo.pdo_type {
            PdoType::RPDO => anyhow::bail!("parse_rpdo called on RPDO"),
            PdoType::TPDO => {
                let Some(mapping) = &self.tpdo[tpdo.num] else {
                    anyhow::bail!("No mapping for TPDO: {:?}", tpdo);
                };
                let data = u64::from_le_bytes(tpdo.data);
                let decoded = mapping.decode(data);

                for (i, src) in mapping.sources.iter().enumerate() {
                    // Precondition: TPDO messages must contain PdoValues in exactly the same order
                    // as configured in PdoMappingSource
                    let Some(pdo_val) = &decoded[i] else {
                        anyhow::bail!(
                            "parse_tpdo Precondition violated: current tpdo map expects
                            {:?} but this is not present in decoded tpdo: {:?}",
                            src.entry.semantic,
                            decoded
                        );
                    };
                    if src.entry.semantic != pdo_val.semantic {
                        anyhow::bail!(
                            "parse_tpdo Precondition violated: current tpdo map expects
                            {:?} but this is not present in decoded tpdo: {:?}",
                            src.entry.semantic,
                            decoded
                        );
                    }

                    // Match on the semantic meaning of this pdo value & Update MotorFeedback
                    match pdo_val.semantic {
                        PdoSemantic::Statusword => {
                            let sw = StatusWord::from_bits_truncate(pdo_val.as_raw() as u16);
                            trace!("parsed statusword: {:?}", sw);
                            state.sw = sw;
                            match crate::motor::cia402::state::Cia402State::try_from(sw) {
                                Ok(cia_state) => state.cia402.update_current_state(cia_state),
                                Err(err) => {
                                    tracing::warn!(
                                        "unable to decode statusword into CiA402 state: {err:?}"
                                    );
                                }
                            }
                        }
                        PdoSemantic::ActualOperationMode => {
                            let raw = pdo_val.as_raw() as i8;
                            let opmode = raw.try_into().map_err(|_| {
                                anyhow::anyhow!(
                                    "Failed converting opmode pdo val {} into OperationMode",
                                    raw
                                )
                            })?;
                            trace!("parsed opmode: {:?}", opmode);
                            state.opmode = opmode;
                        }
                        PdoSemantic::ActualPosition => {
                            let pos_raw = pdo_val.as_raw() as i32;
                            let pos = scaling.from_device_pos(pos_raw);
                            trace!(
                                "parsed raw position feedback {} -> {:?}mm",
                                pos_raw,
                                pos.get::<millimeter>()
                            );
                            state.pos = scaling.from_device_pos(pos_raw)
                        }

                        PdoSemantic::ActualVelocity => {
                            let vel_raw = pdo_val.as_raw() as i32;
                            let vel = scaling.from_device_vel(vel_raw);
                            trace!(
                                "parsed raw velocity feedback {} -> {:?}mm/s",
                                vel_raw,
                                vel.get::<millimeter_per_second>()
                            );
                            state.vel = scaling.from_device_vel(vel_raw)
                        }

                        PdoSemantic::ActualTorque => {
                            let torque_raw = pdo_val.as_raw() as i16;
                            let torque = scaling.from_device_torque(torque_raw);
                            trace!(
                                "parsed raw torque feedback {} -> {:?}Nm",
                                torque_raw,
                                torque.get::<newton_meter>()
                            );
                            state.torque = scaling.from_device_torque(torque_raw)
                        }

                        // Unexpected Pdo Value semantic, bail
                        unknown_semantic => anyhow::bail!(
                            "Failed decoding TPDO, unexpected semantic: {:?}",
                            unknown_semantic
                        ),
                    }
                }

                Ok(())
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PdoValue {
    pub semantic: PdoSemantic,
    pub value: ODValue,
}

impl PdoValue {
    /// NOTE: Assumes correctly shitfted BE raw value
    pub const fn from_raw_semantic(raw: &u64, semantic: PdoSemantic) -> Self {
        use PdoSemantic::*;

        let value = match semantic {
            ActualOperationMode | TargetOperationMode => ODValue::I8(*raw as i8),
            Statusword | Controlword => ODValue::U16(*raw as u16),
            ActualTorque | TargetTorque => ODValue::I16(*raw as i16),
            ActualPosition | ActualVelocity | TargetPosition | TargetVelocity => {
                ODValue::I32(*raw as i32)
            }
            DeviceType | ProfileVelocity | ProfileAcceleration | ProfileDecceleration => {
                ODValue::U32(*raw as u32)
            }
            DeviceName => ODValue::VisibleString(raw.to_be_bytes()),
            Other => ODValue::Other,
        };

        PdoValue { semantic, value }
    }

    // Encodes the given values into the raw intermediary u64 representation
    pub fn as_raw(&self) -> u64 {
        let out = 0u64;

        let value = match self.value {
            ODValue::Bool(n) => n as u64,
            ODValue::I8(n) => n as u64,
            ODValue::U8(n) => n as u64,
            ODValue::I16(n) => n as u64,
            ODValue::U16(n) => n as u64,
            ODValue::I32(n) => n as u64,
            ODValue::U32(n) => n as u64,
            ODValue::I64(n) => n as u64,
            ODValue::U64(n) => n as u64,
            ODValue::VisibleString(n) => u64::from_be_bytes(n),
            ODValue::OctetString(n) => u64::from_be_bytes(n),
            ODValue::Array(n) => n as u64,
            ODValue::Other => out,
        };

        value
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        consts::pdo::pp::DEFAULT_PP_PDOCFG, cw::ControlWord, oms::OperationMode,
        utils::setup_tracing_subscriber,
    };

    use super::*;
    use tracing::*;

    #[test]
    fn pdo_mapping_encode_decode() -> anyhow::Result<()> {
        setup_tracing_subscriber();
        let cfg = DEFAULT_PP_PDOCFG; // CW & OPMODE

        let rpdo_mapping = cfg.rpdo[0].as_ref().expect(
            "DEFAULT_PP_PDOCFG has no
                rpdo_mapping #1?",
        );
        let test_cw = ControlWord::from_bits_truncate(0b1111_1010_1111_0101);
        let cw = PdoValue::from_raw_semantic(&(test_cw.bits() as u64), PdoSemantic::Controlword);
        let test_opmode = OperationMode::ProfilePosition;
        let opmode = PdoValue::from_raw_semantic(
            &(TryInto::<i8>::try_into(test_opmode)? as u64),
            PdoSemantic::TargetOperationMode,
        );
        let values = [Some(cw), Some(opmode), None, None];
        info!("values: {:?}", values);
        let encoded = rpdo_mapping.encode(&values);
        info!("encoded: {}", encoded);

        let decoded = rpdo_mapping.decode(encoded);
        info!("decoded: {:?}", decoded);

        // Test Controlword encode -> decode
        let cw_value = decoded[0]
            .as_ref()
            .expect("decoded rpdo value doesn't contain expected cw");
        assert_eq!(
            cw_value.semantic,
            PdoSemantic::Controlword,
            "decoded cw value semantic wrong"
        );
        let ODValue::U16(val) = cw_value.value else {
            panic!("decoded cw ODValue is wrong");
        };
        assert_eq!(val, test_cw.bits(), "decoded cw bits are wrong");

        // Test opmode encode -> decode
        let cw_value = decoded[1]
            .as_ref()
            .expect("decoded rpdo value doesn't contain expected opmode");
        assert_eq!(
            cw_value.semantic,
            PdoSemantic::TargetOperationMode,
            "decoded cw value semantic wrong"
        );
        let ODValue::I8(val) = cw_value.value else {
            panic!("decoded cw ODValue is wrong");
        };
        assert_eq!(
            OperationMode::try_from(val).expect("decoded opmode is wrong"),
            test_opmode,
            "decoded opmode does not match"
        );

        Ok(())
    }

    #[test]
    fn pdo_value_encode_decode() -> anyhow::Result<()> {
        setup_tracing_subscriber();

        let cw = ControlWord::from_bits_truncate(0b1111_0000_1111_0000);

        // Encode cw & om in u64 intermediary representation, add trash data bits
        let opmode = OperationMode::ProfilePosition;
        let opmode_bits: i8 = opmode as i8;
        let mut data_good = cw.bits() as u64 ^ ((opmode as u64) << 16) ^ (0xDEAFBEADu64 << 24);

        info!("CW: {:#x}->{:?}", cw.bits(), cw);
        info!("OM: {:#x}->{:?}", opmode_bits, opmode);
        info!("Data: {:#x}", data_good);

        // Convert cw into PdoValue, check if cw is properly encoded
        let val = PdoValue::from_raw_semantic(&data_good, PdoSemantic::Controlword);
        info!("Decoded CW -> {:?}", val);
        assert_eq!(val.value, ODValue::U16(cw.bits()));

        // Convert back into CW, check if properly decoded
        let cw_decoded = ControlWord::from_bits_truncate(val.as_raw() as u16);
        assert_eq!(cw, cw_decoded);

        // Convert om into PdoValue, check if properly encoded
        data_good >>= 16;
        let val = PdoValue::from_raw_semantic(&data_good, PdoSemantic::TargetOperationMode);
        let ODValue::I8(n) = val.value else {
            panic!(
                "PdoValue::from_raw_semantic(&data_good, PdoSemantic::TargetOperationMode) returned wrong ODValue type"
            );
        };
        let om_pdovalue = OperationMode::try_from(n).unwrap();
        info!("Decoded OM -> {:?} -> {:?}", val, om_pdovalue);
        assert_eq!(opmode, om_pdovalue);

        // Convert back into OM, check if properly decoded
        let om_decoded = OperationMode::try_from(val.as_raw() as i8).unwrap();
        assert_eq!(om_decoded, opmode);

        let data_bad = (cw.bits() as u64) << 1;
        let val = PdoValue::from_raw_semantic(&data_bad, PdoSemantic::Controlword);
        assert!(val.value != ODValue::U16(cw.bits()));
        let cw_decoded = ControlWord::from_bits_truncate(val.as_raw() as u16);
        assert!(cw != cw_decoded);

        Ok(())
    }
}
