use std::{collections::VecDeque, time::Duration};

use tokio::sync::{broadcast, mpsc, oneshot, watch};
use trata::trata;

use crate::events::{
    CoreCommand, CoreEvent, CoreOperation, CoreState, DeviceInfo, NowPlaying, Phase, PlaylistInfo,
    TimerDurations, TimerState,
};

mod automation;
mod settings;
mod spotify;
mod timer;

const COMMAND_CHANNEL_CAPACITY: usize = 32;
const SERVICE_CHANNEL_CAPACITY: usize = 32;
const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Configuração dos serviços que compõem o core.
pub struct CoreConfig {
    pub timer: trata::Config,
    pub spotify_poll_interval: Duration,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            timer: trata::Config {
                work_length_minutes: 25,
                short_break_length_minutes: 5,
                long_break_length_minutes: 15,
                has_long_break: true,
                timer_mode_will_rollover: false,
                work_sessions_before_long_break: 2,
            },
            spotify_poll_interval: Duration::from_secs(2),
        }
    }
}

/// Interface pública do core. GUI/TUI só precisam conhecer este handle e os
/// tipos públicos de `events.rs`.
#[derive(Clone)]
pub struct CoreHandle {
    command_tx: mpsc::Sender<CoreCommand>,
    state_rx: watch::Receiver<CoreState>,
    event_tx: broadcast::Sender<CoreEvent>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_complete_rx: watch::Receiver<bool>,
}

/// Inicializa Spotify, timer, roteamento de comandos e canais de eventos.
pub struct Core;

/// Mensagens internas enviadas pelos serviços ao agregador de estado.
pub(super) enum CoreUpdate {
    TimerState(TimerState),
    NowPlaying(Option<NowPlaying>),
    Devices(Vec<DeviceInfo>),
    DevicesLoading(bool),
    Playlists(Vec<PlaylistInfo>),
    PlaylistsLoading(bool),
    DefaultDevice(Option<String>),
    Event(CoreEvent),
    PausePlaybackForTimer,
    ResumePlaybackForTimer,
    ResetPlayback,
    InitialLoadComplete,
}

