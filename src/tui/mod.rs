use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph},
};
use tokio::sync::broadcast;

use crate::{
    core::CoreHandle,
    events::{CoreCommand, CoreEvent, CoreState, Phase, PlaylistInfo, TimerDurations, TimerStatus},
    updater::{UpdateState, UpdaterHandle},
};

#[derive(Clone)]
enum Overlay {
    Device {
        selected: usize,
    },
    PlaylistPhase {
        selected: usize,
    },
    Playlist {
        phase: Phase,
        selected: usize,
    },
    TimerSettings {
        selected: usize,
        durations: TimerDurations,
    },
}

#[derive(Default)]
struct UiState {
    core: CoreState,
    update: UpdateState,
    overlay: Option<Overlay>,
    notification: Option<(String, Instant)>,
    error_popup: Option<String>,
}

/// Inicia a TUI. Toda comunicação com a aplicação acontece pelo CoreHandle.
pub async fn run(core: CoreHandle, updater: UpdaterHandle) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, core, updater).await;
    ratatui::restore();
    result
}

async fn run_loop(
    terminal: &mut ratatui::DefaultTerminal,
    core: CoreHandle,
    updater: UpdaterHandle,
) -> io::Result<()> {
    let mut state_rx = core.subscribe_state();
    let mut event_rx = core.subscribe_events();
    let mut update_rx = updater.subscribe();

    let mut ui = UiState {
        core: state_rx.borrow().clone(),
        update: update_rx.borrow().clone(),
        ..UiState::default()
    };

    let mut updates_open = true;

    let mut redraw = tokio::time::interval(Duration::from_millis(30));
    redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            changed = state_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                ui.core = state_rx.borrow_and_update().clone();
                normalize_overlay_selection(&mut ui);
            }

            event = event_rx.recv() => {
                match event {
                    Ok(event) => handle_core_event(event, &mut ui),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        ui.notification = Some((
                            format!("A TUI perdeu {skipped} eventos intermediários"),
                            Instant::now(),
                        ));
                        ui.core = core.state();
                        normalize_overlay_selection(&mut ui);
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }

            changed = update_rx.changed(), if updates_open => {
                if changed.is_err() {
                    updates_open = false;
                } else {
                    ui.update = update_rx.borrow_and_update().clone();
                }
            }

            _ = redraw.tick() => {
                if handle_terminal_events(&core, &updater, &mut ui)? {
                    break;
                }
            }
        }

        terminal.draw(|frame| draw(frame, &ui))?;
    }

    Ok(())
}

fn handle_terminal_events(
    core: &CoreHandle,
    updater: &UpdaterHandle,
    ui: &mut UiState,
) -> io::Result<bool> {
    while event::poll(Duration::ZERO)? {
        let Event::Key(key) = event::read()? else {
            continue;
        };

        if key.kind != KeyEventKind::Press {
            continue;
        }

        if matches!(key.code, KeyCode::Char('q' | 'Q'))
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            return Ok(true);
        }

        if ui.overlay.is_some() {
            handle_overlay_key(core, ui, key.code);
            continue;
        }

        match key.code {
            KeyCode::Esc => ui.error_popup = None,

            KeyCode::Char('u' | 'U') if ui.update.can_install() => {
                updater.request_install();
            }

            KeyCode::Char('x' | 'X') if ui.update.can_dismiss() => {
                updater.dismiss();
            }

            KeyCode::Char('p' | 'P') => {
                let command = match ui.core.timer.status {
                    TimerStatus::Idle => CoreCommand::StartTimer,
                    TimerStatus::Running => CoreCommand::PauseTimer,
                    TimerStatus::Paused => CoreCommand::ResumeTimer,
                };
                send_command(core, command, ui);
            }
            KeyCode::Char('s' | 'S') => {
                send_command(core, CoreCommand::SkipPhase, ui);
            }
            KeyCode::Char('r' | 'R') => {
                send_command(core, CoreCommand::ResetTimer, ui);
            }
            KeyCode::Char('d' | 'D') => open_device_picker(core, ui),
            KeyCode::Char('l' | 'L') => open_playlist_phase_picker(core, ui),
            KeyCode::Char('t' | 'T') => open_timer_settings(ui),
            _ => {}
        }
    }

    Ok(false)
}

