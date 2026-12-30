use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use nanotec_pd4_sim::{CanMessage, Pd4Config, Pd4Drive, SocketCanTransport};
use tracing::{debug, info, warn};

const HELP: &str = "\
nanotec-pd4-sim - CANopen/CiA 402 simulator for the Nanotec PD4-C6018L4204-E-08

USAGE:
    nanotec-pd4-sim [OPTIONS]

OPTIONS:
    -i, --interface <IFACE>     SocketCAN interface (default: vcan0)
    -n, --node-id <1..127>      CANopen node ID (default: 1)
        --device-name <NAME>    Device name in 0x1008 (default: PD4-C6018L4204-E-08)
        --homing-ms <MS>        Simulated homing duration (default: 25)
        --velocity-scale <N>    Encoder counts/s per velocity unit (default: 60)
        --timebase <FACTOR>     Physics simulated seconds per wall second
                                (default: 1.0; >1 faster, <1 slower)
        --no-state-notifications
                                Do not send 0x700+node after NMT transitions
        --trace                 Log received/transmitted CAN frames (implies RUST_LOG=debug)
    -h, --help                  Print help
    -V, --version               Print version

EXAMPLES:
    # Create a virtual CAN interface and run the simulator
    sudo modprobe vcan
    sudo ip link add dev vcan0 type vcan
    sudo ip link set up vcan0
    cargo run -p nanotec-pd4-sim -- --interface vcan0 --node-id 1

    # Existing gantry-cia402 tests expect another device name
    cargo run -p nanotec-pd4-sim -- --interface can0 --node-id 3 \\
        --device-name PD4-E591L42-E-65-2
";

#[derive(Debug)]
struct Args {
    interface: String,
    node_id: u8,
    device_name: String,
    homing_ms: u64,
    velocity_scale: i32,
    timebase: f64,
    state_notifications: bool,
    trace: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            interface: "vcan0".to_owned(),
            node_id: 1,
            device_name: nanotec_pd4_sim::DEVICE_NAME_DEFAULT.to_owned(),
            homing_ms: 25,
            velocity_scale: 60,
            timebase: 1.0,
            state_notifications: true,
            trace: false,
        }
    }
}

fn parse_args() -> Result<Option<Args>> {
    let mut args = Args::default();
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        let (key, inline_value) = match arg.split_once('=') {
            Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String> {
            if let Some(v) = inline_value.clone() {
                return Ok(v);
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
                println!("nanotec-pd4-sim {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-i" | "--interface" => args.interface = value("--interface")?,
            "-n" | "--node-id" => {
                let raw = value("--node-id")?;
                let id: u8 = raw
                    .parse()
                    .with_context(|| format!("invalid node id '{raw}'"))?;
                if !(1..=127).contains(&id) {
                    bail!("node id must be in 1..=127, got {id}");
                }
                args.node_id = id;
            }
            "--device-name" => args.device_name = value("--device-name")?,
            "--homing-ms" => {
                let raw = value("--homing-ms")?;
                args.homing_ms = raw
                    .parse()
                    .with_context(|| format!("invalid homing duration '{raw}'"))?;
            }
            "--velocity-scale" => {
                let raw = value("--velocity-scale")?;
                args.velocity_scale = raw
                    .parse()
                    .with_context(|| format!("invalid velocity scale '{raw}'"))?;
                if args.velocity_scale <= 0 {
                    bail!("--velocity-scale must be positive");
                }
            }
            "--timebase" | "--physics-timebase" => {
                let raw = value("--timebase")?;
                args.timebase = raw
                    .parse()
                    .with_context(|| format!("invalid physics timebase '{raw}'"))?;
                if !args.timebase.is_finite() || args.timebase <= 0.0 {
                    bail!("--timebase must be finite and positive");
                }
            }
            "--no-state-notifications" => args.state_notifications = false,
            "--trace" => args.trace = true,
            other => bail!("unknown argument '{other}'. Use --help for usage."),
        }
    }

    if args.device_name.len() > 255 {
        bail!("--device-name is too long");
    }
    Ok(Some(args))
}

fn init_logging(trace: bool) {
    let default = if trace { "debug" } else { "info" };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn frame_summary(kind: &str, msg: &CanMessage) -> String {
    let data = msg
        .payload()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    let rtr = if msg.rtr { " RTR" } else { "" };
    format!("{kind} {:03X}{rtr} [{:X}] {data}", msg.id, msg.len)
}

fn transmit(transport: &SocketCanTransport, msg: &CanMessage, trace: bool) {
    if trace {
        debug!("{}", frame_summary("TX", msg));
    }
    if let Err(err) = transport.write(msg) {
        warn!("failed to transmit {:?}: {err}", msg);
    }
}

fn run(args: Args) -> Result<()> {
    let transport = SocketCanTransport::open(&args.interface).with_context(|| {
        format!(
            "unable to open SocketCAN interface '{}'. Is it up (ip link set {} up)?",
            args.interface, args.interface
        )
    })?;

    let config = Pd4Config {
        node_id: args.node_id,
        device_name: args.device_name.clone(),
        homing_duration: Duration::from_millis(args.homing_ms),
        velocity_scale: args.velocity_scale,
        physics_timebase: args.timebase,
        nmt_state_notifications: args.state_notifications,
        ..Pd4Config::default()
    };

    let mut drive = Pd4Drive::new(config);
    info!(
        "simulating Nanotec {} on {} at node {} (CANopen/CiA 402, physics timebase {}x)",
        args.device_name,
        transport.interface(),
        args.node_id,
        args.timebase
    );

    let start = Instant::now();
    loop {
        let now = start.elapsed();
        for msg in drive.tick(now) {
            transmit(&transport, &msg, args.trace);
        }

        // Sleep up to 1 ms for RX while keeping the simulation timers ticking.
        transport.wait_readable(Duration::from_millis(1))?;

        let now = start.elapsed();
        while let Some(frame) = transport.try_read()? {
            if args.trace {
                debug!("{}", frame_summary("RX", &frame));
            }
            for msg in drive.process_frame(&frame, now) {
                transmit(&transport, &msg, args.trace);
            }
        }
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    init_logging(args.trace);

    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}
