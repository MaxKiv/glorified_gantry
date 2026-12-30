use std::sync::Once;

static INIT: Once = Once::new();

pub fn setup_tracing_subscriber() {
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer() // output is captured per-test by the harness
            .init();
    });
}

/// Return the CAN interface configured for integration tests.
///
/// Override with `CAN_INTERFACE=vcan0` (or `CAN_IFACE=vcan0`). Defaults to `can0`.
pub fn can_interface() -> String {
    if let Ok(interface) = std::env::var("CAN_INTERFACE").or_else(|_| std::env::var("CAN_IFACE")) {
        let interface = interface.trim();
        if !interface.is_empty() {
            return interface.to_owned();
        }
    }

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = if let Some(value) = arg.strip_prefix("--interface=") {
            Some(value.to_owned())
        } else if arg == "--interface" || arg == "-i" {
            args.next()
        } else {
            None
        };

        if let Some(value) = value {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_owned();
            }
        }
    }

    "can0".to_owned()
}
