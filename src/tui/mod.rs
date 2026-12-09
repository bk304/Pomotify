use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
    Frame,
};
use tokio::sync::broadcast;

use crate::{
    core::CoreHandle,
    events::{CoreCommand, CoreEvent, CoreState, TimerStatus},
};

#[derive(Default)]
struct UiState {
    core: CoreState,
    notification: Option<(String, Instant)>,
    error_popup: Option<String>,
}

/// Inicia a TUI. Toda comunicação com a aplicação acontece pelo CoreHandle.
pub async fn run(core: CoreHandle) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, core).await;
    ratatui::restore();
    result
}

async fn run_loop(
    terminal: &mut ratatui::DefaultTerminal,
    core: CoreHandle,
) -> io::Result<()> {
    let mut state_rx = core.subscribe_state();
    let mut event_rx = core.subscribe_events();
    let mut ui = UiState {
        core: state_rx.borrow().clone(),
        ..UiState::default()
    };

    let mut redraw = tokio::time::interval(Duration::from_millis(30));
    redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            changed = state_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                ui.core = state_rx.borrow_and_update().clone();
            }

            event = event_rx.recv() => {
                match event {
                    Ok(event) => handle_core_event(event, &mut ui),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        ui.notification = Some((
                            format!("A TUI perdeu {skipped} eventos intermediários"),
                            Instant::now(),
                        ));
                        // O estado atual permanece disponível no watch.
                        ui.core = core.state();
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }

            _ = redraw.tick() => {
                if handle_terminal_events(&core, &mut ui)? {
                    break;
                }
            }
        }

        terminal.draw(|frame| draw(frame, &ui))?;
    }

    Ok(())
}

fn handle_terminal_events(core: &CoreHandle, ui: &mut UiState) -> io::Result<bool> {
    while event::poll(Duration::ZERO)? {
        let Event::Key(key) = event::read()? else {
            continue;
        };

        if key.kind != KeyEventKind::Press {
            continue;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') => return Ok(true),
            KeyCode::Esc => ui.error_popup = None,
            KeyCode::Char('p') | KeyCode::Char('P') => {
                let command = match ui.core.timer.status {
                    TimerStatus::Idle => CoreCommand::StartTimer,
                    TimerStatus::Running => CoreCommand::PauseTimer,
                    TimerStatus::Paused => CoreCommand::ResumeTimer,
                };
                send_command(core, command, ui);
            }
            KeyCode::Char('s') | KeyCode::Char('S') => {
                send_command(core, CoreCommand::SkipPhase, ui);
            }
            KeyCode::Char('r') | KeyCode::Char('R') => {
                send_command(core, CoreCommand::ResetTimer, ui);
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                send_command(core, CoreCommand::RefreshDevices, ui);
            }
            KeyCode::Char('l') | KeyCode::Char('L') => {
                send_command(core, CoreCommand::RefreshPlaylists, ui);
            }
            _ => {}
        }
    }

    Ok(false)
}

fn send_command(core: &CoreHandle, command: CoreCommand, ui: &mut UiState) {
    if let Err(error) = core.try_send(command) {
        ui.error_popup = Some(format!("Não foi possível enviar o comando: {error}"));
    }
}

fn handle_core_event(event: CoreEvent, ui: &mut UiState) {
    match event {
        CoreEvent::SessionStarted { phase } => {
            ui.notification = Some((format!("{} iniciada", phase.label()), Instant::now()));
        }
        CoreEvent::SessionEnded { phase } => {
            ui.notification = Some((format!("{} terminou", phase.label()), Instant::now()));
        }
        CoreEvent::Error { operation, message } => {
            ui.error_popup = Some(format!("{operation:?}: {message}"));
        }
    }
}

