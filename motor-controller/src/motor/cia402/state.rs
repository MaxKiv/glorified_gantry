use tracing::trace;

use crate::{motor::error::MotorError, sw::StatusWord};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cia402State {
    #[default]
    NotReadyToSwitchOn,
    SwitchOnDisabled,
    ReadyToSwitchOn,
    SwitchedOn,
    OperationEnabled,
    QuickStopActive,
    FaultReactionActive,
    Fault,
}

impl Cia402State {
    pub fn is_quick_stopped(&self) -> bool {
        matches!(self, Cia402State::QuickStopActive)
    }
}

impl TryFrom<StatusWord> for Cia402State {
    type Error = MotorError;

    // Extract relevant bits according to datasheet page 47
    fn try_from(status: StatusWord) -> Result<Self, Self::Error> {
        // Mask bits - see datasheet page 336
        const MASK: u16 = 0b110_1111;

        trace!(
            "parsing status: {status:?} (bits: {:#0b}) into Cia402State",
            status.bits()
        );

        Ok(match status.bits() & MASK {
            0b000_0000 => Cia402State::NotReadyToSwitchOn,
            0b100_0000 => Cia402State::SwitchOnDisabled,
            0b010_0001 => Cia402State::ReadyToSwitchOn,
            0b010_0011 => Cia402State::SwitchedOn,
            0b010_0111 => Cia402State::OperationEnabled,
            0b000_0111 => Cia402State::QuickStopActive,
            0b000_1111 => Cia402State::FaultReactionActive,
            0b000_1000 => Cia402State::Fault,
            _ => return Err(MotorError::Cia402StateDecode(status)),
        })
    }
}
