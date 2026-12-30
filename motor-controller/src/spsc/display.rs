use std::{fmt::Display, sync::atomic::Ordering};

use crate::spsc::ringbuffer::SpScRingBuffer;

impl<T, const N: usize> Display for SpScRingBuffer<T, N>
where
    T: std::fmt::Debug + Clone,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let read = self.read_idx.load(Ordering::Acquire);
        let write = self.write_idx.load(Ordering::Relaxed);
        let len = write.saturating_sub(read).min(N);

        write!(f, "SpScRingBuffer(read={read}, write={write}, len={len}) [")?;
        for i in 0..len {
            if i > 0 {
                write!(f, ", ")?;
            }
            let idx = (read + i) % N;
            let cmd = unsafe { (*self.buffer[idx].get()).assume_init_ref() };
            write!(f, "{cmd:?}")?;
        }
        write!(f, "]")
    }
}
