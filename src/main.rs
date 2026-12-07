use std::io;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{
    layout::{Alignment, Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use tokio::sync::mpsc::UnboundedSender;
use trata::trata;

use std::sync::Arc;

use rspotify::{prelude::*, scopes, AuthCodePkceSpotify, Credentials, OAuth};

// ---------- Estado global ----------
//
// Precisa ser acessível pelas funções de callback, que são `fn` pointers
// (não capturam nada). `OnceLock` permite inicialização única sem `unsafe`.

#[derive(Clone, Default)]
struct NowPlaying {
    title: String,
    progress: Duration,
    duration: Duration,
}

#[derive(Default)]
struct UiState {
    remaining: Duration,
    mode_label: String,
    running: bool,
    notification: Option<(String, Instant)>,
    now_playing: Option<NowPlaying>,
    error_popup: Option<String>,
}

struct SpotifyClient {
    spotify: AuthCodePkceSpotify,
}

static STATE: OnceLock<Mutex<UiState>> = OnceLock::new();
static SIGNAL_TX: OnceLock<UnboundedSender<TimerSignal>> = OnceLock::new();

fn state() -> &'static Mutex<UiState> {
    STATE.get().expect("STATE não inicializado")
}

// -- spotify

async fn init_spotify(config: rspotify::Config) -> AuthCodePkceSpotify {

    let creds = Credentials::from_env().unwrap();
    let oauth = OAuth::from_env(scopes!(
        "user-read-playback-state",
        "user-modify-playback-state",
        "playlist-read-private",
        "playlist-read-collaborative"
    )).unwrap();

    let mut spotify = AuthCodePkceSpotify::with_config(creds.clone(), oauth.clone(), config);

    let url = spotify.get_authorize_url(None).unwrap();
    spotify.prompt_for_token(&url).await.unwrap();

    spotify
}

async fn track_now_playing(client: Arc<SpotifyClient>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;

        let np = match client.spotify.current_playback(None, None::<Vec<_>>).await {
            Ok(Some(ctx)) => {
                let progress = ctx
                    .progress
                    .map(|d| Duration::from_millis(d.num_milliseconds().max(0) as u64))
                    .unwrap_or(Duration::ZERO);

                match ctx.item {
                    Some(rspotify::model::PlayableItem::Track(t)) => Some(NowPlaying {
                        title: t.name,
                        progress,
                        duration: Duration::from_millis(
                            t.duration.num_milliseconds().max(0) as u64,
                        ),
                    }),
                    Some(rspotify::model::PlayableItem::Episode(e)) => Some(NowPlaying {
                        title: e.name,
                        progress,
                        duration: Duration::from_millis(
                            e.duration.num_milliseconds().max(0) as u64,
                        ),
                    }),
                    // Fallback: rspotify cai aqui quando a deserialização de
                    // Track/Episode falha (schema novo da API). Extraímos o
                    // mínimo necessário do JSON bruto.
                    Some(rspotify::model::PlayableItem::Unknown(v)) => {
                        let title = v
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("(sem nome)")
                            .to_string();
                        let dur_ms = v
                            .get("duration_ms")
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0);
                        Some(NowPlaying {
                            title,
                            progress,
                            duration: Duration::from_millis(dur_ms),
                        })
                    }
                    None => Some(NowPlaying {
                        title: "(sem item)".into(),
                        progress: Duration::ZERO,
                        duration: Duration::ZERO,
                    }),
                }
            }
            Ok(None) => Some(NowPlaying {
                title: "Nada tocando".into(),
                progress: Duration::ZERO,
                duration: Duration::ZERO,
            }),
            Err(e) => Some(NowPlaying {
                title: format!("Erro: {e}"),
                progress: Duration::ZERO,
                duration: Duration::ZERO,
            }),
        };

        if let Ok(mut s) = state().lock() {
            s.now_playing = np;
        }
    }
}

// ----- event

#[derive(Debug, Clone)]
enum TimerSignal {
    SectionEnded(trata::TimerMode),
}

// ---------- Callbacks (fn pointers) ----------

