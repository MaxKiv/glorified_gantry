use crate::canopen::CanOpenError;

#[derive(Debug, thiserror::Error)]
pub enum RtError {
    #[error("Unable to open/configure CAN socket: {0}")]
    CanSocket(#[from] std::io::Error),
    #[error("Timer error")]
    Timer,
    #[error("Polling error")]
    Poll,
    #[error("Invalid Motor")]
    InvalidMotor,
    #[error("Unable to start motor")]
    Startup,
    #[error("Canopen Error: {0:?}")]
    CanOpen(CanOpenError),
}