impl Core {
    /// Conecta ao Spotify e inicia os serviços em tarefas Tokio independentes.
    ///
    /// As preferências são carregadas antes da conexão, para que o worker do
    /// Spotify já conheça o dispositivo salvo quando receber os primeiros
    /// comandos de reprodução. IDs inválidos são reconciliados após a primeira
    /// consulta de dispositivos/playlists.
    pub async fn start(config: CoreConfig) -> Result<CoreHandle, String> {
        let settings = settings::SettingsStore::load();
        let timer_durations = settings.timer_durations();
        let mut timer_config = config.timer;
        timer_config.work_length_minutes = timer_durations.work_minutes;
        timer_config.short_break_length_minutes = timer_durations.short_break_minutes;
        timer_config.long_break_length_minutes = timer_durations.long_break_minutes;

        let initial_state = CoreState {
            default_device_id: settings.default_device_id(),
            phase_playlists: settings.phase_playlists(),
            timer_durations,
            ..CoreState::default()
        };

        let spotify =
            spotify::SpotifyService::connect(initial_state.default_device_id.clone()).await?;

        let (command_tx, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (state_tx, state_rx) = watch::channel(initial_state.clone());
        let (event_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (shutdown_complete_tx, shutdown_complete_rx) = watch::channel(false);

        let (update_tx, update_rx) = mpsc::unbounded_channel();
        let (automation_tx, automation_rx) = mpsc::channel(SERVICE_CHANNEL_CAPACITY);
        let (timer_command_tx, timer_command_rx) = mpsc::channel(SERVICE_CHANNEL_CAPACITY);
        let (spotify_command_tx, spotify_command_rx) = mpsc::channel(SERVICE_CHANNEL_CAPACITY);

        tokio::spawn(timer::run(
            timer_config,
            timer_command_rx,
            update_tx.clone(),
        ));

        tokio::spawn(spotify.run(config.spotify_poll_interval, spotify_command_rx, update_tx));

        tokio::spawn(automation::run(
            automation_rx,
            spotify_command_tx.clone(),
            event_tx.clone(),
            initial_state.phase_playlists.clone(),
        ));

        tokio::spawn(run_router(
            command_rx,
            timer_command_tx,
            spotify_command_tx,
            update_rx,
            automation_tx,
            state_tx,
            event_tx.clone(),
            initial_state,
            settings,
            shutdown_rx,
            shutdown_complete_tx,
        ));

        Ok(CoreHandle {
            command_tx,
            state_rx,
            event_tx,
            shutdown_tx,
            shutdown_complete_rx,
        })
    }
}

impl CoreHandle {
    /// Envia um comando, aguardando espaço na fila quando necessário.
    pub async fn send(
        &self,
        command: CoreCommand,
    ) -> Result<(), mpsc::error::SendError<CoreCommand>> {
        self.command_tx.send(command).await
    }

    /// Tenta enviar sem bloquear. Útil em callbacks síncronos de GUI.
    pub fn try_send(
        &self,
        command: CoreCommand,
    ) -> Result<(), mpsc::error::TrySendError<CoreCommand>> {
        self.command_tx.try_send(command)
    }

    /// Snapshot mais recente, sem aguardar uma alteração.
    pub fn state(&self) -> CoreState {
        self.state_rx.borrow().clone()
    }

    /// Receiver independente para acompanhar mudanças do estado atual.
    pub fn subscribe_state(&self) -> watch::Receiver<CoreState> {
        self.state_rx.clone()
    }

    /// Receiver para acontecimentos enviados depois da inscrição.
    pub fn subscribe_events(&self) -> broadcast::Receiver<CoreEvent> {
        self.event_tx.subscribe()
    }

    /// Encerra os serviços do core e solicita a pausa do playback do Spotify.
    /// É seguro chamar mais de uma vez; chamadas adicionais aguardam o mesmo
    /// encerramento.
    pub async fn shutdown(&self) {
        self.shutdown_tx.send_replace(true);

        let mut complete = self.shutdown_complete_rx.clone();
        while !*complete.borrow() {
            if complete.changed().await.is_err() {
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_router(
    mut command_rx: mpsc::Receiver<CoreCommand>,
    timer_tx: mpsc::Sender<timer::Command>,
    spotify_tx: mpsc::Sender<spotify::Command>,
    mut update_rx: mpsc::UnboundedReceiver<CoreUpdate>,
    automation_tx: mpsc::Sender<automation::Command>,
    state_tx: watch::Sender<CoreState>,
    event_tx: broadcast::Sender<CoreEvent>,
    mut state: CoreState,
    mut settings: settings::SettingsStore,
    mut shutdown_rx: watch::Receiver<bool>,
    shutdown_complete_tx: watch::Sender<bool>,
) {
    let mut updates_open = true;
    let mut spotify_initialized = false;
    let mut pending_timer_commands = VecDeque::new();

    loop {
        tokio::select! {
            command = command_rx.recv() => {
                let Some(command) = command else {
                    break;
                };

                handle_command(
                    command,
                    &timer_tx,
                    &spotify_tx,
                    &automation_tx,
                    &state_tx,
                    &event_tx,
                    &mut state,
                    &mut settings,
                    spotify_initialized,
                    &mut pending_timer_commands,
                ).await;
            }

            update = update_rx.recv(), if updates_open => {
                let Some(update) = update else {
                    updates_open = false;
                    continue;
                };

                handle_update(
                    update,
                    &timer_tx,
                    &automation_tx,
                    &state_tx,
                    &event_tx,
                    &mut state,
                    &mut settings,
                    &mut spotify_initialized,
                    &mut pending_timer_commands,
                ).await;
            }

            changed = shutdown_rx.changed() => {
                // Se todos os handles forem descartados sem uma chamada
                // explícita a shutdown(), também fazemos o encerramento limpo.
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    let (automation_reply_tx, automation_reply_rx) = oneshot::channel();
    if automation_tx
        .send(automation::Command::Shutdown {
            reply: automation_reply_tx,
        })
        .await
        .is_ok()
    {
        let _ = automation_reply_rx.await;
    }

    let (timer_reply_tx, timer_reply_rx) = oneshot::channel();
    if timer_tx
        .send(timer::Command::Shutdown {
            reply: timer_reply_tx,
        })
        .await
        .is_ok()
    {
        let _ = timer_reply_rx.await;
    }

    // O worker só confirma depois de tentar pausar a reprodução atual.
    let (spotify_reply_tx, spotify_reply_rx) = oneshot::channel();
    if spotify_tx
        .send(spotify::Command::Shutdown {
            reply: spotify_reply_tx,
        })
        .await
        .is_ok()
    {
        let _ = spotify_reply_rx.await;
    }

    shutdown_complete_tx.send_replace(true);
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn handle_command(
    command: CoreCommand,
    timer_tx: &mpsc::Sender<timer::Command>,
    spotify_tx: &mpsc::Sender<spotify::Command>,
    automation_tx: &mpsc::Sender<automation::Command>,
    state_tx: &watch::Sender<CoreState>,
    event_tx: &broadcast::Sender<CoreEvent>,
    state: &mut CoreState,
    settings: &mut settings::SettingsStore,
    spotify_initialized: bool,
    pending_timer_commands: &mut VecDeque<timer::Command>,
) {
    match command {
        CoreCommand::StartTimer => {
            handle_timer_command(
                timer::Command::Start,
                timer_tx,
                event_tx,
                spotify_initialized,
                pending_timer_commands,
            )
            .await;
        }
        CoreCommand::PauseTimer => {
            handle_timer_command(
                timer::Command::Pause,
                timer_tx,
                event_tx,
                spotify_initialized,
                pending_timer_commands,
            )
            .await;
        }
        CoreCommand::ResumeTimer => {
            handle_timer_command(
                timer::Command::Resume,
                timer_tx,
                event_tx,
                spotify_initialized,
                pending_timer_commands,
            )
            .await;
        }
        CoreCommand::SkipPhase => {
            handle_timer_command(
                timer::Command::SkipPhase,
                timer_tx,
                event_tx,
                spotify_initialized,
                pending_timer_commands,
            )
            .await;
        }
        CoreCommand::ResetTimer => {
            handle_timer_command(
                timer::Command::Reset,
                timer_tx,
                event_tx,
                spotify_initialized,
                pending_timer_commands,
            )
            .await;
        }
        CoreCommand::SetTimerDurations { durations } => {
            if !durations.is_valid() {
                publish_error(
                    event_tx,
                    CoreOperation::Timer,
                    format!(
                        "Os tempos devem estar entre {} e {} minutos",
                        TimerDurations::MIN_MINUTES,
                        TimerDurations::MAX_MINUTES
                    ),
                );
                return;
            }

            let changed = settings.set_timer_durations(durations);
            if changed {
                if let Err(error) = settings.save() {
                    publish_error(
                        event_tx,
                        CoreOperation::Timer,
                        format!("Não foi possível salvar os tempos do timer: {error}"),
                    );
                }

                state.timer_durations = settings.timer_durations();
                state_tx.send_replace(state.clone());

                if timer_tx
                    .send(timer::Command::Configure { durations })
                    .await
                    .is_err()
                {
                    publish_error(
                        event_tx,
                        CoreOperation::Timer,
                        "O serviço de timer foi encerrado".into(),
                    );
                }
            }
        }
        CoreCommand::PausePlayback { device_id } => {
            if spotify_tx
                .send(spotify::Command::PausePlayback { device_id })
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlayback,
                    "O serviço do Spotify foi encerrado".into(),
                );
            }
        }
        CoreCommand::ResumePlayback { device_id } => {
            if spotify_tx
                .send(spotify::Command::ResumePlayback { device_id })
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlayback,
                    "O serviço do Spotify foi encerrado".into(),
                );
            }
        }
        CoreCommand::PlayPlaylist { uri, device_id } => {
            if spotify_tx
                .send(spotify::Command::PlayPlaylist { uri, device_id })
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlayback,
                    "O serviço do Spotify foi encerrado".into(),
                );
            }
        }
        CoreCommand::RefreshDevices => {
            if spotify_tx
                .send(spotify::Command::RefreshDevices)
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyDevices,
                    "O serviço do Spotify foi encerrado".into(),
                );
            }
        }
        CoreCommand::RefreshPlaylists => {
            if spotify_tx
                .send(spotify::Command::RefreshPlaylists)
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlaylists,
                    "O serviço do Spotify foi encerrado".into(),
                );
            }
        }
        CoreCommand::SetDefaultDevice { id } => {
            if spotify_tx
                .send(spotify::Command::SetDefaultDevice { id })
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifySettings,
                    "O serviço do Spotify foi encerrado".into(),
                );
            }
        }
        CoreCommand::SetPlaylistForPhase {
            phase,
            playlist_uri,
        } => {
            if settings.set_playlist_for_phase(phase, playlist_uri.clone())
                && let Err(error) = settings.save()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifySettings,
                    format!("Não foi possível salvar as configurações: {error}"),
                );
            }

            state.phase_playlists = settings.phase_playlists();
            state_tx.send_replace(state.clone());

            if automation_tx
                .send(automation::Command::SetPlaylistForPhase {
                    phase,
                    playlist_uri,
                })
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifySettings,
                    "O serviço de automação foi encerrado".into(),
                );
            }
        }
    }
}

