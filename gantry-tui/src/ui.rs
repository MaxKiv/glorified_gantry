//! Ratatui drawing for a controller [`View`]. This module performs no I/O.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, Borders, Cell, Chart, Clear, Dataset, GraphType, Paragraph, Row, Sparkline, Table,
    Wrap,
};

use crate::app::{App, Modal, Severity};
use crate::model::{CommandState, HistorySample, Lifecycle, Severity as LogSeverity, Tab, View};

const DIM: Color = Color::DarkGray;

pub fn draw(frame: &mut Frame, view: &View, app: &App, now: Instant) {
    let area = frame.area();
    if app.tab == Tab::Overview {
        let chunks = Layout::vertical([
            Constraint::Length(6),
            Constraint::Length(node_height(view, area.height)),
            Constraint::Length(if area.height >= 28 { 7 } else { 5 }),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .split(area);

        draw_header(frame, chunks[0], view, now, app.tab);
        draw_nodes(frame, chunks[1], view, area.width);
        draw_diagnostics(frame, chunks[2], view, app);
        draw_events(frame, chunks[3], view, app);
        draw_footer(frame, chunks[4], view, app, now);
    } else {
        let chunks = Layout::vertical([
            Constraint::Length(6),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .split(area);
        draw_header(frame, chunks[0], view, now, app.tab);
        draw_graphs(frame, chunks[1], view, app);
        draw_footer(frame, chunks[2], view, app, now);
    }
    draw_modal(frame, area, app, view, now);
}

fn node_height(view: &View, available: u16) -> u16 {
    let rows = view.nodes.len().max(1) as u16 + 3;
    rows.clamp(4, available.saturating_sub(14).max(4))
}

fn draw_header(frame: &mut Frame, area: Rect, view: &View, now: Instant, tab: Tab) {
    let lifecycle_color = match &view.lifecycle {
        Lifecycle::Running => Color::Green,
        Lifecycle::Stopped => Color::Gray,
        Lifecycle::Starting | Lifecycle::Stopping => Color::Yellow,
        Lifecycle::Failed(_) => Color::Red,
    };
    let mut line1 = vec![
        Span::styled(
            " GANTRY ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!(" {} ", view.lifecycle.label()),
            Style::default()
                .fg(Color::Black)
                .bg(lifecycle_color)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if view.session_owned {
        line1.push(Span::raw(format!(" session {}", view.generation)));
    }
    if let Some(rt) = view.rt_state {
        line1.push(Span::raw(format!("  RT: {rt:?}")));
    }
    if matches!(view.lifecycle, Lifecycle::Failed(_)) {
        line1.push(Span::styled(
            "  ENGINE STOP NOT CONFIRMED OR START FAILED",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }

    let mut line2 = vec![Span::raw(format!(
        " {}  profile {}",
        if view.interface.is_empty() {
            "—"
        } else {
            &view.interface
        },
        view.profile.map_or("—", |p| p.label())
    ))];
    if let Some(bus) = view.bus {
        line2.push(Span::raw(format!(
            "  CAN {:.1}% (peak {:.1}%)  errors {}  timeouts {}",
            bus.load_percent, bus.peak_load_percent, bus.can_errors, bus.feedback_timeouts
        )));
    }

    let line3 = match (view.nodes_received, view.age_ms(now)) {
        (Some(_), Some(age)) if view.fresh(now) => Line::from(vec![
            Span::styled(" OBSERVATIONS CURRENT", Style::default().fg(Color::Green)),
            Span::raw(format!("  last node snapshot {age} ms ago")),
        ]),
        (Some(_), Some(age)) => Line::from(vec![
            Span::styled(
                " OBSERVATIONS STALE",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "  last node snapshot {age} ms ago; values below are not live"
            )),
        ]),
        _ if view.lifecycle == Lifecycle::Running => Line::from(Span::styled(
            " WAITING FOR OBSERVATIONS",
            Style::default().fg(Color::Yellow),
        )),
        _ => Line::from(Span::styled(
            " NO ACTIVE OBSERVATIONS",
            Style::default().fg(DIM),
        )),
    };

    let line4 = match (view.estop_latched, &view.lifecycle) {
        (Some(true), _) => Line::from(Span::styled(
            " ESTOP LATCHED — motion locked; reset explicitly after making the machine safe",
            Style::default()
                .fg(Color::White)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        )),
        (Some(false), _) => {
            Line::from(Span::styled(" ESTOP not latched", Style::default().fg(DIM)))
        }
        (None, _) => Line::from(Span::styled(
            " ESTOP state unknown",
            Style::default().fg(DIM),
        )),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Controller — {} ", tab.label()));
    let lines = vec![Line::from(line1), Line::from(line2), line3, line4];
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_nodes(frame: &mut Frame, area: Rect, view: &View, width: u16) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Configured CANopen nodes ({}) ", view.nodes.len()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if view.nodes.is_empty() {
        let text = if view.session_owned {
            "No node observation yet. Values appear only after an RT snapshot."
        } else {
            "No controller session. Press s to configure and start one."
        };
        frame.render_widget(Paragraph::new(text).style(Style::default().fg(DIM)), inner);
        return;
    }

    let narrow = width < 96;
    let compact = width < 112;
    let mut header = if narrow {
        vec![
            "Node", "NMT", "CiA 402", "Mode", "Feedback", "Pos mm", "Vel mm/s",
        ]
    } else {
        vec![
            "Node", "Axis", "Role", "NMT", "CiA 402", "Mode", "Feedback", "Pos mm", "Vel mm/s",
        ]
    };
    if !compact {
        header.insert(3, "Device");
        header.push("Torque Nm");
        header.push("Err mm");
    }
    let header = Row::new(
        header
            .into_iter()
            .map(|text| Cell::from(text).style(Style::default().add_modifier(Modifier::BOLD))),
    )
    .style(Style::default().fg(Color::Cyan));

    let rows = view.nodes.iter().map(|node| {
        let feedback = if node.feedback_valid {
            Span::styled("VALID", Style::default().fg(Color::Green))
        } else {
            Span::styled(
                "INVALID",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )
        };
        let mut cells = if narrow {
            vec![Cell::from(format!(
                "{} {}/{}",
                node.node_id,
                node.axis,
                if node.role == "master" { "M" } else { "S" }
            ))]
        } else {
            vec![
                Cell::from(node.node_id.to_string()),
                Cell::from(node.axis.clone()),
                Cell::from(node.role.clone()),
            ]
        };
        if !compact {
            cells.push(Cell::from(node.device_name.clone()));
        }
        cells.extend([
            Cell::from(node.nmt.clone()),
            Cell::from(node.cia402.clone()),
            Cell::from(node.mode.clone()),
        ]);
        cells.push(Cell::from(feedback));
        cells.push(Cell::from(format!("{:.2}", node.position_mm)));
        cells.push(Cell::from(format!("{:.1}", node.velocity_mm_s)));
        if !compact {
            cells.push(Cell::from(format!("{:.3}", node.torque_nm)));
            cells.push(Cell::from(format!("{:.3}", node.error_mm)));
        }
        Row::new(cells)
    });

    let mut constraints = if narrow {
        vec![
            Constraint::Length(7),
            Constraint::Length(6),
            Constraint::Length(16),
            Constraint::Length(12),
            Constraint::Length(9),
            Constraint::Min(6),
            Constraint::Min(6),
        ]
    } else if compact {
        vec![
            Constraint::Length(4),
            Constraint::Length(4),
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Length(16),
            Constraint::Length(18),
            Constraint::Length(9),
            Constraint::Min(7),
            Constraint::Min(7),
        ]
    } else {
        vec![
            Constraint::Length(4),
            Constraint::Length(4),
            Constraint::Length(6),
            Constraint::Length(12),
            Constraint::Length(6),
            Constraint::Length(16),
            Constraint::Length(18),
            Constraint::Length(9),
            Constraint::Min(7),
            Constraint::Min(7),
            Constraint::Length(10),
            Constraint::Min(8),
        ]
    };
    constraints.shrink_to_fit();
    let table = Table::new(rows, constraints)
        .header(header)
        .column_spacing(1);
    frame.render_widget(table, inner);
}

fn draw_diagnostics(frame: &mut Frame, area: Rect, view: &View, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" CAN bus, timing & command ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let halves =
        Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)]).split(inner);

    let mut lines = Vec::new();
    if let Some(bus) = view.bus {
        lines.push(Line::from(format!(
            "tx {}  rx {}  load {:.1}% peak {:.1}% @ {} bit/s",
            bus.tx_frames, bus.rx_frames, bus.load_percent, bus.peak_load_percent, bus.bitrate_bps
        )));
        lines.push(Line::from(format!(
            "overruns {}  dropped events {}  timeouts {}  CAN errors {}",
            bus.cycle_overruns, bus.dropped_events, bus.feedback_timeouts, bus.can_errors
        )));
    } else {
        lines.push(Line::from("No telemetry received.").style(Style::default().fg(DIM)));
    }
    if let Some(timing) = view.timing {
        let style = if timing.overrun {
            Style::default().fg(Color::Red)
        } else {
            Style::default()
        };
        lines.push(Line::styled(
            format!(
                "cycle {}  period {:.3} ms / expected {:.3} ms  jitter {} µs  start→RPDO {:.3} ms  missed periods {}{}",
                timing.cycle,
                timing.actual_ns as f64 / 1e6,
                timing.expected_ns as f64 / 1e6,
                timing.jitter_ns as f64 / 1e3,
                timing.execution_ns as f64 / 1e6,
                timing.missed_periods,
                if timing.overrun { "  OVERRUN" } else { "" },
            ),
            style,
        ));
    }
    if let Some(command) = &view.command {
        let (marker, style) = match &command.state {
            CommandState::Submitted | CommandState::Accepted => {
                ("…", Style::default().fg(Color::Yellow))
            }
            CommandState::Completed => ("✓", Style::default().fg(Color::Green)),
            CommandState::Rejected(_)
            | CommandState::Failed(_)
            | CommandState::Superseded(_)
            | CommandState::OutcomeUnknown(_) => (
                "!",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            CommandState::Recovered => ("?", Style::default().fg(Color::Yellow)),
        };
        lines.push(Line::styled(
            format!(
                "{marker} #{} {} — {}",
                command.id,
                command.label,
                command.state.label()
            ),
            style,
        ));
        lines.push(Line::from(command.summary.clone()).style(Style::default().fg(DIM)));
    } else {
        lines.push(Line::from("No command sent in this session.").style(Style::default().fg(DIM)));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), halves[0]);

    let right = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(halves[1]);
    let latest = app.bus_history.last().copied().unwrap_or(0.0);
    frame.render_widget(
        Paragraph::new(format!(
            "Sampled bus load (last {} samples, now {:.1}%)",
            app.bus_history.len(),
            latest
        ))
        .style(Style::default().fg(DIM)),
        right[0],
    );
    if !app.bus_history.is_empty() {
        let sparkline = Sparkline::default()
            .data(app.bus_history.iter().map(|value| Some(*value as u64)))
            .max(100)
            .style(Style::default().fg(Color::Cyan));
        frame.render_widget(sparkline, right[1]);
    }
}

fn draw_events(frame: &mut Frame, area: Rect, view: &View, app: &App) {
    let title = if app.paused {
        format!(
            " Activity — PAUSED ({} entries; End resumes) ",
            view.events.len()
        )
    } else {
        format!(" Activity ({} entries) ", view.events.len())
    };
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let capacity = inner.height as usize;
    let scroll_back = app.scroll_back.min(view.events.len());
    let end = view.events.len() - scroll_back;
    let start = end.saturating_sub(capacity);
    let lines: Vec<_> = view.events[start..end]
        .iter()
        .map(|event| {
            let elapsed = event.at.saturating_duration_since(app.started_at);
            let stamp = format!(
                "T+{:02}:{:02}",
                elapsed.as_secs() / 60,
                elapsed.as_secs() % 60
            );
            let (mark, style) = match event.severity {
                LogSeverity::Info => ("·", Style::default()),
                LogSeverity::Warning => ("!", Style::default().fg(Color::Yellow)),
                LogSeverity::Error => ("×", Style::default().fg(Color::Red)),
            };
            Line::from(vec![
                Span::styled(format!("{stamp} {mark} "), Style::default().fg(DIM)),
                Span::styled(event.text.clone(), style),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

type ChartSeries = (String, Color, Vec<(f64, f64)>);

const SERIES_COLORS: [Color; 6] = [
    Color::Cyan,
    Color::Yellow,
    Color::Magenta,
    Color::Green,
    Color::LightRed,
    Color::LightBlue,
];

fn sample_x(index: usize) -> f64 {
    index as f64
}

fn padded_bounds<I: Iterator<Item = f64>>(values: I) -> [f64; 2] {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for value in values.filter(|value| value.is_finite()) {
        min = min.min(value);
        max = max.max(value);
    }
    if !min.is_finite() || !max.is_finite() {
        return [0.0, 1.0];
    }
    if (max - min).abs() < f64::EPSILON {
        let padding = max.abs().max(1.0) * 0.1;
        return [min - padding, max + padding];
    }
    let padding = (max - min) * 0.08;
    [min - padding, max + padding]
}

fn draw_line_chart(
    frame: &mut Frame,
    area: Rect,
    title: String,
    series: &[ChartSeries],
    bounds: [f64; 2],
) {
    let datasets: Vec<Dataset> = series
        .iter()
        .filter(|(_, _, points)| !points.is_empty())
        .map(|(name, color, points)| {
            Dataset::default()
                .name(name.as_str())
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(*color))
                .data(points)
        })
        .collect();
    let chart = Chart::new(datasets)
        .block(Block::default().borders(Borders::ALL).title(title))
        .x_axis(Axis::default().title("older ← display samples → newer"))
        .y_axis(Axis::default().bounds(bounds));
    frame.render_widget(chart, area);
}

fn draw_graphs(frame: &mut Frame, area: Rect, view: &View, app: &App) {
    if app.history.is_empty() {
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" History graphs ");
        let text = if view.session_owned {
            "Waiting for bus telemetry and node observations. Samples accumulate while the session runs."
        } else {
            "No history. Start a controller session to sample bus statistics and node motion."
        };
        frame.render_widget(
            Paragraph::new(text)
                .block(block)
                .style(Style::default().fg(DIM))
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let columns =
        Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)]).split(area);
    let left = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(columns[0]);
    let right = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(columns[1]);

    let latest = app.history.last();
    let load: Vec<(f64, f64)> = app
        .history
        .iter()
        .enumerate()
        .map(|(index, sample)| (sample_x(index), sample.bus_load_percent))
        .collect();
    draw_line_chart(
        frame,
        left[0],
        format!(
            "Bus load % — now {:.1}, peak {:.1}",
            latest.map_or(0.0, |sample| sample.bus_load_percent),
            latest.map_or(0.0, |sample| sample.peak_bus_load_percent)
        ),
        &[("bus load".into(), Color::Cyan, load)],
        [0.0, 100.0],
    );

    let counter_series = |name: &str, color: Color, select: fn(&HistorySample) -> u64| {
        let points: Vec<(f64, f64)> = app
            .history
            .iter()
            .enumerate()
            .map(|(index, sample)| (sample_x(index), select(sample) as f64))
            .collect();
        (name.to_string(), color, points)
    };
    let faults = vec![
        counter_series("CAN errors", Color::LightRed, |sample| sample.can_errors),
        counter_series("timeouts", Color::Yellow, |sample| sample.feedback_timeouts),
        counter_series("overruns", Color::Red, |sample| sample.cycle_overruns),
        counter_series("dropped events", Color::Magenta, |sample| {
            sample.dropped_events
        }),
    ];
    let fault_max = faults
        .iter()
        .flat_map(|(_, _, points)| points.iter().map(|(_, value)| *value))
        .fold(0.0_f64, f64::max);
    let fault_bounds = if fault_max <= 0.0 {
        [0.0, 1.0]
    } else {
        [0.0, fault_max * 1.08]
    };
    draw_line_chart(
        frame,
        left[1],
        format!(
            "Bus fault counters (cumulative) — {} errors, {} timeouts, {} overruns, {} dropped",
            latest.map_or(0, |sample| sample.can_errors),
            latest.map_or(0, |sample| sample.feedback_timeouts),
            latest.map_or(0, |sample| sample.cycle_overruns),
            latest.map_or(0, |sample| sample.dropped_events),
        ),
        &faults,
        fault_bounds,
    );

    let node_ids: Vec<(u8, String)> = if !view.nodes.is_empty() {
        view.nodes
            .iter()
            .map(|node| (node.node_id, format!("N{} {}", node.node_id, node.axis)))
            .collect()
    } else {
        app.history
            .last()
            .map(|sample| {
                sample
                    .nodes
                    .iter()
                    .map(|node| (node.node_id, format!("N{} {}", node.node_id, node.axis)))
                    .collect()
            })
            .unwrap_or_default()
    };

    let positions: Vec<_> = node_ids
        .iter()
        .enumerate()
        .map(|(series_index, (node_id, label))| {
            let points: Vec<(f64, f64)> = app
                .history
                .iter()
                .enumerate()
                .filter_map(|(index, sample)| {
                    sample
                        .nodes
                        .iter()
                        .find(|node| node.node_id == *node_id)
                        .map(|node| (sample_x(index), node.position_mm))
                })
                .collect();
            (
                label.clone(),
                SERIES_COLORS[series_index % SERIES_COLORS.len()],
                points,
            )
        })
        .collect::<Vec<ChartSeries>>();
    let position_bounds = padded_bounds(
        positions
            .iter()
            .flat_map(|(_, _, points)| points.iter().map(|(_, value)| *value)),
    );
    draw_line_chart(
        frame,
        right[0],
        "Node position (mm) over time".into(),
        &positions,
        position_bounds,
    );

    let errors: Vec<_> = node_ids
        .iter()
        .enumerate()
        .map(|(series_index, (node_id, label))| {
            let points: Vec<(f64, f64)> = app
                .history
                .iter()
                .enumerate()
                .filter_map(|(index, sample)| {
                    sample
                        .nodes
                        .iter()
                        .find(|node| node.node_id == *node_id)
                        .map(|node| (sample_x(index), node.error_mm))
                })
                .collect();
            (
                format!("{label} error"),
                SERIES_COLORS[series_index % SERIES_COLORS.len()],
                points,
            )
        })
        .collect::<Vec<ChartSeries>>();
    let error_extent = errors
        .iter()
        .flat_map(|(_, _, points)| points.iter().map(|(_, value)| value.abs()))
        .fold(0.0_f64, f64::max)
        .max(0.1);
    draw_line_chart(
        frame,
        right[1],
        "Node tracking error (mm) over time".into(),
        &errors,
        [-error_extent * 1.1, error_extent * 1.1],
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, view: &View, app: &App, now: Instant) {
    if let Some(notice) = &app.notice
        && now < notice.until
    {
        let style = match notice.severity {
            Severity::Normal => Style::default().fg(Color::Cyan),
            Severity::Warning => Style::default().fg(Color::Yellow),
        };
        frame.render_widget(
            Paragraph::new(format!(" {} ", notice.text)).style(style),
            area,
        );
        return;
    }
    let tab_hint = if app.tab == Tab::Overview {
        "Tab graphs"
    } else {
        "Shift+Tab overview"
    };
    let text = if view.can_start() {
        format!(" s start  {tab_hint}  ? help  q quit ")
    } else if view.recovery_allowed(now) {
        format!(" a acknowledge unknown outcome  i idle  x stop  {tab_hint}  ? help  q quit ")
    } else if app.tab == Tab::Graph {
        format!(
            " {tab_hint}  h home  m profile move  t trajectory  i idle  x stop  ? help  q quit "
        )
    } else {
        format!(
            " {tab_hint}  h home  m profile move  t trajectory  i idle  r reset ESTOP  x stop  p pause log  ? help  q quit "
        )
    };
    frame.render_widget(Paragraph::new(text).style(Style::default().fg(DIM)), area);
}

fn draw_modal(frame: &mut Frame, area: Rect, app: &App, view: &View, now: Instant) {
    let Some((title, lines)) = modal_text(app, view, now) else {
        return;
    };
    let width = area.width.saturating_sub(8).clamp(20, 78).min(area.width);
    let height = (lines.len() as u16 + 4).min(area.height);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow))
        .title(format!(" {title} "));
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .alignment(Alignment::Left),
        popup,
    );
}

fn modal_text(app: &App, view: &View, now: Instant) -> Option<(String, Vec<Line<'static>>)> {
    match &app.modal {
        Modal::None => None,
        Modal::Help => Some((
            "Help".into(),
            vec![
                Line::from("s  configure and start a controller session"),
                Line::from("x  orderly stop; waits for the RT thread to exit"),
                Line::from("h  home all axes (confirmation required)"),
                Line::from("m  absolute Profile Position target on one axis (confirmation required)"),
                Line::from("t  bounded RT trajectory on one axis (confirmation required)"),
                Line::from("i  de-energise all drives; not an emergency stop"),
                Line::from("r  reset latched ESTOP when observations are current"),
                Line::from("a  acknowledge an unknown command outcome after physical inspection"),
                Line::from("Tab / Shift+Tab  switch between Overview and history Graphs"),
                Line::from("p  pause activity log; PgUp/PgDn scroll; End resumes"),
                Line::from("Menus also accept vim keys: j/k move, h/l choose, y/n confirm/cancel"),
                Line::from("q  stop the controller if needed and quit"),
                Line::from(""),
                Line::from("This interface is not a safety device. It cannot command motion without current observations and never retries a command."),
                Line::from(""),
                Line::from("Esc / Enter / ? closes help").style(Style::default().fg(DIM)),
            ],
        )),
        Modal::Start(form) => Some((
            "Start controller".into(),
            vec![
                Line::from(format!(
                    "{} CAN interface: ◀ {} ▶",
                    if form.focus_interface { "▶" } else { " " },
                    form.interface
                )),
                Line::from(format!(
                    "{} Profile: ◀ {} ▶",
                    if !form.focus_interface { "▶" } else { " " },
                    form.profile.label()
                )),
                Line::from(""),
                Line::from("Tab / j / k switches field. h / l or Left / Right changes the selected value.")
                    .style(Style::default().fg(DIM)),
                Line::from("First interface is vcan0; the other is can0. Enter continues to start confirmation. Esc/q cancels.")
                    .style(Style::default().fg(DIM)),
            ],
        )),
        Modal::Trajectory(form) => {
            let marker = |field: usize| if form.field == field { "▶" } else { " " };
            Some((
                "Bounded trajectory".into(),
                vec![
                    Line::from(format!("{} Axis: ◀ {} ▶", marker(0), form.axis_label())),
                    Line::from(format!("{} Target position (mm): {}█", marker(1), form.target_mm)),
                    Line::from(format!("{} Maximum velocity (mm/s): {}█", marker(2), form.velocity_mm_s)),
                    Line::from(format!("{} Maximum acceleration (mm/s²): {}█", marker(3), form.acceleration_mm_s2)),
                    Line::from(""),
                    Line::from("Tab/Shift-Tab or j/k selects a field; h/l or Left/Right changes axis.").style(Style::default().fg(DIM)),
                    Line::from("Enter validates and shows the full motion summary. Esc/q cancels.").style(Style::default().fg(DIM)),
                ],
            ))
        }
        Modal::Profile(form) => {
            let marker = |field: usize| if form.field == field { "▶" } else { " " };
            Some((
                "Profile Position target".into(),
                vec![
                    Line::from(format!("{} Axis: ◀ {} ▶", marker(0), form.axis_label())),
                    Line::from(format!("{} Absolute target (mm): {}█", marker(1), form.target_mm)),
                    Line::from(format!("{} Profile velocity (mm/s): {}█", marker(2), form.velocity_mm_s)),
                    Line::from(""),
                    Line::from("Tab/Shift-Tab or j/k selects a field; h/l or Left/Right changes axis.").style(Style::default().fg(DIM)),
                    Line::from("Enter validates against the selected profile and shows the motion summary. Esc/q cancels.").style(Style::default().fg(DIM)),
                ],
            ))
        }
        Modal::Confirm(confirm) => {
            let mut lines: Vec<Line<'static>> = confirm.body.iter().map(|text| Line::from(text.clone())).collect();
            lines.push(Line::from(""));
            if let Some(notice) = &app.notice
                && now < notice.until
                && confirm.title == "Start controller"
            {
                lines.push(Line::from(notice.text.clone()).style(Style::default().fg(Color::Yellow)));
            }
            if matches!(view.lifecycle, Lifecycle::Running) && matches!(confirm.action, crate::app::ConfirmAction::Stop | crate::app::ConfirmAction::Quit) {
                lines.push(Line::from("Controller is running; a stop will be requested first.").style(Style::default().fg(Color::Yellow)));
            }
            lines.push(Line::from(""));
            lines.push(Line::styled(
                "[Enter/y] confirm    [Esc/n/q] cancel — nothing has been sent yet",
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ));
            Some((confirm.title.clone(), lines))
        }
    }
}
