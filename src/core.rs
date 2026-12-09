use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};

use crate::events::{
    CoreCommand, CoreEvent, CoreOperation, CoreState, DeviceInfo, NowPlaying, PlaylistInfo,
    TimerState,
};

mod automation;
mod spotify;
mod timer;

const COMMAND_CHANNEL_CAPACITY: usize = 32;
const SERVICE_CHANNEL_CAPACITY: usize = 32;
const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Configuração dos serviços que compõem o core.
pub struct CoreConfig {
    pub timer: trata::trata::Config,
    pub spotify_poll_interval: Duration,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            timer: trata::trata::Config {
                work_length_minutes: 25,
                short_break_length_minutes: 5,
                long_break_length_minutes: 15,
                has_long_break: true,
                timer_mode_will_rollover: false,
                work_sessions_before_long_break: 4,
            },
            spotify_poll_interval: Duration::from_secs(2),
        }
    }
}

/// Interface pública do core. A GUI/TUI só conhece este handle e os tipos
/// públicos de `events.rs`.
#[derive(Clone)]
pub struct CoreHandle {
    command_tx: mpsc::Sender<CoreCommand>,
    state_rx: watch::Receiver<CoreState>,
    event_tx: broadcast::Sender<CoreEvent>,
}

/// Inicializa Spotify, timer, roteamento de comandos e canais de eventos.
pub struct Core;

/// Mensagens internas enviadas pelos serviços ao agregador de estado.
pub(super) enum CoreUpdate {
    TimerState(TimerState),
    NowPlaying(Option<NowPlaying>),
    Devices(Vec<DeviceInfo>),
    Playlists(Vec<PlaylistInfo>),
    DefaultDevice(Option<String>),
    Event(CoreEvent),
}

