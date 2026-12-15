use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Gauge, Paragraph, Sparkline, Wrap},
    DefaultTerminal, Frame,
};

use crate::actions::{
    adjust_time_controls, export_report, stop_clean_write_now, toggle_pause,
    trigger_checkpoint_sigusr1,
};
use crate::config::{scope_guide_text, Config};
use crate::demo::DemoEngine;
use crate::hydraulics::{
    collect_snapshot, ActiveAlert, AlertStreaks, ChannelState, HydraulicSnapshot, WallClockTracker,
};
use crate::openfoam::dict::{parse_control_dict_meta, ControlDictMeta};
use crate::system::{read_system_health, SystemHealth};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ModalKind {
    Alert,
    PauseAdjust,
    ConfirmStop,
    Help,
}

enum RunMode {
    Live {
        case_dir: PathBuf,
        explicit_log: Option<PathBuf>,
        cfg: Config,
        meta: ControlDictMeta,
        tracker: WallClockTracker,
        streaks: AlertStreaks,
    },
    Demo(DemoEngine),
}

struct AppState {
    mode: RunMode,
    case_label: String,
    interval_ms: u64,
    system: SystemHealth,
    snapshot: HydraulicSnapshot,
    modal: Option<ModalKind>,
    snooze_until: Option<Instant>,
    status_msg: String,
    should_quit: bool,
}

pub fn run_live(
    case_dir: PathBuf,
    explicit_log: Option<PathBuf>,
    cfg: Config,
    interval_ms: u64,
) -> io::Result<()> {
    let meta = parse_control_dict_meta(&case_dir).unwrap_or_default();
    let system = read_system_health(&case_dir);
    let mut tracker = WallClockTracker::default();
    let mut streaks = AlertStreaks::default();
    let snapshot = collect_snapshot(
        &case_dir,
        &cfg,
        explicit_log.as_deref(),
        meta.clone(),
        &system,
        &mut tracker,
        &mut streaks,
    );

    let case_label = std::fs::canonicalize(&case_dir)
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| case_dir.display().to_string());

    let app = AppState {
        mode: RunMode::Live {
            case_dir,
            explicit_log,
            cfg,
            meta,
            tracker,
            streaks,
        },
        case_label,
        interval_ms: interval_ms.max(150),
        system,
        snapshot,
        modal: None,
        snooze_until: None,
        status_msg: "Monitoreo en vivo activo. Pulsa [?] para ver dónde usar este plugin.".into(),
        should_quit: false,
    };

    run_tui_loop(app)
}

pub fn run_demo(mut engine: DemoEngine) -> io::Result<()> {
    let system = engine.system.clone();
    let snapshot = engine.tick();
    let app = AppState {
        mode: RunMode::Demo(engine),
        case_label: "canal_demo (simulación sintética)".into(),
        interval_ms: 450,
        system,
        snapshot,
        modal: None,
        snooze_until: None,
        status_msg: "Modo DEMO activo. Prueba [P], [G], [E] o [?] para explorar acciones.".into(),
        should_quit: false,
    };

    run_tui_loop(app)
}

fn run_tui_loop(mut app: AppState) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let res = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    res
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut AppState) -> io::Result<()> {
    let mut last_refresh = Instant::now();
    let refresh_period = Duration::from_millis(app.interval_ms);

    while !app.should_quit {
        terminal.draw(|frame| draw_ui(frame, app))?;

        let timeout = refresh_period.saturating_sub(last_refresh.elapsed());
        if event::poll(timeout.min(Duration::from_millis(100)))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    handle_key(app, key.code);
                }
            }
        }

        if last_refresh.elapsed() >= refresh_period {
            refresh_data(app);
            last_refresh = Instant::now();
        }
    }
    Ok(())
}

