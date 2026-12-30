use crate::{frontend::cmd::CommandRequest, spsc::ringbuffer::SpScRingBuffer};

/// CMD Queue as SPSC ring buffer
pub struct CommandQueue<const N: usize> {
    inner: SpScRingBuffer<CommandRequest, N>,
}

impl<const N: usize> CommandQueue<N> {
    /// Construct a new CommandQueue
    pub fn new() -> Self {
        Self {
            inner: SpScRingBuffer::new(),
        }
    }

    /// Add a command to the queue
    pub fn push(&mut self, cmd: CommandRequest) -> Result<(), CommandRequest> {
        self.inner.push(cmd)
    }

    /// Pop the latest command from the queue
    pub fn pop(&mut self) -> Option<CommandRequest> {
        self.inner.pop()
    }
}