fn handle_overlay_key(core: &CoreHandle, ui: &mut UiState, key: KeyCode) {
    match key {
        KeyCode::Esc => {
            ui.overlay = None;
            return;
        }
        KeyCode::Char('r' | 'R') => {
            let command = match ui.overlay.as_ref() {
                Some(Overlay::Device { .. }) => Some(CoreCommand::RefreshDevices),
                Some(Overlay::PlaylistPhase { .. } | Overlay::Playlist { .. }) => {
                    Some(CoreCommand::RefreshPlaylists)
                }
                Some(Overlay::TimerSettings { .. }) | None => None,
            };
            if let Some(command) = command {
                send_command(core, command, ui);
            }
            return;
        }
        KeyCode::Enter => {
            confirm_overlay(core, ui);
            return;
        }
        _ => {}
    }

    let Some(overlay) = ui.overlay.as_mut() else {
        return;
    };

    if let Overlay::TimerSettings {
        selected,
        durations,
    } = overlay
    {
        let adjustment = match key {
            KeyCode::Left => Some(-1),
            KeyCode::Right => Some(1),
            KeyCode::Char('-' | '_') => Some(-5),
            KeyCode::Char('+' | '=') => Some(5),
            _ => None,
        };

        if key == KeyCode::Char('r') {
            *durations = TimerDurations::default();
        }

        if let Some(adjustment) = adjustment {
            adjust_timer_duration(durations, *selected, adjustment);
            return;
        }
    }

    let (selected, item_count) = match overlay {
        Overlay::Device { selected } => (
            *selected,
            if ui.core.devices.is_empty() && ui.core.devices_loading {
                0
            } else {
                ui.core.devices.len()
            },
        ),
        Overlay::PlaylistPhase { selected } | Overlay::TimerSettings { selected, .. } => {
            (*selected, 3)
        }
        Overlay::Playlist { selected, .. } => (
            *selected,
            if ui.core.playlists.is_empty() && ui.core.playlists_loading {
                0
            } else {
                ui.core.playlists.len() + 1
            },
        ),
    };

    if item_count == 0 {
        return;
    }

    let next = match key {
        KeyCode::Down | KeyCode::Char('j') => (selected + 1) % item_count,
        KeyCode::Up | KeyCode::Char('k') => {
            if selected == 0 {
                item_count - 1
            } else {
                selected - 1
            }
        }
        _ => return,
    };

    match overlay {
        Overlay::Device { selected }
        | Overlay::PlaylistPhase { selected }
        | Overlay::Playlist { selected, .. }
        | Overlay::TimerSettings { selected, .. } => *selected = next,
    }
}

fn open_device_picker(core: &CoreHandle, ui: &mut UiState) {
    send_command(core, CoreCommand::RefreshDevices, ui);
    let selected = ui
        .core
        .devices
        .iter()
        .position(|device| Some(device.id.as_str()) == ui.core.default_device_id.as_deref())
        .unwrap_or(0);
    ui.overlay = Some(Overlay::Device { selected });
}

fn open_playlist_phase_picker(core: &CoreHandle, ui: &mut UiState) {
    send_command(core, CoreCommand::RefreshPlaylists, ui);
    ui.overlay = Some(Overlay::PlaylistPhase { selected: 0 });
}

fn open_timer_settings(ui: &mut UiState) {
    ui.overlay = Some(Overlay::TimerSettings {
        selected: 0,
        durations: ui.core.timer_durations,
    });
}

fn adjust_timer_duration(durations: &mut TimerDurations, selected: usize, delta: i16) {
    let value = match selected {
        1 => &mut durations.short_break_minutes,
        2 => &mut durations.long_break_minutes,
        _ => &mut durations.work_minutes,
    };

    *value = u8::try_from((i32::from(*value) + i32::from(delta)).clamp(
        i32::from(TimerDurations::MIN_MINUTES),
        i32::from(TimerDurations::MAX_MINUTES),
    ))
    .expect("clamped value must fit in u8");
}