fn draw(frame: &mut Frame, ui: &UiState) {
    let area = frame.area();
    let now_playing_height = if ui.core.now_playing.is_some() { 3 } else { 0 };
    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(now_playing_height),
        Constraint::Length(3),
    ])
    .split(area);

    draw_phase(frame, chunks[0], ui);
    draw_timer(frame, chunks[1], ui);

    if let Some(now_playing) = &ui.core.now_playing {
        draw_now_playing(frame, chunks[2], now_playing);
    }

    draw_footer(frame, chunks[3], ui);

    if let Some(message) = &ui.error_popup {
        draw_error_popup(frame, area, message);
    }
}

fn draw_phase(frame: &mut Frame, area: Rect, ui: &UiState) {
    let (label, color) = match ui.core.timer.status {
        TimerStatus::Running => (ui.core.timer.phase.label(), Color::Green),
        TimerStatus::Paused => (ui.core.timer.phase.label(), Color::Yellow),
        TimerStatus::Idle => (ui.core.timer.phase.label(), Color::DarkGray),
    };

    let title = Paragraph::new(Line::from(Span::styled(
        label.to_uppercase(),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )))
    .alignment(Alignment::Center)
    .block(Block::default().borders(Borders::ALL));

    frame.render_widget(title, area);
}

fn draw_timer(frame: &mut Frame, area: Rect, ui: &UiState) {
    let remaining = ui.core.timer.remaining;
    let time_text = format!("{:02}:{:02}", remaining.as_secs() / 60, remaining.as_secs() % 60);
    let color = match ui.core.timer.status {
        TimerStatus::Running => Color::White,
        TimerStatus::Paused => Color::Yellow,
        TimerStatus::Idle => Color::DarkGray,
    };

    let timer = Paragraph::new(time_text)
        .alignment(Alignment::Center)
        .style(Style::default().fg(color).add_modifier(Modifier::BOLD))
        .block(Block::default().borders(Borders::ALL).title(" tempo "));

    frame.render_widget(timer, area);
}

fn draw_now_playing(
    frame: &mut Frame,
    area: Rect,
    now_playing: &crate::events::NowPlaying,
) {
    let artist_text = if now_playing.artists.is_empty() {
        String::new()
    } else {
        format!(" — {}", now_playing.artists.join(", "))
    };
    let progress = format_secs(now_playing.progress.as_secs());
    let duration = format_secs(now_playing.duration.as_secs());

    let line = Line::from(vec![
        Span::raw(format!("{}{}", now_playing.title, artist_text)),
        Span::raw(format!("  [{progress}/{duration}]")),
    ]);
    let paragraph = Paragraph::new(line)
        .alignment(Alignment::Center)
        .style(Style::default().fg(Color::Blue))
        .block(Block::default().borders(Borders::ALL).title(" tocando "));

    frame.render_widget(paragraph, area);
}

fn draw_footer(frame: &mut Frame, area: Rect, ui: &UiState) {
    let mut lines = vec![Line::from(Span::styled(
        " [p] iniciar/pausar  [s] pular  [r] resetar  [d] dispositivos  [l] playlists  [q] sair ",
        Style::default().fg(Color::Cyan),
    ))];

    if let Some((message, when)) = &ui.notification {
        if when.elapsed() < Duration::from_secs(3) {
            lines.push(Line::from(Span::styled(
                format!(" {message} "),
                Style::default().fg(Color::Magenta),
            )));
        }
    }

    let footer = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL));

    frame.render_widget(footer, area);
}

fn draw_error_popup(frame: &mut Frame, area: Rect, message: &str) {
    let width = (area.width * 3 / 5).max(20).min(area.width);
    let height = 5.min(area.height);
    let popup_area = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };

    frame.render_widget(Clear, popup_area);

    let popup = Paragraph::new(message.to_string())
        .block(
            Block::default()
                .title(" Erro (Esc para fechar) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Red)),
        )
        .style(Style::default().fg(Color::Red))
        .alignment(Alignment::Center)
        .wrap(ratatui::widgets::Wrap { trim: true });

    frame.render_widget(popup, popup_area);
}

fn format_secs(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

