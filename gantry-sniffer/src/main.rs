use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use gantry_cia402::log::log_canopen_pretty;
use gantry_sniffer::setup_tracing;
use oze_canopen::canopen;
use tracing::info;

const HELP: &str = "\
gantry-sniffer - CANopen bus sniffer

USAGE:
    gantry-sniffer [OPTIONS]

OPTIONS:
    -i, --interface <IFACE>     SocketCAN interface (default: $CAN_INTERFACE or can0)
    -b, --bitrate <BPS>         CAN bitrate for physical interfaces (default: 1000000)
    -h, --help                  Print help
    -V, --version               Print version

EXAMPLES:
    # Sniff a physical CAN interface
    cargo run -p gantry-sniffer -- --interface can0

    # Sniff the virtual CAN interface used by the simulator/tests
    cargo run -p gantry-sniffer -- --interface vcan0
    CAN_INTERFACE=vcan0 cargo run -p gantry-sniffer
";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Args {
    interface: String,
    bitrate: u32,
}

impl Default for Args {
    fn default() -> Self {
        let interface = std::env::var("CAN_INTERFACE")
            .or_else(|_| std::env::var("CAN_IFACE"))
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "can0".to_owned());

        Self {
            interface,
            bitrate: 1_000_000,
        }
    }
}

fn parse_args_from<I, S>(args: I) -> Result<Option<Args>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut parsed = Args::default();
    let mut iter = args.into_iter().map(|arg| arg.as_ref().to_owned());
    while let Some(arg) = iter.next() {
        let (key, inline_value) = match arg.split_once('=') {
            Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            iter.next()
                .ok_or_else(|| anyhow!("missing value for {name}"))
        };

        match key.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("gantry-sniffer {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-i" | "--interface" => parsed.interface = value("--interface")?,
            "-b" | "--bitrate" => {
                let raw = value("--bitrate")?;
                parsed.bitrate = raw
                    .parse()
                    .with_context(|| format!("invalid bitrate '{raw}'"))?;
                if parsed.bitrate == 0 {
                    bail!("--bitrate must be positive");
                }
            }
            other => bail!("unknown argument '{other}'. Use --help for usage."),
        }
    }

    if parsed.interface.trim().is_empty() {
        bail!("--interface must not be empty");
    }

    Ok(Some(parsed))
}

fn parse_args() -> Result<Option<Args>> {
    parse_args_from(std::env::args().skip(1))
}

async fn run(args: Args) -> Result<()> {
    // vcan interfaces do not have a configurable bitrate; skip the netlink
    // bitrate setup that oze-canopen performs for physical CAN interfaces.
    let bitrate = if args.interface.starts_with("vcan") {
        None
    } else {
        Some(args.bitrate)
    };

    match bitrate {
        Some(bitrate) => info!(
            "Starting CANopen sniffer on {} at {} bit/s",
            args.interface, bitrate
        ),
        None => info!("Starting CANopen sniffer on {}", args.interface),
    }

    let (canopen, _handles) = canopen::start(args.interface, bitrate);

    info!("Starting to sniff");
    log_canopen_pretty(canopen).await?;

    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 8)]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    setup_tracing();

    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_vcan_interface_long_and_short_flags() {
        let args = parse_args_from(["--interface", "vcan0"]).unwrap().unwrap();
        assert_eq!(args.interface, "vcan0");
        assert_eq!(args.bitrate, 1_000_000);

        let args = parse_args_from(["--interface=vcan1"]).unwrap().unwrap();
        assert_eq!(args.interface, "vcan1");

        let args = parse_args_from(["-i", "vcan0", "-b", "500000"])
            .unwrap()
            .unwrap();
        assert_eq!(args.interface, "vcan0");
        assert_eq!(args.bitrate, 500_000);
    }

    #[test]
    fn rejects_unknown_args_and_invalid_bitrate() {
        assert!(parse_args_from(["--bogus"]).is_err());
        assert!(parse_args_from(["--interface"]).is_err());
        assert!(parse_args_from(["--bitrate", "0"]).is_err());
    }
}
