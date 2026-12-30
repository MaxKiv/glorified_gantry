//! Minimal CAN frame representation plus a SocketCAN adapter.
//!
//! The protocol core only depends on [`CanMessage`], which keeps the simulator
//! easy to test without a kernel CAN interface. The binary uses
//! [`SocketCanTransport`] to talk to `vcan0`, `can0`, etc.

use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

use socketcan::{CanFrame, CanSocket, EmbeddedFrame, Frame, ShouldRetry, Socket};

/// A classic CAN 2.0 frame. The simulator itself only speaks 11-bit standard
/// CANopen frames, but keeping `rtr` allows node-guarding requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanMessage {
    pub id: u16,
    pub data: [u8; 8],
    pub len: u8,
    pub rtr: bool,
}

impl CanMessage {
    pub fn data(id: u16, bytes: &[u8]) -> Self {
        assert!(bytes.len() <= 8, "classic CAN payload is at most 8 bytes");
        let mut data = [0u8; 8];
        data[..bytes.len()].copy_from_slice(bytes);
        Self {
            id,
            data,
            len: bytes.len() as u8,
            rtr: false,
        }
    }

    pub fn remote(id: u16, dlc: u8) -> Self {
        Self {
            id,
            data: [0u8; 8],
            len: dlc.min(8),
            rtr: true,
        }
    }

    pub fn payload(&self) -> &[u8] {
        &self.data[..self.len.min(8) as usize]
    }

    pub fn is_rtr(&self) -> bool {
        self.rtr
    }
}

/// Convert a SocketCAN frame into our transport-independent representation.
/// Extended/error frames are ignored by this simulator.
pub fn can_message_from_frame(frame: &CanFrame) -> Option<CanMessage> {
    match frame {
        CanFrame::Data(data) => {
            let id = data.id();
            let socketcan::Id::Standard(id) = id else {
                return None;
            };
            let mut bytes = [0u8; 8];
            let payload = data.data();
            let len = payload.len().min(8);
            bytes[..len].copy_from_slice(&payload[..len]);
            Some(CanMessage {
                id: id.as_raw(),
                data: bytes,
                len: len as u8,
                rtr: false,
            })
        }
        CanFrame::Remote(remote) => {
            let socketcan::Id::Standard(id) = remote.id() else {
                return None;
            };
            Some(CanMessage {
                id: id.as_raw(),
                data: [0u8; 8],
                len: remote.dlc().min(8) as u8,
                rtr: true,
            })
        }
        CanFrame::Error(_) => None,
    }
}

pub fn can_frame_from_message(msg: &CanMessage) -> Option<CanFrame> {
    if msg.rtr {
        CanFrame::remote_from_raw_id(msg.id as u32, msg.len as usize)
    } else {
        CanFrame::from_raw_id(msg.id as u32, msg.payload())
    }
}

/// Thin non-blocking SocketCAN transport used by the simulator binary.
pub struct SocketCanTransport {
    socket: CanSocket,
    iface: String,
}

impl SocketCanTransport {
    pub fn open(iface: &str) -> io::Result<Self> {
        let socket = CanSocket::open(iface)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            iface: iface.to_owned(),
        })
    }

    pub fn interface(&self) -> &str {
        &self.iface
    }

    /// Wait until a frame is available or the timeout expires. Returns `true`
    /// when at least one frame may be readable.
    pub fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        let mut pfd = libc::pollfd {
            fd: self.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(err);
        }
        Ok(rc > 0 && (pfd.revents & libc::POLLIN) != 0)
    }

    /// Non-blocking read. `Ok(None)` means the socket has no more frames.
    pub fn try_read(&self) -> io::Result<Option<CanMessage>> {
        match self.socket.read_frame() {
            Ok(frame) => Ok(can_message_from_frame(&frame)),
            Err(err) if err.should_retry() => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
            // A CAN interface may be bounced briefly by tools (for example when
            // configuring bitrate). Treat that like "no frame right now" and
            // keep the simulator alive until the interface returns.
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENETDOWN | libc::ENODEV | libc::EINTR)
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    pub fn write(&self, msg: &CanMessage) -> io::Result<()> {
        let frame = can_frame_from_message(msg).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot encode CAN frame {msg:?}"),
            )
        })?;

        // Socket is non-blocking. A vcan queue can briefly fill up under bursty
        // traffic and an interface can be bounced while configuring bitrate, so
        // make a few bounded retries rather than dropping a frame immediately.
        for attempt in 0..40 {
            match self.socket.write_frame(&frame) {
                Ok(()) => return Ok(()),
                Err(err)
                    if (err.should_retry()
                        || matches!(err.raw_os_error(), Some(libc::ENETDOWN | libc::ENODEV)))
                        && attempt < 39 =>
                {
                    std::thread::sleep(Duration::from_micros(250));
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}
