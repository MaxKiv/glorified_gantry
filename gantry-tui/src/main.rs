use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossterm::event::{Event, KeyEventKind};
use gantry_tui::app::{Action, App, Severity};
use gantry_tui::model::Profile;
use gantry_tui::supervisor::ControllerHandle;
use gantry_tui::terminal::TerminalGuard;
use gantry_tui::ui;

enum Input {
    Key(crossterm::event::KeyEvent),
    Resize,
}

struct Args {
    interface: Option<String>,
    profile: Option<Profile>,
    start: bool,
}

fn parse_args() -> Result<Option<Args>> {
    let mut args = Args {
        interface: None,
        profile: None,
        start: false,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "gantry-tui [--interface IFACE] [--profile test|demo] [--start]\n\n\
                     Interface defaults to vcan0 (use --interface can0 for hardware). Starts with no active controller unless --start is given. Starting is always confirmed.\n\
                     Keyboard: s start, x stop, h home, t trajectory, i idle, r reset ESTOP, q quit, ? help."
                );
                return Ok(None);
            }
            "--interface" | "-i" => {
                let interface = iter.next().context("--interface requires a value")?;
                if interface != "vcan0" && interface != "can0" {
                    bail!("--interface must be 'vcan0' or 'can0'");
                }
                args.interface = Some(interface);
            }
            "--profile" => {
                args.profile = Some(match iter.next().as_deref() {
                    Some("test") => Profile::Test,
                    Some("demo") => Profile::Demo,
                    _ => bail!("--profile must be 'test' or 'demo'"),
                });
            }
            "--start" => args.start = true,
            other => bail!("unknown argument {other}; use --help"),
        }
    }
    Ok(Some(args))
}

fn main() -> Result<()> {
    let Some(args) = parse_args()? else {
        return Ok(());
    };

    let mut app = App::new(args.start).with_start(args.interface.clone(), args.profile);
    let controller = ControllerHandle::spawn();

    let guard = TerminalGuard::new().context("unable to initialise terminal")?;
    let mut guard = guard;

    let (input_tx, input_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("gantry-tui-input".into())
        .spawn(move || {
            loop {
                match crossterm::event::read() {
                    Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                        if input_tx.send(Input::Key(key)).is_err() {
                            break;
                        }
                    }
                    Ok(Event::Resize(_, _)) => {
                        if input_tx.send(Input::Resize).is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        })
        .context("unable to start terminal input thread")?;

    loop {
        let view = controller.view();
        let now = Instant::now();
        app.observe(&view);
        guard
            .terminal_mut()
            .draw(|frame| ui::draw(frame, &view, &app, now))?;

        let input = match input_rx.recv_timeout(Duration::from_millis(40)) {
            Ok(input) => Some(input),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                app.notice("Terminal input closed", Severity::Warning);
                None
            }
        };

        if let Some(Input::Key(key)) = input {
            let now = Instant::now();
            if let Some(Action::Send(request)) = app.handle_key(key, &view, now)
                && !controller.send(request)
            {
                app.notice(
                    "Controller supervisor is not accepting requests",
                    Severity::Warning,
                );
            }
        }
        if app.should_quit {
            break;
        }
    }

    // Restore the terminal before waiting for shutdown, so a slow or
    // unconfirmed stop never leaves the user's shell unusable.
    drop(guard);
    controller.shutdown();
    Ok(())
}