fn refresh_data(app: &mut AppState) {
    match &mut app.mode {
        RunMode::Live {
            case_dir,
            explicit_log,
            cfg,
            meta,
            tracker,
            streaks,
        } => {
            *meta = parse_control_dict_meta(case_dir).unwrap_or_default();
            app.system = read_system_health(case_dir);
            app.snapshot = collect_snapshot(
                case_dir,
                cfg,
                explicit_log.as_deref(),
                meta.clone(),
                &app.system,
                tracker,
                streaks,
            );
        }
        RunMode::Demo(engine) => {
            app.snapshot = engine.tick();
            app.system = engine.system.clone();
        }
    }

    let snoozed = app
        .snooze_until
        .is_some_and(|until| Instant::now() < until);
    if !snoozed
        && app.modal.is_none()
        && app.snapshot.alerts.iter().any(|a| a.recommend_stop)
    {
        app.modal = Some(ModalKind::Alert);
    }
}

fn handle_key(app: &mut AppState, code: KeyCode) {
    if let Some(modal) = app.modal {
        match modal {
            ModalKind::Alert => match code {
                KeyCode::Char('s') | KeyCode::Char('S') => {
                    execute_stop_clean(app);
                    app.modal = None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.snooze_until = Some(Instant::now() + Duration::from_secs(60));
                    app.status_msg = "Alerta silenciada durante 60 segundos.".into();
                    app.modal = None;
                }
                _ => {}
            },
            ModalKind::PauseAdjust => match code {
                KeyCode::Char('1') => execute_scale_dt(app, 0.75),
                KeyCode::Char('2') => execute_scale_dt(app, 0.50),
                KeyCode::Char('3') => execute_scale_dt(app, 1.25),
                KeyCode::Char(' ') => execute_toggle_pause(app),
                KeyCode::Esc | KeyCode::Char('p') | KeyCode::Char('P') => app.modal = None,
                _ => {}
            },
            ModalKind::ConfirmStop => match code {
                KeyCode::Char('s') | KeyCode::Char('S') => {
                    execute_stop_clean(app);
                    app.modal = None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.status_msg = "Parada cancelada; la simulación continúa.".into();
                    app.modal = None;
                }
                _ => {}
            },
            ModalKind::Help => match code {
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Char('Q') => {
                    app.modal = None;
                }
                _ => {}
            },
        }
        return;
    }

    match code {
        KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => app.should_quit = true,
        KeyCode::Char('g') | KeyCode::Char('G') => execute_checkpoint(app),
        KeyCode::Char('p') | KeyCode::Char('P') => app.modal = Some(ModalKind::PauseAdjust),
        KeyCode::Char('x') | KeyCode::Char('X') => app.modal = Some(ModalKind::ConfirmStop),
        KeyCode::Char('e') | KeyCode::Char('E') => execute_export_report(app),
        KeyCode::Char('?') => app.modal = Some(ModalKind::Help),
        _ => {}
    }
}

fn execute_stop_clean(app: &mut AppState) {
    match &mut app.mode {
        RunMode::Live { case_dir, .. } => match stop_clean_write_now(case_dir) {
            Ok(m) => app.status_msg = m,
            Err(e) => app.status_msg = format!("Error: {}", e),
        },
        RunMode::Demo(_) => {
            app.status_msg =
                "[DEMO] Escrito `stopAt writeNow;` simulado: el solver guardará y cerrará limpio."
                    .into();
        }
    }
}

fn execute_scale_dt(app: &mut AppState, factor: f64) {
    match &mut app.mode {
        RunMode::Live { case_dir, meta, .. } => match adjust_time_controls(case_dir, meta, factor) {
            Ok(m) => app.status_msg = m,
            Err(e) => app.status_msg = format!("Error: {}", e),
        },
        RunMode::Demo(engine) => {
            let cur = engine.meta.max_co.unwrap_or(0.8);
            let next = (cur * factor).clamp(0.05, 5.0);
            engine.meta.max_co = Some(next);
            app.status_msg = format!("[DEMO] Ajustado maxCo = {:.3} en caliente.", next);
        }
    }
}