fn confirm_overlay(core: &CoreHandle, ui: &mut UiState) {
    match ui.overlay.clone() {
        Some(Overlay::Device { selected }) => {
            let device = ui
                .core
                .devices
                .get(selected)
                .map(|device| (device.id.clone(), device.name.clone()));

            if let Some((id, name)) = device {
                send_command(core, CoreCommand::SetDefaultDevice { id }, ui);
                ui.notification =
                    Some((format!("Dispositivo selecionado: {name}"), Instant::now()));
                ui.overlay = None;
            }
        }
        Some(Overlay::PlaylistPhase { selected }) => {
            let phase = phase_from_index(selected);
            let selected_playlist = ui
                .core
                .phase_playlists
                .get(phase)
                .and_then(|uri| {
                    ui.core
                        .playlists
                        .iter()
                        .position(|playlist| playlist.uri == uri)
                })
                .map_or(0, |index| index + 1);

            send_command(core, CoreCommand::RefreshPlaylists, ui);
            ui.overlay = Some(Overlay::Playlist {
                phase,
                selected: selected_playlist,
            });
        }
        Some(Overlay::Playlist { phase, selected }) => {
            if ui.core.playlists.is_empty() && ui.core.playlists_loading {
                return;
            }

            let playlist_uri = if selected == 0 {
                None
            } else {
                ui.core
                    .playlists
                    .get(selected - 1)
                    .map(|playlist| playlist.uri.clone())
            };

            if selected == 0 || playlist_uri.is_some() {
                let playlist_name = playlist_uri.as_deref().and_then(|uri| {
                    ui.core
                        .playlists
                        .iter()
                        .find(|playlist| playlist.uri == uri)
                        .map(|playlist| playlist.name.clone())
                });

                send_command(
                    core,
                    CoreCommand::SetPlaylistForPhase {
                        phase,
                        playlist_uri,
                    },
                    ui,
                );

                let description = playlist_name.unwrap_or_else(|| "nenhuma playlist".into());
                ui.notification =
                    Some((format!("{}: {description}", phase.label()), Instant::now()));
                ui.overlay = None;
            }
        }
        Some(Overlay::TimerSettings { durations, .. }) => {
            let changed = ui.core.timer_durations != durations;
            send_command(core, CoreCommand::SetTimerDurations { durations }, ui);
            let message = if changed {
                "Tempos salvos; o timer será reiniciado"
            } else {
                "Os tempos não foram alterados"
            };
            ui.notification = Some((message.into(), Instant::now()));
            ui.overlay = None;
        }
        None => {}
    }
}

fn normalize_overlay_selection(ui: &mut UiState) {
    let Some(overlay) = ui.overlay.as_mut() else {
        return;
    };

    let (selected, count) = match overlay {
        Overlay::Device { selected } => (
            selected,
            if ui.core.devices.is_empty() && ui.core.devices_loading {
                0
            } else {
                ui.core.devices.len()
            },
        ),
        Overlay::PlaylistPhase { selected } => (selected, 3),
        Overlay::Playlist { selected, .. } => (
            selected,
            if ui.core.playlists.is_empty() && ui.core.playlists_loading {
                0
            } else {
                ui.core.playlists.len() + 1
            },
        ),
        Overlay::TimerSettings { selected, .. } => (selected, 3),
    };

    if count == 0 {
        *selected = 0;
    } else {
        *selected = (*selected).min(count - 1);
    }
}

fn phase_from_index(index: usize) -> Phase {
    match index {
        1 => Phase::ShortBreak,
        2 => Phase::LongBreak,
        _ => Phase::Work,
    }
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
        Constraint::Length(ui.update.banner_height()),
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(5),
        Constraint::Length(now_playing_height),
        Constraint::Length(3),
    ])
    .split(area);

    if ui.update.banner_height() > 0 {
        draw_update_banner(frame, chunks[0], ui);
    }

    draw_phase(frame, chunks[1], ui);
    draw_timer(frame, chunks[2], ui);
    draw_configuration(frame, chunks[3], ui);

    if let Some(now_playing) = &ui.core.now_playing {
        draw_now_playing(frame, chunks[4], now_playing);
    }

    draw_footer(frame, chunks[5], ui);

    if let Some(overlay) = &ui.overlay {
        draw_overlay(frame, area, ui, overlay);
    }

    if let Some(message) = &ui.error_popup {
        draw_error_popup(frame, area, message);
    }
}

fn draw_phase(frame: &mut Frame, area: Rect, ui: &UiState) {
    let color = match ui.core.timer.status {
        TimerStatus::Running => Color::Green,
        TimerStatus::Paused => Color::Yellow,
        TimerStatus::Idle => Color::DarkGray,
    };

    let title = Paragraph::new(Line::from(Span::styled(
        ui.core.timer.phase.label().to_uppercase(),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )))
    .alignment(Alignment::Center)
    .block(Block::default().borders(Borders::ALL));

    frame.render_widget(title, area);
}