fn mode_label(mode: &trata::TimerMode) -> String {
    let dbg = format!("{mode:?}");
    match dbg.as_str() {
        "Work" => "TRABALHO".into(),
        "ShortBreak" => "PAUSA CURTA".into(),
        "LongBreak" => "PAUSA LONGA".into(),
        _ => dbg,
    }
}

fn count_down(remaining: Duration, mode: &trata::TimerMode, running: bool) {
    if let Ok(mut s) = state().lock() {
        s.remaining = remaining;
        s.mode_label = mode_label(mode);
        s.running = running;
    }
}

fn rest(mode: &trata::TimerMode) {
    if let Ok(mut s) = state().lock() {
        s.notification = Some((format!("{} terminou", mode_label(mode)), Instant::now()));
    }

    if let Some(tx) = SIGNAL_TX.get() {
        let _ = tx.send(TimerSignal::SectionEnded(mode.clone()));
        // send não bloqueia: unbounded_channel nunca enche.
    }
}

// ---------- Desenho ----------

fn draw(f: &mut Frame, state: &UiState) {
    let area = f.area();

    // Altura dinâmica: só reserva espaço para "tocando" se houver música.
    let np_height = if state.now_playing.is_some() { 3 } else { 0 };

    let chunks = Layout::vertical([
        Constraint::Length(3),         // 0: título do modo
        Constraint::Min(5),            // 1: tempo grande
        Constraint::Length(np_height), // 2: tocando (colapsa se vazio)
        Constraint::Length(3),         // 3: footer
    ])
    .split(area);

    // ---------- 0: título do modo ----------
    let title_color = if state.running { Color::Green } else { Color::Yellow };
    let title = Paragraph::new(Line::from(Span::styled(
        state.mode_label.clone(),
        Style::default().fg(title_color).add_modifier(Modifier::BOLD),
    )))
    .alignment(Alignment::Center)
    .block(Block::default().borders(Borders::ALL));
    f.render_widget(title, chunks[0]);

    // ---------- 1: tempo grande ----------
    let secs = state.remaining.as_secs();
    let time_text = format!("{:02}:{:02}", secs / 60, secs % 60);
    let time_color = if state.running { Color::White } else { Color::DarkGray };
    let time = Paragraph::new(time_text)
        .alignment(Alignment::Center)
        .style(Style::default().fg(time_color).add_modifier(Modifier::BOLD))
        .block(Block::default().borders(Borders::ALL).title(" tempo "));
    f.render_widget(time, chunks[1]);

    // ---------- 2: tocando agora (opcional) ----------
    if let Some(np) = &state.now_playing {
        let elapsed = format_secs(np.progress.as_secs());
        let total = format_secs(np.duration.as_secs());
        let line = Line::from(vec![
            Span::raw(&np.title),
            Span::raw(format!("  [{elapsed}/{total}]")),
        ]);
        let para = Paragraph::new(line)
            .alignment(Alignment::Center)
            .style(Style::default().fg(Color::Blue))
            .block(Block::default().borders(Borders::ALL).title(" tocando "));
        f.render_widget(para, chunks[2]);
    }

    // ---------- 3: footer ----------
    let mut footer_lines = vec![Line::from(Span::styled(
        " [p] pausar  [s] pular  [q] sair ",
        Style::default().fg(Color::Cyan),
    ))];
    if let Some((msg, when)) = &state.notification {
        if when.elapsed() < Duration::from_secs(2) {
            footer_lines.push(Line::from(Span::styled(
                format!(" {msg} "),
                Style::default().fg(Color::Magenta),
            )));
        }
    }
    let footer = Paragraph::new(footer_lines)
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL));
    f.render_widget(footer, chunks[3]);

    // ---------- Popup de erro (se houver) ----------
    if let Some(msg) = &state.error_popup {
        let popup_area = ratatui::layout::Rect {
            x: area.x + area.width.saturating_sub(area.width * 60 / 100) / 2,
            y: area.y + area.height.saturating_sub(area.height * 20 / 100) / 2,
            width: area.width * 60 / 100,
            height: area.height * 20 / 100,
        };

        // Limpa a área para o popup não ficar "transparente".
        f.render_widget(ratatui::widgets::Clear, popup_area);

        let popup = Paragraph::new(msg.clone())
            .block(
                Block::default()
                    .title(" Erro ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Red)),
            )
            .style(Style::default().fg(Color::Red))
            .alignment(Alignment::Center);

        f.render_widget(popup, popup_area);
    }
}