fn execute_toggle_pause(app: &mut AppState) {
    match &mut app.mode {
        RunMode::Live { .. } => {
            match toggle_pause(&app.system.solver_pids, app.system.is_paused) {
                Ok((next, msg)) => {
                    app.system.is_paused = next;
                    app.status_msg = msg;
                }
                Err(e) => app.status_msg = format!("Error: {}", e),
            }
        }
        RunMode::Demo(engine) => {
            engine.system.is_paused = !engine.system.is_paused;
            app.system.is_paused = engine.system.is_paused;
            app.status_msg = if engine.system.is_paused {
                "[DEMO] Solver pausado (SIGSTOP simulado).".into()
            } else {
                "[DEMO] Solver reanudado (SIGCONT simulado).".into()
            };
        }
    }
}

fn execute_checkpoint(app: &mut AppState) {
    match &app.mode {
        RunMode::Live { .. } => match trigger_checkpoint_sigusr1(&app.system.solver_pids) {
            Ok(m) => app.status_msg = m,
            Err(e) => app.status_msg = format!("Aviso: {}", e),
        },
        RunMode::Demo(_) => {
            app.status_msg = "[DEMO] Enviado SIGUSR1 para volcar checkpoint sin detener.".into();
        }
    }
}

fn execute_export_report(app: &mut AppState) {
    match &app.mode {
        RunMode::Live { case_dir, cfg, .. } => match export_report(case_dir, cfg, &app.snapshot) {
            Ok(p) => app.status_msg = format!("Reporte guardado en {}", p.display()),
            Err(e) => app.status_msg = format!("Error: {}", e),
        },
        RunMode::Demo(_) => {
            app.status_msg = "[DEMO] Reporte hidráulico exportado (simulado).".into();
        }
    }
}

fn draw_ui(frame: &mut Frame, app: &AppState) {
    let area = frame.area();
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(5),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(area);

    render_header(frame, app, root[0]);
    render_progress_and_health(frame, app, root[1]);
    render_main_panels(frame, app, root[2]);
    render_footer(frame, app, root[3]);

    if let Some(modal) = app.modal {
        match modal {
            ModalKind::Alert => render_alert_modal(frame, area, &app.snapshot.alerts),
            ModalKind::PauseAdjust => render_pause_modal(frame, area, app),
            ModalKind::ConfirmStop => render_confirm_stop_modal(frame, area),
            ModalKind::Help => render_help_modal(frame, area),
        }
    }
}

fn current_cfg(app: &AppState) -> (&Config, &ControlDictMeta) {
    match &app.mode {
        RunMode::Live { cfg, meta, .. } => (cfg, meta),
        RunMode::Demo(engine) => (&engine.cfg, &engine.meta),
    }
}

fn state_style(state: ChannelState) -> Style {
    match state {
        ChannelState::EsperandoDatos => Style::default().fg(Color::Gray),
        ChannelState::Llenando => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ChannelState::Estabilizando => {
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
        }
        ChannelState::Estacionario => {
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
        }
        ChannelState::Desbordamiento
        | ChannelState::FugaDeMasa
        | ChannelState::Inestable => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    }
}

fn render_header(frame: &mut Frame, app: &AppState, area: Rect) {
    let (cfg, meta) = current_cfg(app);
    let solver_label = app
        .system
        .solver_name
        .as_deref()
        .or(meta.solver.as_deref())
        .or(meta.application.as_deref())
        .unwrap_or("N/A");
    let cores_label = app
        .system
        .cores
        .map(|c| c.to_string())
        .unwrap_or_else(|| "N/A".to_string());
    let paused_tag = if app.system.is_paused { " [PAUSADO]" } else { "" };

    let line = Line::from(vec![
        Span::styled(
            " FOAM-UNSCH-WATCH ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " {} | Perfil: {} | {} ({}) | Núcleos: {} | Estado: ",
            app.case_label,
            cfg.profile.short_badge(),
            solver_label,
            cfg.flavor.short_label(),
            cores_label
        )),
        Span::styled(
            format!("{}{}", app.snapshot.state.label(), paused_tag),
            state_style(app.snapshot.state),
        ),
    ]);

    let header = Paragraph::new(line).block(Block::bordered().title("Monitor Hidráulico de Canales"));
    frame.render_widget(header, area);
}

