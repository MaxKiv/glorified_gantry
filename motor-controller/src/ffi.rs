//! C ABI used by the C++ ROS 2 node. All lifecycle and watchdog behavior
//! remains in this crate; the ABI only moves commands and snapshots.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use crate::embedded::{ControlMode, DriverSnapshot, EmbeddedDriver};

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::new("").unwrap());
}

fn set_error(message: impl ToString) {
    let mut bytes = message.to_string().into_bytes();
    bytes.retain(|byte| *byte != 0);
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = CString::new(bytes).unwrap_or_default();
    });
}

unsafe fn text<'a>(pointer: *const c_char) -> Result<&'a str, String> {
    if pointer.is_null() {
        return Err("null string argument".into());
    }
    // SAFETY: the caller promises a valid NUL-terminated string for this call.
    unsafe { CStr::from_ptr(pointer) }
        .to_str()
        .map_err(|_| "string argument is not UTF-8".into())
}

struct Session {
    interface: String,
    profile: String,
    owner: String,
    watchdog_ms: u64,
    driver: Mutex<Option<EmbeddedDriver>>,
}

#[repr(C)]
pub struct McSnapshot {
    pub cycle: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub effort: [f64; 3],
    pub feedback_valid: u8,
    pub estop_latched: u8,
    pub watchdog_latched: u8,
    pub rt_state: u8,
    pub running: u8,
    pub timeout_ms: u64,
}

fn from_snapshot(snapshot: DriverSnapshot, running: bool) -> McSnapshot {
    McSnapshot {
        cycle: snapshot.cycle,
        position: snapshot.position,
        velocity: snapshot.velocity,
        effort: snapshot.effort,
        feedback_valid: snapshot.feedback_valid as u8,
        estop_latched: snapshot.estop_latched as u8,
        watchdog_latched: snapshot.watchdog_latched as u8,
        rt_state: snapshot.rt_state,
        running: running as u8,
        timeout_ms: snapshot.timeout_ms,
    }
}

fn ffi_call<T>(default: T, call: impl FnOnce() -> Result<T, String>) -> T {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            set_error(error);
            default
        }
        Err(_) => {
            set_error("panic in motor-controller C ABI");
            default
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn mc_session_new(
    interface: *const c_char,
    profile: *const c_char,
    owner: *const c_char,
    watchdog_ms: u64,
) -> *mut Session {
    ffi_call(std::ptr::null_mut(), || {
        let interface = unsafe { text(interface)? }.to_owned();
        let profile = unsafe { text(profile)? }.to_owned();
        let owner = unsafe { text(owner)? }.to_owned();
        Ok(Box::into_raw(Box::new(Session {
            interface,
            profile,
            owner,
            watchdog_ms,
            driver: Mutex::new(None),
        })))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_start(session: *mut Session) -> i32 {
    ffi_call(-1, || {
        if session.is_null() {
            return Err("null session".into());
        }
        // SAFETY: the handle came from mc_session_new and remains alive.
        let session = unsafe { &*session };
        let mut guard = session
            .driver
            .lock()
            .map_err(|_| "session lock poisoned".to_string())?;
        if guard.is_some() {
            return Err("driver already active".into());
        }
        let driver = EmbeddedDriver::start(
            &session.interface,
            &session.profile,
            &session.owner,
            session.watchdog_ms,
        )
        .map_err(|error| error.to_string())?;
        *guard = Some(driver);
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_stop(session: *mut Session) -> i32 {
    ffi_call(-1, || {
        if session.is_null() {
            return Err("null session".into());
        }
        // SAFETY: the handle came from mc_session_new and remains alive.
        let session = unsafe { &*session };
        let mut guard = session
            .driver
            .lock()
            .map_err(|_| "session lock poisoned".to_string())?;
        if let Some(mut driver) = guard.take() {
            driver.stop();
        }
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_submit(
    session: *mut Session,
    mode: i32,
    x: f64,
    y: f64,
    z: f64,
) -> i32 {
    ffi_call(-1, || {
        let mode = match mode {
            0 => ControlMode::Position,
            1 => ControlMode::Velocity,
            2 => ControlMode::Effort,
            other => return Err(format!("unsupported control mode {other}")),
        };
        if session.is_null() {
            return Err("null session".into());
        }
        // SAFETY: the handle came from mc_session_new and remains alive.
        let session = unsafe { &*session };
        let guard = session
            .driver
            .lock()
            .map_err(|_| "session lock poisoned".to_string())?;
        guard
            .as_ref()
            .ok_or_else(|| "driver is not active".to_string())?
            .submit(mode, [x, y, z])
            .map_err(|error| error.to_string())?;
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_home(session: *mut Session) -> i32 {
    operation(session, |driver| driver.home())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_idle(session: *mut Session) -> i32 {
    operation(session, |driver| driver.idle())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_reset_estop(session: *mut Session) -> i32 {
    operation(session, |driver| driver.reset_estop())
}

fn operation(
    session: *mut Session,
    call: impl FnOnce(&EmbeddedDriver) -> Result<(), crate::embedded::EmbedError>,
) -> i32 {
    ffi_call(-1, || {
        if session.is_null() {
            return Err("null session".into());
        }
        // SAFETY: the handle came from mc_session_new and remains alive.
        let session = unsafe { &*session };
        let guard = session
            .driver
            .lock()
            .map_err(|_| "session lock poisoned".to_string())?;
        call(
            guard
                .as_ref()
                .ok_or_else(|| "driver is not active".to_string())?,
        )
        .map_err(|error| error.to_string())?;
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_snapshot(
    session: *mut Session,
    output: *mut McSnapshot,
) -> i32 {
    ffi_call(-1, || {
        if session.is_null() || output.is_null() {
            return Err("null session or snapshot".into());
        }
        // SAFETY: the handle came from mc_session_new and remains alive.
        let session = unsafe { &*session };
        let guard = session
            .driver
            .lock()
            .map_err(|_| "session lock poisoned".to_string())?;
        let snapshot = guard
            .as_ref()
            .map(|driver| driver.snapshot())
            .unwrap_or_default();
        // SAFETY: output is a valid writable pointer supplied by the caller.
        unsafe { *output = from_snapshot(snapshot, guard.is_some()) };
        Ok(0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mc_session_destroy(session: *mut Session) {
    if session.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the handle came from mc_session_new and is consumed here.
        let mut session = unsafe { Box::from_raw(session) };
        if let Ok(driver) = session.driver.get_mut() {
            if let Some(mut driver) = driver.take() {
                driver.stop();
            }
        }
    }));
}

#[unsafe(no_mangle)]
pub extern "C" fn mc_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}