impl Core {
    /// Conecta ao Spotify e inicia os serviços em tarefas Tokio independentes.
    ///
    /// A autenticação é concluída antes do retorno para que o prompt do
    /// `rspotify` não concorra com a entrada da TUI no terminal.
    pub async fn start(config: CoreConfig) -> Result<CoreHandle, String> {
        let spotify = spotify::SpotifyService::connect().await?;

        let (command_tx, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (state_tx, state_rx) = watch::channel(CoreState::default());
        let (event_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);

        let (update_tx, update_rx) = mpsc::unbounded_channel();
        let (automation_event_tx, automation_event_rx) = mpsc::channel(SERVICE_CHANNEL_CAPACITY);
        let (timer_command_tx, timer_command_rx) = mpsc::channel(SERVICE_CHANNEL_CAPACITY);
        let (spotify_command_tx, spotify_command_rx) = mpsc::channel(SERVICE_CHANNEL_CAPACITY);

        tokio::spawn(timer::run(
            config.timer,
            timer_command_rx,
            update_tx.clone(),
        ));

        tokio::spawn(spotify.run(config.spotify_poll_interval, spotify_command_rx, update_tx));

        tokio::spawn(automation::run(
            automation_event_rx,
            spotify_command_tx.clone(),
            event_tx.clone(),
        ));

        tokio::spawn(run_router(
            command_rx,
            timer_command_tx,
            spotify_command_tx,
            update_rx,
            automation_event_tx,
            state_tx,
            event_tx.clone(),
        ));

        Ok(CoreHandle {
            command_tx,
            state_rx,
            event_tx,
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
}

async fn run_router(
    mut command_rx: mpsc::Receiver<CoreCommand>,
    timer_tx: mpsc::Sender<timer::Command>,
    spotify_tx: mpsc::Sender<spotify::Command>,
    mut update_rx: mpsc::UnboundedReceiver<CoreUpdate>,
    automation_event_tx: mpsc::Sender<CoreEvent>,
    state_tx: watch::Sender<CoreState>,
    event_tx: broadcast::Sender<CoreEvent>,
) {
    let mut state = CoreState::default();
    let mut updates_open = true;

    loop {
        tokio::select! {
            command = command_rx.recv() => {
                let Some(command) = command else {
                    break;
                };

                match command {
                    CoreCommand::StartTimer => {
                        if timer_tx.send(timer::Command::Start).await.is_err() {
                            publish_error(&event_tx, CoreOperation::Timer, "O serviço de timer foi encerrado".into());
                        }
                    }
                    CoreCommand::PauseTimer => {
                        if timer_tx.send(timer::Command::Pause).await.is_err() {
                            publish_error(&event_tx, CoreOperation::Timer, "O serviço de timer foi encerrado".into());
                        }
                    }
                    CoreCommand::ResumeTimer => {
                        if timer_tx.send(timer::Command::Resume).await.is_err() {
                            publish_error(&event_tx, CoreOperation::Timer, "O serviço de timer foi encerrado".into());
                        }
                    }
                    CoreCommand::SkipPhase => {
                        if timer_tx.send(timer::Command::SkipPhase).await.is_err() {
                            publish_error(&event_tx, CoreOperation::Timer, "O serviço de timer foi encerrado".into());
                        }
                    }
                    CoreCommand::ResetTimer => {
                        if timer_tx.send(timer::Command::Reset).await.is_err() {
                            publish_error(&event_tx, CoreOperation::Timer, "O serviço de timer foi encerrado".into());
                        }
                    }
                    CoreCommand::PausePlayback { device_id } => {
                        if spotify_tx.send(spotify::Command::PausePlayback { device_id }).await.is_err() {
                            publish_error(&event_tx, CoreOperation::SpotifyPlayback, "O serviço do Spotify foi encerrado".into());
                        }
                    }
                    CoreCommand::ResumePlayback { device_id } => {
                        if spotify_tx.send(spotify::Command::ResumePlayback { device_id }).await.is_err() {
                            publish_error(&event_tx, CoreOperation::SpotifyPlayback, "O serviço do Spotify foi encerrado".into());
                        }
                    }
                    CoreCommand::PlayPlaylist { uri, device_id } => {
                        if spotify_tx.send(spotify::Command::PlayPlaylist { uri, device_id }).await.is_err() {
                            publish_error(&event_tx, CoreOperation::SpotifyPlayback, "O serviço do Spotify foi encerrado".into());
                        }
                    }
                    CoreCommand::RefreshDevices => {
                        if spotify_tx.send(spotify::Command::RefreshDevices).await.is_err() {
                            publish_error(&event_tx, CoreOperation::SpotifyDevices, "O serviço do Spotify foi encerrado".into());
                        }
                    }
                    CoreCommand::RefreshPlaylists => {
                        if spotify_tx.send(spotify::Command::RefreshPlaylists).await.is_err() {
                            publish_error(&event_tx, CoreOperation::SpotifyPlaylists, "O serviço do Spotify foi encerrado".into());
                        }
                    }
                    CoreCommand::SetDefaultDevice { id } => {
                        if spotify_tx.send(spotify::Command::SetDefaultDevice { id }).await.is_err() {
                            publish_error(&event_tx, CoreOperation::SpotifySettings, "O serviço do Spotify foi encerrado".into());
                        }
                    }
                }
            }

            update = update_rx.recv(), if updates_open => {
                let Some(update) = update else {
                    updates_open = false;
                    continue;
                };

                match update {
                    CoreUpdate::TimerState(timer) => {
                        state.timer = timer;
                        state_tx.send_replace(state.clone());
                    }
                    CoreUpdate::NowPlaying(now_playing) => {
                        state.now_playing = now_playing;
                        state_tx.send_replace(state.clone());
                    }
                    CoreUpdate::Devices(devices) => {
                        state.devices = devices;
                        state_tx.send_replace(state.clone());
                    }
                    CoreUpdate::Playlists(playlists) => {
                        state.playlists = playlists;
                        state_tx.send_replace(state.clone());
                    }
                    CoreUpdate::DefaultDevice(device_id) => {
                        state.default_device_id = device_id;
                        state_tx.send_replace(state.clone());
                    }
                    CoreUpdate::Event(event) => {
                        // O router apenas distribui o evento. As regras de
                        // integração entre timer e Spotify vivem em automation.rs.
                        if automation_event_tx.send(event.clone()).await.is_err() {
                            publish_error(
                                &event_tx,
                                CoreOperation::SpotifyPlayback,
                                "O serviço de automação foi encerrado".into(),
                            );
                        }
                        let _ = event_tx.send(event);
                    }
                }
            }
        }
    }
}

fn publish_error(
    event_tx: &broadcast::Sender<CoreEvent>,
    operation: CoreOperation,
    message: String,
) {
    let _ = event_tx.send(CoreEvent::Error { operation, message });
}