fn render_progress_and_health(frame: &mut Frame, app: &AppState, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(2)])
        .split(area);

    let snap = &app.snapshot;
    let pct = snap.progress_pct.unwrap_or(0.0).round() as u16;
    let t_str = fmt_opt(snap.sim_time, 3);
    let end_str = fmt_opt(snap.end_time, 1);
    let eta_str = snap.eta_secs.map(format_eta).unwrap_or_else(|| "N/A".into());

    let label = match snap.progress_pct {
        Some(p) => format!("{:.1}%  (t = {} s / {} s)  |  ETA: {}", p, t_str, end_str, eta_str),
        None => format!("t = {} s / {} s  |  ETA: {}", t_str, end_str, eta_str),
    };

    let gauge = Gauge::default()
        .block(Block::bordered().title("Progreso de Simulación"))
        .gauge_style(Style::default().fg(Color::Cyan).bg(Color::DarkGray))
        .percent(pct.min(100))
        .label(label);
    frame.render_widget(gauge, chunks[0]);

    let (cfg, _) = current_cfg(app);
    let co_color = match snap.co_max {
        Some(c) if c > cfg.thresholds.co_max_limit => Color::Red,
        Some(c) if c > cfg.thresholds.co_max_limit * 0.8 => Color::Yellow,
        Some(_) => Color::Green,
        None => Color::Gray,
    };
    let ram_str = match (app.system.ram_pct, app.system.ram_used_gb, app.system.ram_total_gb) {
        (Some(p), Some(u), Some(t)) => format!("{:.1}% ({:.1}/{:.1} GB)", p, u, t),
        _ => "N/A".into(),
    };
    let disk_str = app
        .system
        .disk_free_gb
        .map(|d| format!("{:.1} GB", d))
        .unwrap_or_else(|| "N/A".into());
    let dt_str = snap
        .delta_t
        .map(|d| format!("{:.2e}s", d))
        .unwrap_or_else(|| "N/A".into());

    let health_line = Line::from(vec![
        Span::raw(" Co_max: "),
        Span::styled(fmt_opt(snap.co_max, 3), Style::default().fg(co_color).add_modifier(Modifier::BOLD)),
        Span::raw(format!("  |  alphaCo: {}  |  deltaT: {}  |  RAM: {}  |  Disco libre: {}", fmt_opt(snap.alpha_co_max, 3), dt_str, ram_str, disk_str)),
    ]);
    let health = Paragraph::new(health_line);
    frame.render_widget(health, chunks[1]);
}

fn render_main_panels(frame: &mut Frame, app: &AppState, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .split(area);

    render_mass_balance_panel(frame, app, cols[0]);
    render_trends_panel(frame, app, cols[1]);
}

