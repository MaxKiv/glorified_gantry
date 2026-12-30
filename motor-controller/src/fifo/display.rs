use std::fmt::Display;

use crate::fifo::Fifo;

impl<T, const N: usize> Display for Fifo<T, N>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let read = self.read;
        let write = self.write;
        let len = write.saturating_sub(read).min(N);

        write!(f, "Fifo(read={read}, write={write}, len={len}) [")?;
        for i in 0..len {
            if i > 0 {
                write!(f, ", ")?;
            }
            let idx = (read + i) % N;
            let cmd = unsafe { self.buff[idx].assume_init_ref() };
            write!(f, "{cmd:?}")?;
        }
        write!(f, "]")
    }
}