fn draw_timer(frame: &mut Frame, area: Rect, ui: &UiState) {
    let remaining = ui.core.timer.remaining;
    let time_text = format!(
        "{:02}:{:02}",
        remaining.as_secs() / 60,
        remaining.as_secs() % 60
    );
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

fn draw_configuration(frame: &mut Frame, area: Rect, ui: &UiState) {
    let device_name = ui
        .core
        .default_device_id
        .as_deref()
        .and_then(|id| ui.core.devices.iter().find(|device| device.id == id))
        .map(|device| device.name.as_str())
        .unwrap_or("Dispositivo ativo");

    let work = playlist_name(ui, Phase::Work);
    let short_break = playlist_name(ui, Phase::ShortBreak);
    let long_break = playlist_name(ui, Phase::LongBreak);

    let lines = vec![
        Line::from(vec![
            Span::styled(
                "Dispositivo: ",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(device_name),
        ]),
        Line::from(vec![
            Span::styled("Playlists: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!(
                "Trabalho: {work} | Curta: {short_break} | Longa: {long_break}"
            )),
        ]),
        Line::from(vec![
            Span::styled("Tempos: ", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!(
                "Trabalho: {} min | Curta: {} min | Longa: {} min",
                ui.core.timer_durations.work_minutes,
                ui.core.timer_durations.short_break_minutes,
                ui.core.timer_durations.long_break_minutes,
            )),
        ]),
    ];

    let paragraph = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" configuração "),
        )
        .wrap(ratatui::widgets::Wrap { trim: true });

    frame.render_widget(paragraph, area);
}

fn draw_update_banner(frame: &mut Frame, area: Rect, ui: &UiState) {
    let (message, color) = match &ui.update {
        UpdateState::Hidden => return,

        UpdateState::Available => (
            "Atualização disponível — [u] instalar  [x] dispensar".to_string(),
            Color::Yellow,
        ),

        UpdateState::Installing => (
            "Baixando e instalando atualização...".to_string(),
            Color::Cyan,
        ),

        UpdateState::Installed => (
            "Atualização instalada. Encerre e abra o Pomotify novamente.".to_string(),
            Color::Green,
        ),

        UpdateState::Failed(error) => (
            format!("Falha na atualização: {error} — [x] dispensar"),
            Color::Red,
        ),
    };

    let paragraph = Paragraph::new(message)
        .alignment(Alignment::Center)
        .style(Style::default().fg(color).add_modifier(Modifier::BOLD))
        .wrap(ratatui::widgets::Wrap { trim: true });

    frame.render_widget(paragraph, area);
}

fn playlist_name(ui: &UiState, phase: Phase) -> String {
    match ui.core.phase_playlists.get(phase) {
        Some(uri) => ui
            .core
            .playlists
            .iter()
            .find(|playlist| playlist.uri == uri)
            .map_or_else(
                || "Playlist indisponível".into(),
                |playlist| playlist.name.clone(),
            ),
        None => "—".into(),
    }
}

fn draw_now_playing(frame: &mut Frame, area: Rect, now_playing: &crate::events::NowPlaying) {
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
        " [p] iniciar/pausar  [s] pular  [r] resetar  [d] dispositivo  [l] playlists  [t] tempos  [q] sair ",
        Style::default().fg(Color::Cyan),
    ))];

    if let Some((message, when)) = &ui.notification
        && when.elapsed() < Duration::from_secs(3)
    {
        lines.push(Line::from(Span::styled(
            format!(" {message} "),
            Style::default().fg(Color::Magenta),
        )));
    }

    let footer = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL));

    frame.render_widget(footer, area);
}