fn render_mass_balance_panel(frame: &mut Frame, app: &AppState, area: Rect) {
    let (cfg, _) = current_cfg(app);
    let snap = &app.snapshot;
    let mut lines: Vec<Line> = Vec::new();

    lines.push(Line::from(Span::styled(
        format!(
            "Caudales de {} (media móvil {} muestras):",
            cfg.alpha_field.as_deref().unwrap_or("mezcla/flujo"),
            cfg.thresholds.moving_avg_window
        ),
        Style::default().fg(Color::DarkGray),
    )));

    for p in &snap.inlets {
        lines.push(Line::from(vec![
            Span::styled("  [+] IN  ", Style::default().fg(Color::Green)),
            Span::raw(format!(
                "{:<18} {} m3/s (inst: {})",
                truncate(&p.name, 18),
                fmt_opt(p.moving_avg_q, 4),
                fmt_opt(p.instant_q, 4)
            )),
        ]));
    }

    for p in &snap.outlets {
        let share = p
            .share_pct
            .map(|s| format!(" [{:.1}%]", s))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled("  [-] OUT ", Style::default().fg(Color::Cyan)),
            Span::raw(format!(
                "{:<18} {} m3/s (inst: {}){}",
                truncate(&p.name, 18),
                fmt_opt(p.moving_avg_q, 4),
                fmt_opt(p.instant_q, 4),
                share
            )),
        ]));
    }

    let atm_color = if snap
        .atmosphere_q
        .is_some_and(|q| q > cfg.thresholds.overflow_q_limit)
    {
        Color::Red
    } else {
        Color::Green
    };
    lines.push(Line::from(vec![
        Span::styled("  [^] ATM ", Style::default().fg(atm_color)),
        Span::raw(format!(
            "Desbordamiento techo: {} m3/s",
            fmt_opt(snap.atmosphere_q, 5)
        )),
    ]));

    lines.push(Line::from(""));

    let err_color = match snap.steady_error_pct {
        Some(e) if e > cfg.thresholds.critical_error_pct => Color::Red,
        Some(e) if e > cfg.thresholds.steady_error_pct => Color::Yellow,
        Some(_) => Color::Green,
        None => Color::Gray,
    };
    lines.push(Line::from(vec![
        Span::raw("  Desbalance neto (Q_in - Q_out): "),
        Span::styled(
            format!(
                "{} m3/s  (Error estac.: {}%)",
                fmt_opt(snap.net_imbalance, 4),
                fmt_opt(snap.steady_error_pct, 2)
            ),
            Style::default().fg(err_color).add_modifier(Modifier::BOLD),
        ),
    ]));

    let res_color = match snap.mass_residual_pct {
        Some(r) if r > cfg.thresholds.mass_leak_pct => Color::Red,
        Some(_) => Color::Green,
        None => Color::Gray,
    };
    lines.push(Line::from(vec![
        Span::raw("  Volumen agua: "),
        Span::raw(format!(
            "{} m3  |  dV/dt: {} m3/s  |  Residuo real: ",
            fmt_opt(snap.water_volume, 2),
            fmt_opt(snap.dv_dt, 4)
        )),
        Span::styled(
            format!("{}%", fmt_opt(snap.mass_residual_pct, 2)),
            Style::default().fg(res_color).add_modifier(Modifier::BOLD),
        ),
    ]));

    if !snap.alerts.is_empty() {
        lines.push(Line::from(""));
        for a in &snap.alerts {
            lines.push(Line::from(Span::styled(
                format!("  [!] {}: {}", a.title, a.detail),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )));
        }
    } else if !snap.warnings.is_empty() {
        lines.push(Line::from(""));
        for w in &snap.warnings {
            lines.push(Line::from(Span::styled(
                format!("  [*] {}", w),
                Style::default().fg(Color::Yellow),
            )));
        }
    }

    let panel = Paragraph::new(lines)
        .block(Block::bordered().title("Conservación de Masa (Q_entra = Q_sale)"))
        .wrap(Wrap { trim: false });
    frame.render_widget(panel, area);
}

fn render_trends_panel(frame: &mut Frame, app: &AppState, area: Rect) {
    let has_probes = app.snapshot.probes.is_some();
    let chunks = if has_probes {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(38),
                Constraint::Percentage(38),
                Constraint::Percentage(24),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area)
    };

    let err_spark = Sparkline::default()
        .block(Block::bordered().title("Tendencia Error Estacionario (x0.1 %)"))
        .data(&app.snapshot.error_history)
        .style(Style::default().fg(Color::Yellow));
    frame.render_widget(err_spark, chunks[0]);

    let co_spark = Sparkline::default()
        .block(Block::bordered().title("Tendencia Co_max (x0.01)"))
        .data(&app.snapshot.co_history)
        .style(Style::default().fg(Color::Cyan));
    frame.render_widget(co_spark, chunks[1]);

    if let Some((ref field_name, ref probe_snap)) = app.snapshot.probes {
        let vals = probe_snap
            .values
            .iter()
            .take(4)
            .enumerate()
            .map(|(i, v)| format!("P{}: {:.2}", i + 1, v))
            .collect::<Vec<_>>()
            .join("  ");
        let probe_widget = Paragraph::new(format!(
            "Campo: {} (t={:.2}s)\n{}",
            field_name, probe_snap.time, vals
        ))
        .block(Block::bordered().title("Probes / Tirantes"))
        .wrap(Wrap { trim: false });
        frame.render_widget(probe_widget, chunks[2]);
    }
}

