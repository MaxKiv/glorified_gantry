//! Shared owner arbitration for the gantry driver.
//!
//! Only one frontend may own a CAN interface at a time. The TUI and the ROS 2
//! node both acquire this lease before starting an RT engine and release it
//! only after the engine has stopped. This keeps lifecycle ownership in the
//! motor-controller crate rather than in each frontend.

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum LeaseError {
    #[error("driver is already owned by {owner}")]
    AlreadyOwned { owner: String },
    #[error("unable to open driver lease {path}: {source}")]
    Open {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("unable to lock driver lease: {0}")]
    Lock(std::io::Error),
}

/// An exclusive, non-blocking advisory lock held for the lifetime of an RT
/// engine. Dropping it, including on process death, releases ownership.
#[derive(Debug)]
pub struct DriverLease {
    file: File,
    path: PathBuf,
}

impl DriverLease {
    pub fn acquire(interface: &str, owner: &str) -> Result<Self, LeaseError> {
        let safe_interface: String = interface
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let path = std::env::temp_dir().join(format!("motor-controller-{safe_interface}.lease"));
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| LeaseError::Open {
                path: path.clone(),
                source,
            })?;

        // SAFETY: flock only uses the valid file descriptor and does not
        // retain a pointer. LOCK_NB makes a second owner fail immediately.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            let mut current = String::new();
            use std::io::Read;
            let _ = file.read_to_string(&mut current);
            let current = current.trim();
            return Err(if current.is_empty() {
                LeaseError::AlreadyOwned {
                    owner: "another driver".into(),
                }
            } else {
                LeaseError::AlreadyOwned {
                    owner: current.into(),
                }
            });
        }

        file.set_len(0).map_err(LeaseError::Lock)?;
        file.seek(SeekFrom::Start(0)).map_err(LeaseError::Lock)?;
        write!(file, "{owner} (pid {})", std::process::id()).map_err(LeaseError::Lock)?;
        file.flush().map_err(LeaseError::Lock)?;
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_owner_and_release_allows_next_owner() {
        let interface = format!("lease-test-{}", std::process::id());
        let first = DriverLease::acquire(&interface, "first").unwrap();
        let error = DriverLease::acquire(&interface, "second").unwrap_err();
        assert!(error.to_string().contains("first"), "{error}");
        drop(first);
        let second = DriverLease::acquire(&interface, "second").unwrap();
        assert!(
            std::fs::read_to_string(second.path())
                .unwrap()
                .starts_with("second")
        );
    }
}
