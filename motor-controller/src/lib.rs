#![feature(variant_count)]

pub mod axis;
pub mod canopen;
pub mod cmd;
pub mod consts;
pub mod cw;
pub mod embedded;
pub mod event;
pub mod ffi;
pub mod fifo;
pub mod frontend;
pub mod gantry;
pub mod handshake;
pub mod lifecycle;
pub mod motor;
pub mod observation;
pub mod oms;
pub mod operator;
pub mod rt;
pub mod setpoint;
pub mod spsc;
pub mod sw;
pub mod telemetry;
pub mod trajectory;

#[cfg(test)]
#[path = "../tests/common.rs"]
pub mod utils;
