use tokio::sync::{broadcast, mpsc};

use crate::events::{CoreEvent, CoreOperation, Phase};

use super::spotify;

/// Regras de integração entre os subsistemas.
///
/// Mantém fora de `core.rs` a decisão de como o término de cada fase afeta
/// a reprodução do Spotify. O `Core` apenas encaminha os eventos para cá.
pub(super) async fn run(
    mut event_rx: mpsc::Receiver<CoreEvent>,
    spotify_tx: mpsc::Sender<spotify::Command>,
    event_tx: broadcast::Sender<CoreEvent>,
) {
    while let Some(event) = event_rx.recv().await {
        let command = match event {
            // Comportamento preservado do main.rs anterior.
            CoreEvent::SessionEnded { phase: Phase::Work } => {
                Some(spotify::Command::ResumePlayback { device_id: None })
            }
            CoreEvent::SessionEnded { .. } => {
                Some(spotify::Command::PausePlayback { device_id: None })
            }
            _ => None,
        };

        if let Some(command) = command {
            if spotify_tx.send(command).await.is_err() {
                let _ = event_tx.send(CoreEvent::Error {
                    operation: CoreOperation::SpotifyPlayback,
                    message: "O serviço do Spotify foi encerrado antes de executar a automação".into(),
                });
                break;
            }
        }
    }
}