fn render_footer(frame: &mut Frame, app: &AppState, area: Rect) {
    let text = vec![
        Line::from(Span::styled(
            format!(" {} ", app.status_msg),
            Style::default().fg(Color::Gray),
        )),
        Line::from(Span::styled(
            " [G] Checkpoint  [P] Pausar/Ajustar Co·dt  [X] Guardar y Abortar  [E] Reporte  [?] Guía de Uso  [Q] Salir ",
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )),
    ];
    let footer = Paragraph::new(text).block(Block::bordered());
    frame.render_widget(footer, area);
}

fn render_alert_modal(frame: &mut Frame, area: Rect, alerts: &[ActiveAlert]) {
    let popup_area = centered_rect(72, 42, area);
    frame.render_widget(Clear, popup_area);

    let mut lines = vec![
        Line::from(Span::styled(
            "ALERTA HIDRÁULICA CRÍTICA DETECTADA",
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    for a in alerts {
        lines.push(Line::from(format!("• {}: {}", a.title, a.detail)));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "¿Detener limpiamente la simulación (`stopAt writeNow;`) para corregir? [S] Sí   [N] Ignorar 60s",
        Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
    )));

    let modal = Paragraph::new(lines)
        .block(
            Block::bordered()
                .title(" ¡ATENCIÓN! ")
                .style(Style::default().bg(Color::Red).fg(Color::White)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, popup_area);
}

fn render_pause_modal(frame: &mut Frame, area: Rect, app: &AppState) {
    let popup_area = centered_rect(64, 38, area);
    frame.render_widget(Clear, popup_area);

    let (_, meta) = current_cfg(app);
    let mode_desc = if meta.adjust_time_step == Some(true) {
        format!(
            "Modo adaptativo activo (maxCo={}, maxAlphaCo={})",
            fmt_opt(meta.max_co, 2),
            fmt_opt(meta.max_alpha_co, 2)
        )
    } else {
        format!("Paso fijo (deltaT={})", fmt_opt(meta.delta_t, 5))
    };

    let lines = vec![
        Line::from(mode_desc),
        Line::from(""),
        Line::from("  [1] Reducir maxCo / deltaT en 25%  (x 0.75)"),
        Line::from("  [2] Reducir a la mitad           (x 0.50)"),
        Line::from("  [3] Aumentar en 25%              (x 1.25)"),
        Line::from("  [Espacio] Pausar / Reanudar proceso local (SIGSTOP/SIGCONT)"),
        Line::from("  [Esc] Cerrar ventana"),
    ];

    let modal = Paragraph::new(lines)
        .block(
            Block::bordered()
                .title(" Control de Tiempo y Pausa ")
                .style(Style::default().bg(Color::Blue).fg(Color::White)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, popup_area);
}

fn render_confirm_stop_modal(frame: &mut Frame, area: Rect) {
    let popup_area = centered_rect(60, 26, area);
    frame.render_widget(Clear, popup_area);

    let text = "Esto escribirá `stopAt writeNow;` de forma atómica en system/controlDict.\n\n\
                OpenFOAM guardará el paso de tiempo actual y finalizará sin corromper archivos.\n\n\
                [S] Confirmar parada limpia   |   [N / Esc] Cancelar";
    let modal = Paragraph::new(text)
        .block(
            Block::bordered()
                .title(" Confirmar Parada Limpia ")
                .style(Style::default().bg(Color::DarkGray).fg(Color::White)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, popup_area);
}

fn render_help_modal(frame: &mut Frame, area: Rect) {
    let popup_area = centered_rect(82, 72, area);
    frame.render_widget(Clear, popup_area);

    let modal = Paragraph::new(scope_guide_text())
        .block(
            Block::bordered()
                .title(" Guía Hidráulica (Pulsa Esc o ? para cerrar) ")
                .style(Style::default().bg(Color::Black).fg(Color::White)),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(modal, popup_area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

fn fmt_opt(v: Option<f64>, dec: usize) -> String {
    match v {
        Some(x) => format!("{:.1$}", x, dec),
        None => "N/A".to_string(),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn format_eta(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{:02}h {:02}m", h, m)
    } else {
        format!("{:02}m {:02}s", m, s)
    }
}