async fn handle_timer_command(
    command: timer::Command,
    timer_tx: &mpsc::Sender<timer::Command>,
    event_tx: &broadcast::Sender<CoreEvent>,
    spotify_initialized: bool,
    pending_timer_commands: &mut VecDeque<timer::Command>,
) {
    if spotify_initialized {
        if timer_tx.send(command).await.is_err() {
            publish_error(
                event_tx,
                CoreOperation::Timer,
                "O serviço de timer foi encerrado".into(),
            );
        }
    } else {
        pending_timer_commands.push_back(command);
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_update(
    update: CoreUpdate,
    timer_tx: &mpsc::Sender<timer::Command>,
    automation_tx: &mpsc::Sender<automation::Command>,
    state_tx: &watch::Sender<CoreState>,
    event_tx: &broadcast::Sender<CoreEvent>,
    state: &mut CoreState,
    settings: &mut settings::SettingsStore,
    spotify_initialized: &mut bool,
    pending_timer_commands: &mut VecDeque<timer::Command>,
) {
    match update {
        CoreUpdate::TimerState(timer) => {
            state.timer = timer;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::PausePlaybackForTimer => {
            if automation_tx
                .send(automation::Command::TimerPaused)
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlayback,
                    "O serviço de automação foi encerrado".into(),
                );
            }
        }
        CoreUpdate::ResumePlaybackForTimer => {
            if automation_tx
                .send(automation::Command::TimerResumed)
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlayback,
                    "O serviço de automação foi encerrado".into(),
                );
            }
        }
        CoreUpdate::ResetPlayback => {
            if automation_tx
                .send(automation::Command::TimerReset)
                .await
                .is_err()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifyPlayback,
                    "O serviço de automação foi encerrado".into(),
                );
            }
        }
        CoreUpdate::NowPlaying(now_playing) => {
            state.now_playing = now_playing;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::Devices(devices) => {
            state.devices = devices;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::DevicesLoading(loading) => {
            state.devices_loading = loading;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::Playlists(playlists) => {
            // Uma playlist apagada, privada ou que deixou de estar
            // acessível não deve permanecer selecionada para sempre.
            if settings.reconcile_playlists(&playlists) {
                if let Err(error) = settings.save() {
                    publish_error(
                        event_tx,
                        CoreOperation::SpotifySettings,
                        format!("Não foi possível salvar as configurações corrigidas: {error}"),
                    );
                }

                state.phase_playlists = settings.phase_playlists();
                for phase in [Phase::Work, Phase::ShortBreak, Phase::LongBreak] {
                    let playlist_uri = state.phase_playlists.get(phase).map(str::to_owned);
                    if automation_tx
                        .send(automation::Command::SetPlaylistForPhase {
                            phase,
                            playlist_uri,
                        })
                        .await
                        .is_err()
                    {
                        publish_error(
                            event_tx,
                            CoreOperation::SpotifySettings,
                            "O serviço de automação foi encerrado".into(),
                        );
                        break;
                    }
                }
            }

            state.playlists = playlists;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::PlaylistsLoading(loading) => {
            state.playlists_loading = loading;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::DefaultDevice(device_id) => {
            if settings.set_default_device(device_id.clone())
                && let Err(error) = settings.save()
            {
                publish_error(
                    event_tx,
                    CoreOperation::SpotifySettings,
                    format!("Não foi possível salvar o dispositivo padrão: {error}"),
                );
            }

            state.default_device_id = device_id;
            state_tx.send_replace(state.clone());
        }
        CoreUpdate::Event(event) => {
            handle_event_update(event, automation_tx, event_tx).await;
        }
        CoreUpdate::InitialLoadComplete => {
            *spotify_initialized = true;
            while let Some(command) = pending_timer_commands.pop_front() {
                if timer_tx.send(command).await.is_err() {
                    publish_error(
                        event_tx,
                        CoreOperation::Timer,
                        "O serviço de timer foi encerrado".into(),
                    );
                    pending_timer_commands.clear();
                    break;
                }
            }
        }
    }
}

async fn handle_event_update(
    event: CoreEvent,
    automation_tx: &mpsc::Sender<automation::Command>,
    event_tx: &broadcast::Sender<CoreEvent>,
) {
    // O router distribui os eventos. A integração entre
    // timer e Spotify fica em automation.rs.
    if automation_tx
        .send(automation::Command::Event(event.clone()))
        .await
        .is_err()
    {
        publish_error(
            event_tx,
            CoreOperation::SpotifyPlayback,
            "O serviço de automação foi encerrado".into(),
        );
    }
    let _ = event_tx.send(event);
}

fn publish_error(
    event_tx: &broadcast::Sender<CoreEvent>,
    operation: CoreOperation,
    message: String,
) {
    let _ = event_tx.send(CoreEvent::Error { operation, message });
}
