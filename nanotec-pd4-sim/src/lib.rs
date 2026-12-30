//! CANopen / CiA 402 simulator for the Nanotec PD4-C6018L4204-E-08.
//!
//! The crate exposes the transport-independent [`Pd4Drive`] simulation core
//! and a SocketCAN adapter in [`can`]. The `nanotec-pd4-sim` binary runs the
//! core on a Linux SocketCAN interface such as `vcan0`.

pub mod can;
pub mod drive;
pub mod od;

pub use can::{CanMessage, SocketCanTransport};
pub use drive::{Cia402State, NmtState, Pd4Config, Pd4Drive};
pub use od::DEVICE_NAME_DEFAULT;
