use crate::{
    canopen::{
        CanOpenError,
        sdo::{
            SdoError,
            manager::{SdoFailure, SdoManagerError},
        },
    },
    motor::{
        cia402::{manager::Cia402Manager, state::Cia402State},
        script::{Purpose, Script, ScriptStep},
    },
    sw::StatusWord,
};

#[derive(Debug, thiserror::Error)]
pub enum MotorError {
    #[error("Unable to remap PDO: {0:?}")]
    PdoRemapping(CanOpenError),
    #[error("Unable to default parametrise motor: {0:?}")]
    UnableToDefaultParametrise(CanOpenError),
    #[error("Sdo Error in step {0:?} of script {1:?}")]
    ScriptSdoError(ScriptStep, Script, SdoFailure),
    #[error("Timeout in step {0:?} of script {1:?}")]
    ScriptTimeout(ScriptStep, Purpose),
    #[error("CANOpen error {0:?} in step {1:?} of script {2:?}")]
    ScriptCANOpenError(CanOpenError, ScriptStep, Script),
    #[error("SDO manager error: {0:?} in step {1:?} of script {2:?}")]
    SDOManagerError(SdoManagerError, ScriptStep, Script),
    #[error("Generic Logic Error")]
    Logic,
    #[error("Unable to decode statusword {0:?} into Cia402 state")]
    Cia402StateDecode(StatusWord),
    #[error("No valid transition path from {0:?} to {1:?}")]
    Cia402InvalidTransition(Cia402State, Cia402State),
    #[error("Attempted to get next transition step for path {0:?}")]
    Cia402NoTransitionStep(Cia402Manager),
}