// ---------- handle spotify signals ----------

async fn handle_signals(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<TimerSignal>,
    client: Arc<SpotifyClient>,
) {
    let device_id = Some("27928c7533b94d117b68f6034f94edf714d18756");

    while let Some(TimerSignal::SectionEnded(timer_mode)) = rx.recv().await {
        let result = match timer_mode {
            trata::TimerMode::Work => client.spotify.resume_playback(device_id, None).await,
            _ => client.spotify.pause_playback(device_id).await,
        };
        if let Err(e) = result {
            if let Ok(mut s) = state().lock() {
                s.error_popup = Some(format!("Spotify: {e}"));
            }
        }
    }
}

// ---------- Main ----------

#[tokio::main]
async fn main() -> io::Result<()> {
    env_logger::init();

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    SIGNAL_TX.set(tx).ok();

    STATE.set(Mutex::new(UiState::default())).ok();

    let spotify_config = rspotify::Config {
        token_cached: true,
        ..Default::default()
    };

    let spotify = init_spotify(spotify_config).await;
    let client = SpotifyClient { spotify };

    let devices = client.spotify.device().await.unwrap();
    for d in devices {
        println!("{} (ID: {:?})", d.name, d.id);
    }
    
    let client = Arc::new(client);
    tokio::spawn(track_now_playing(client.clone()));
    tokio::spawn(handle_signals(rx, client.clone()));



    let timer_config = trata::Config {
        work_length_minutes: 1,
        short_break_length_minutes: 1,
        long_break_length_minutes: 1,
        has_long_break: true,
        timer_mode_will_rollover: false,
        work_sessions_before_long_break: 2,
    };

    // Passa fn pointers diretamente — sem closures.
    let mut timer = trata::TrataTimer::new(&timer_config, count_down, rest);
    timer.start_timer();

    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, &mut timer);
    ratatui::restore();

    result
}

fn format_secs(s: u64) -> String {
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn run_loop(
    terminal: &mut ratatui::DefaultTerminal,
    timer: &mut trata::TrataTimer,
) -> io::Result<()> {
    loop {
        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Esc => state().lock().unwrap().error_popup = None,
                        KeyCode::Char('q') | KeyCode::Char('Q') => break,
                        KeyCode::Char('p') | KeyCode::Char('P') => timer.play_pause_timer(),
                        KeyCode::Char('s') | KeyCode::Char('S') => {timer.end_section_early(); timer.start_timer();},
                        _ => {}
                    }
                }
            }
        }

        timer.pump_timer();

        terminal.draw(|f| {
            let guard = state().lock().unwrap();
            draw(f, &guard);
        })?;
    }
    Ok(())
}


// spotify

// use rspotify::{prelude::*, scopes, AuthCodePkceSpotify, Credentials, OAuth};

    // let config = rspotify::Config {
    //     token_cached: true,
    //     ..Default::default()
    // };

    // let creds = Credentials::from_env().unwrap();
    // let oauth = OAuth::from_env(scopes!("user-read-playback-state")).unwrap();

    // let mut spotify = AuthCodePkceSpotify::with_config(creds.clone(), oauth.clone(), config);

    // let url = spotify.get_authorize_url(None).unwrap();
    // spotify.prompt_for_token(&url).await.unwrap();

    // // Running the requests
    // let history = spotify.current_playback(None, None::<Vec<_>>).await;
    // println!("Response: {history:?}");

    // let devices = spotify.device().await.unwrap();
    // for d in devices {
    //     println!("{} (ID: {:?})", d.name, d.id);
    // }

    // spotify.resume_playback(Some("27928c7533b94d117b68f6034f94edf714d18756"), None).await.unwrap();


    /*
    let oauth = OAuth::from_env(scopes!(
    "user-read-playback-state",
    "user-modify-playback-state",
    "playlist-read-private",
    "playlist-read-collaborative"
)).unwrap();
    
     */