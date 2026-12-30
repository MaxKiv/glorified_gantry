pub mod config;

use tokio::task::JoinHandle;
use tracing::*;

use std::fmt::Debug;

use chrono::{SecondsFormat, Utc};
use owo_colors::OwoColorize;
use tracing::field::{Field, Visit};
use tracing_subscriber::FmtSubscriber;
use tracing_subscriber::fmt::*;
use tracing_subscriber::{fmt::format::Writer, registry::LookupSpan};

/// Default CAN interface used by workspace integration tests.
pub const DEFAULT_TEST_CAN_INTERFACE: &str = "can0";

/// Return the CAN interface configured for integration tests.
///
/// The interface can be selected with the `CAN_INTERFACE` environment variable
/// (or the `CAN_IFACE` alias), for example:
///
/// ```text
/// CAN_INTERFACE=vcan0 cargo test -p gantry-cia402 --test pos
/// ```
///
/// A `--interface <name>` / `--interface=<name>` / `-i <name>` argument is also
/// recognised when present in the test process arguments. When nothing is set,
/// tests default to [`DEFAULT_TEST_CAN_INTERFACE`].
pub fn test_can_interface() -> String {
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

    DEFAULT_TEST_CAN_INTERFACE.to_owned()
}

/// Sets up the tracing logging library
pub fn setup_tracing() {
    // Default: info, can be overridden via RUST_LOG
    // let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    // // Custom canopen formatter used to pretty print canopen traffic
    // let frame_fmt_layer = tracing_subscriber::fmt::layer()
    //     .event_format(FrameFormatter)
    //     .with_filter(filter_fn(|meta| meta.target() == "canopen"));

    // // Default formatter for the rest
    // let default_layer =
    //     tracing_subscriber::fmt::layer().with_filter(filter_fn(|meta| meta.target() != "canopen"));

    // let subscriber = Registry::default()
    //     .with(frame_fmt_layer)
    //     .with(env_filter)
    //     .with(default_layer);

    // tracing::subscriber::set_global_default(subscriber)
    //     .expect("setting default tracing subscriber failed");

    // a builder for `FmtSubscriber`.
    let subscriber = FmtSubscriber::builder()
        // all spans/events with a level higher than TRACE (e.g, debug, info, warn, etc.)
        // will be written to stdout.
        .with_max_level(Level::INFO)
        // completes the builder.
        .finish();

    tracing::subscriber::set_global_default(subscriber).expect("setting default subscriber failed");
}

/// Helper that spawns a task and logs error if it ever exits
pub fn spawn_logged<F>(name: &'static str, fut: F) -> JoinHandle<()>
where
    F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    tokio::spawn(async move {
        if let Err(e) = fut.await {
            error!("{name} task failed: {e:?}");
        }
    })
}

// a tiny visitor to extract a few fields from the Event
#[derive(Default)]
struct FieldExtractor {
    frame: Option<String>,
    node: Option<u64>,
    data: Option<String>,
    message: Option<String>,
    parsed: Option<String>,
    header: Option<String>,
    index: Option<String>,
    sub_index: Option<String>,
    num: Option<u64>,
}

impl Visit for FieldExtractor {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "frame" => self.frame = Some(value.to_string()),
            "message" => self.message = Some(value.to_string()),
            "data" => self.data = Some(value.to_string()),
            "parsed" => self.parsed = Some(value.to_string()),
            "index" => self.index = Some(value.to_string()),
            "sub_index" => self.sub_index = Some(value.to_string()),
            "header" => self.header = Some(value.to_string()),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "node" {
            self.node = Some(value);
        }
        if field.name() == "num" {
            self.num = Some(value)
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        // fallback for non-str fields
        if field.name() == "frame" {
            self.frame = Some(format!("{:?}", value));
        }
        if field.name() == "message" && self.message.is_none() {
            self.message = Some(format!("{:?}", value));
        }
        if field.name() == "data" && self.data.is_none() {
            self.data = Some(format!("{:?}", value));
        }
        if field.name() == "parsed" && self.parsed.is_none() {
            self.parsed = Some(format!("{:?}", value));
        }
        if field.name() == "index" && self.index.is_none() {
            self.index = Some(format!("{:?}", value));
        }
        if field.name() == "sub_index" && self.sub_index.is_none() {
            self.sub_index = Some(format!("{:?}", value));
        }
    }
}

// Custom formatter for [`Frame`]
struct FrameFormatter;

impl<S, N> FormatEvent<S, N> for FrameFormatter
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> core::fmt::Result {
        let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);

        // print the timestamp first
        write!(writer, "{} ", timestamp.dimmed())?;

        write!(writer, "{} ", "SNIFF".white().bold())?;

        // extract some fields using our FieldExtractor
        let mut ex = FieldExtractor::default();
        event.record(&mut ex);

        let supports_color = writer.has_ansi_escapes();

        let frame = ex.frame.unwrap_or_else(|| "UNKNOWN".to_string());
        let node = ex.node.unwrap_or(0);
        let _num = ex.num.unwrap_or(0);
        let message = ex.message.unwrap_or_default();
        let data = ex.data.unwrap_or_default();
        let parsed = ex.parsed.unwrap_or_default();
        let _index = ex.index.unwrap_or_default();
        let _sub_index = ex.sub_index.unwrap_or_default();
        let header = ex.header.unwrap_or_default();

        write!(writer, "NODE {}  ", node.white().bold())?;

        if supports_color {
            match frame.as_str() {
                "EMCY" => write!(
                    writer,
                    "{} from {} {}",
                    "EMCY".red().bold(),
                    format!("Node {}", node).red(),
                    message
                )?,
                "TPDO" => write!(
                    writer,
                    "{} {:32} => {}",
                    header.green().bold(),
                    data,
                    parsed.green(),
                )?,
                "RPDO" => write!(
                    writer,
                    "{} {:32} => {}",
                    header.purple().bold(),
                    data,
                    parsed.purple(),
                )?,
                "RSDO" => write!(
                    writer,
                    "{} -> {} [{}] => {}",
                    "RSDO".bright_blue().bold(),
                    format!("Node {}", node).bright_blue(),
                    data,
                    parsed.blue(),
                )?,
                "TSDO" => write!(
                    writer,
                    "{} <- {} {}",
                    "TSDO".cyan().bold(),
                    format!("Node {}", node).cyan(),
                    parsed.cyan(),
                )?,
                "SYNC" => write!(writer, "{}", "SYNC".white().bold())?,
                "NmtControl" => write!(
                    writer,
                    "{} -> {} request {}",
                    "NMT-Control".bright_yellow().bold().reversed(),
                    format!("Node {}", node).bright_yellow(),
                    data.bright_yellow().reversed()
                )?,
                "NmtMonitor" => write!(
                    writer,
                    "{} <- {} reports {}",
                    "NMT-Monitor".yellow().bold(),
                    format!("Node {}", node).yellow(),
                    data.yellow().bold()
                )?,
                _ => write!(writer, "{} {}", frame, message)?,
            }
        } else {
            write!(writer, "Writer does not support colors :<")?;
        }

        writeln!(writer)
    }
}
