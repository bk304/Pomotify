use tokio::sync::{broadcast, mpsc, oneshot};

use crate::events::{CoreEvent, CoreOperation, Phase, PhasePlaylists};

use super::spotify;

/// Mensagens enviadas pelo roteador para a automação.
pub(super) enum Command {
    Event(CoreEvent),
    SetPlaylistForPhase {
        phase: Phase,
        playlist_uri: Option<String>,
    },
    TimerPaused,
    TimerResumed,
    TimerReset,
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Coordena o playback com a fase e o estado do timer.
///
/// A decisão de qual playlist deve tocar fica aqui; a proteção contra reiniciar
/// uma playlist que já está tocando fica no worker do Spotify.
pub(super) async fn run(
    mut command_rx: mpsc::Receiver<Command>,
    spotify_tx: mpsc::Sender<spotify::Command>,
    event_tx: broadcast::Sender<CoreEvent>,
    mut phase_playlists: PhasePlaylists,
) {
    let mut active_phase = Phase::Work;
    let mut timer_running = false;
    let mut has_started_session = false;

    while let Some(command) = command_rx.recv().await {
        let spotify_command = match command {
            Command::SetPlaylistForPhase {
                phase,
                playlist_uri,
            } => {
                phase_playlists.set(phase, playlist_uri.clone());

                if active_phase == phase && timer_running {
                    playlist_uri.map(|uri| spotify::Command::PlayPlaylist {
                        uri,
                        device_id: None,
                    })
                } else {
                    None
                }
            }
            Command::Event(CoreEvent::SessionStarted { phase }) => {
                active_phase = phase;
                timer_running = true;

                let command = if let Some(uri) = phase_playlists.get(phase) {
                    Some(spotify::Command::PlayPlaylist {
                        uri: uri.to_owned(),
                        device_id: None,
                    })
                } else if !has_started_session {
                    // Na primeira inicialização, não interrompe uma reprodução
                    // que o usuário já iniciou manualmente.
                    None
                } else if phase == Phase::Work {
                    Some(spotify::Command::PausePlayback { device_id: None })
                } else {
                    Some(spotify::Command::ResumePlayback { device_id: None })
                };

                has_started_session = true;
                command
            }
            Command::Event(_) => None,
            Command::TimerPaused => {
                timer_running = false;
                Some(spotify::Command::PausePlayback { device_id: None })
            }
            Command::TimerResumed => {
                timer_running = true;

                if let Some(uri) = phase_playlists.get(active_phase) {
                    // Se já for a mesma playlist, o SpotifyService apenas
                    // retoma a reprodução pausada, sem reiniciar a faixa.
                    Some(spotify::Command::PlayPlaylist {
                        uri: uri.to_owned(),
                        device_id: None,
                    })
                } else {
                    Some(spotify::Command::ResumePlayback { device_id: None })
                }
            }
            Command::TimerReset => {
                active_phase = Phase::Work;
                timer_running = false;
                Some(spotify::Command::PausePlayback { device_id: None })
            }
            Command::Shutdown { reply } => {
                let _ = reply.send(());
                break;
            }
        };

        if let Some(command) = spotify_command
            && spotify_tx.send(command).await.is_err()
        {
            let _ = event_tx.send(CoreEvent::Error {
                operation: CoreOperation::SpotifyPlayback,
                message: "O serviço do Spotify foi encerrado antes de executar a automação".into(),
            });
            break;
        }
    }
}