fn draw_overlay(frame: &mut Frame, area: Rect, ui: &UiState, overlay: &Overlay) {
    if let Overlay::TimerSettings {
        selected,
        durations,
    } = overlay
    {
        draw_timer_settings_overlay(frame, area, *selected, *durations);
        return;
    }

    let popup_area = centered_rect(70, 75, area);
    frame.render_widget(Clear, popup_area);

    let (title, items, selected) = match overlay {
        Overlay::Device { selected } => {
            let items = if ui.core.devices.is_empty() && ui.core.devices_loading {
                vec![ListItem::new("Carregando dispositivos do Spotify...")]
            } else if ui.core.devices.is_empty() {
                vec![ListItem::new(
                    "Nenhum dispositivo encontrado. Pressione 'r' para atualizar.",
                )]
            } else {
                ui.core
                    .devices
                    .iter()
                    .map(|device| {
                        let active = if device.is_active { " • ativo" } else { "" };
                        let volume = device
                            .volume
                            .map(|volume| format!(" • {volume}%"))
                            .unwrap_or_default();
                        let current =
                            if Some(device.id.as_str()) == ui.core.default_device_id.as_deref() {
                                " ✓ padrão"
                            } else {
                                ""
                            };
                        ListItem::new(format!(
                            "{} ({}){active}{volume}{current}",
                            device.name, device.kind
                        ))
                    })
                    .collect()
            };
            (
                "Dispositivo  |  ↑/↓ ou j/k: mover  Enter: escolher  Esc: voltar  r: atualizar",
                items,
                *selected,
            )
        }
        Overlay::PlaylistPhase { selected } => {
            let phases = [Phase::Work, Phase::ShortBreak, Phase::LongBreak];
            let items = phases
                .iter()
                .map(|phase| {
                    let current = playlist_name(ui, *phase);
                    ListItem::new(format!("{}  —  {current}", phase.label()))
                })
                .collect();
            (
                "Fase  |  ↑/↓ ou j/k: mover  Enter: continuar  Esc: voltar",
                items,
                *selected,
            )
        }
        Overlay::Playlist { phase, selected } => {
            let items = if ui.core.playlists.is_empty() && ui.core.playlists_loading {
                vec![ListItem::new("Carregando playlists do Spotify...")]
            } else {
                let mut items = vec![ListItem::new("— Nenhuma playlist —")];
                items.extend(ui.core.playlists.iter().map(playlist_list_item));
                items
            };
            (
                match phase {
                    Phase::Work => {
                        "Trabalho  |  ↑/↓ ou j/k: mover  Enter: selecionar  Esc: voltar  r: atualizar"
                    }
                    Phase::ShortBreak => {
                        "Pausa Curta  |  ↑/↓ ou j/k: mover  Enter: selecionar  Esc: voltar  r: atualizar"
                    }
                    Phase::LongBreak => {
                        "Pausa Longa  |  ↑/↓ ou j/k: mover  Enter: selecionar  Esc: voltar  r: atualizar"
                    }
                },
                items,
                *selected,
            )
        }
        Overlay::TimerSettings { .. } => return,
    };

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("› ");

    let mut list_state = ListState::default();
    let can_select = match overlay {
        Overlay::Device { .. } => !ui.core.devices.is_empty() || !ui.core.devices_loading,
        Overlay::PlaylistPhase { .. } => true,
        Overlay::Playlist { .. } => !ui.core.playlists.is_empty() || !ui.core.playlists_loading,
        Overlay::TimerSettings { .. } => true,
    };
    if can_select {
        list_state.select(Some(selected));
    }

    frame.render_stateful_widget(list, popup_area, &mut list_state);
}

fn draw_timer_settings_overlay(
    frame: &mut Frame,
    area: Rect,
    selected: usize,
    durations: TimerDurations,
) {
    let popup_area = centered_rect(72, 55, area);
    frame.render_widget(Clear, popup_area);

    let chunks = Layout::vertical([Constraint::Min(4), Constraint::Length(3)]).split(popup_area);
    let items = vec![
        ListItem::new(format!("Trabalho       {} min", durations.work_minutes)),
        ListItem::new(format!(
            "Pausa curta    {} min",
            durations.short_break_minutes
        )),
        ListItem::new(format!(
            "Pausa longa    {} min",
            durations.long_break_minutes
        )),
    ];
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Tempos do timer (minutos) "),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("› ");
    let mut list_state = ListState::default();
    list_state.select(Some(selected));
    frame.render_stateful_widget(list, chunks[0], &mut list_state);

    let instructions = Paragraph::new(
        "↑/↓: mover  ←/→: ±1 min  +/-: ±5 min  r: resetar  Enter: salvar  Esc: cancelar",
    )
    .alignment(Alignment::Center)
    .block(Block::default().borders(Borders::ALL));
    frame.render_widget(instructions, chunks[1]);
}

fn playlist_list_item(playlist: &PlaylistInfo) -> ListItem<'static> {
    let owner = playlist
        .owner
        .as_deref()
        .map(|owner| format!(" — {owner}"))
        .unwrap_or_default();
    let tracks = playlist
        .track_count
        .map(|count| format!(" — {count} faixas"))
        .unwrap_or_default();

    ListItem::new(format!("{}{owner}{tracks}", playlist.name))
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(vertical[1])[1]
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
