use std::time::Duration;

use rspotify::{
    model::{PlayContextId, PlayableItem, PlaylistId},
    prelude::*,
    scopes, AuthCodePkceSpotify, Credentials, OAuth,
};
use tokio::sync::{mpsc, mpsc::UnboundedSender};

use crate::events::{
    CoreOperation, DeviceInfo, NowPlaying, PlaylistInfo,
};

use super::CoreUpdate;

pub(super) enum Command {
    PausePlayback { device_id: Option<String> },
    ResumePlayback { device_id: Option<String> },
    PlayPlaylist {
        uri: String,
        device_id: Option<String>,
    },
    RefreshDevices,
    RefreshPlaylists,
    SetDefaultDevice { id: String },
}

pub(super) struct SpotifyService {
    client: AuthCodePkceSpotify,
    default_device_id: Option<String>,
}

impl SpotifyService {
    pub(super) async fn connect() -> Result<Self, String> {
        let credentials = Credentials::from_env()
            .ok_or_else(|| "RSPOTIFY_CLIENT_ID não foi definido no ambiente".to_string())?;

        let oauth = OAuth::from_env(scopes!(
            "user-read-playback-state",
            "user-modify-playback-state",
            "playlist-read-private",
            "playlist-read-collaborative"
        ))
        .ok_or_else(|| "RSPOTIFY_REDIRECT_URI não foi definido no ambiente".to_string())?;

        let config = rspotify::Config {
            token_cached: true,
            ..Default::default()
        };

        let mut client = AuthCodePkceSpotify::with_config(credentials, oauth, config);
        let authorize_url = client
            .get_authorize_url(None)
            .map_err(|error| format!("Não foi possível gerar a URL de autorização: {error}"))?;

        client
            .prompt_for_token(&authorize_url)
            .await
            .map_err(|error| format!("Falha na autenticação do Spotify: {error}"))?;

        Ok(Self {
            client,
            default_device_id: None,
        })
    }

    pub(super) async fn run(
        mut self,
        poll_interval: Duration,
        mut command_rx: mpsc::Receiver<Command>,
        update_tx: UnboundedSender<CoreUpdate>,
    ) {
        // Preenche o snapshot inicial sem esperar o primeiro intervalo.
        self.refresh_devices(&update_tx).await;
        self.refresh_playlists(&update_tx).await;
        self.refresh_now_playing(&update_tx).await;

        let mut poll = tokio::time::interval(poll_interval.max(Duration::from_millis(250)));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // O primeiro tick de interval é imediato; já fizemos a leitura acima.
        poll.tick().await;

        loop {
            tokio::select! {
                command = command_rx.recv() => {
                    let Some(command) = command else {
                        break;
                    };
                    self.handle_command(command, &update_tx).await;
                }
                _ = poll.tick() => {
                    self.refresh_now_playing(&update_tx).await;
                }
            }
        }
    }

    async fn handle_command(
        &mut self,
        command: Command,
        update_tx: &UnboundedSender<CoreUpdate>,
    ) {
        match command {
            Command::PausePlayback { device_id } => {
                let target = device_id.or_else(|| self.default_device_id.clone());
                if let Err(error) = self.client.pause_playback(target.as_deref()).await {
                    publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string());
                }
            }
            Command::ResumePlayback { device_id } => {
                let target = device_id.or_else(|| self.default_device_id.clone());
                if let Err(error) = self.client.resume_playback(target.as_deref(), None).await {
                    publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string());
                }
            }
            Command::PlayPlaylist { uri, device_id } => {
                let playlist_id = match PlaylistId::from_id_or_uri(uri.as_str()) {
                    Ok(id) => id,
                    Err(error) => {
                        publish_error(
                            update_tx,
                            CoreOperation::SpotifyPlayback,
                            format!("URI/ID de playlist inválido '{uri}': {error}"),
                        );
                        return;
                    }
                };

                let context_id = PlayContextId::from(playlist_id);
                let target = device_id.or_else(|| self.default_device_id.clone());

                if let Err(error) = self
                    .client
                    .start_context_playback(context_id, target.as_deref(), None, None)
                    .await
                {
                    publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string());
                }
            }
            Command::RefreshDevices => self.refresh_devices(update_tx).await,
            Command::RefreshPlaylists => self.refresh_playlists(update_tx).await,
            Command::SetDefaultDevice { id } => {
                self.default_device_id = Some(id.clone());
                let _ = update_tx.send(CoreUpdate::DefaultDevice(Some(id)));
            }
        }
    }

    async fn refresh_devices(&mut self, update_tx: &UnboundedSender<CoreUpdate>) {
        match self.client.device().await {
            Ok(devices) => {
                let devices: Vec<DeviceInfo> = devices
                    .into_iter()
                    .filter_map(|device| {
                        Some(DeviceInfo {
                            id: device.id?,
                            name: device.name,
                            kind: format!("{:?}", device._type),
                            is_active: device.is_active,
                            volume: device.volume_percent,
                        })
                    })
                    .collect();

                if self.default_device_id.is_none() {
                    self.default_device_id = devices
                        .iter()
                        .find(|device| device.is_active)
                        .map(|device| device.id.clone());
                    let _ = update_tx.send(CoreUpdate::DefaultDevice(self.default_device_id.clone()));
                }

                let _ = update_tx.send(CoreUpdate::Devices(devices));
            }
            Err(error) => {
                publish_error(update_tx, CoreOperation::SpotifyDevices, error.to_string());
            }
        }
    }

    async fn refresh_playlists(&self, update_tx: &UnboundedSender<CoreUpdate>) {
        let mut playlists = Vec::new();
        let mut offset = 0_u32;

        loop {
            let page = match self
                .client
                .current_user_playlists_manual(Some(50), Some(offset))
                .await
            {
                Ok(page) => page,
                Err(error) => {
                    publish_error(update_tx, CoreOperation::SpotifyPlaylists, error.to_string());
                    return;
                }
            };

            let received = page.items.len() as u32;
            playlists.extend(page.items.into_iter().map(|playlist| PlaylistInfo {
                uri: playlist.id.uri(),
                name: playlist.name,
                owner: playlist.owner.display_name,
                track_count: Some(playlist.items.total as u32),
            }));

            offset = offset.saturating_add(received);
            if received == 0 || offset >= page.total as u32 {
                break;
            }
        }

        let _ = update_tx.send(CoreUpdate::Playlists(playlists));
    }

    async fn refresh_now_playing(&self, update_tx: &UnboundedSender<CoreUpdate>) {
        match self.client.current_playback(None, None::<Vec<_>>).await {
            Ok(context) => {
                let now_playing = context.and_then(map_now_playing);
                let _ = update_tx.send(CoreUpdate::NowPlaying(now_playing));
            }
            Err(error) => {
                publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string());
            }
        }
    }
}

fn map_now_playing(context: rspotify::model::CurrentPlaybackContext) -> Option<NowPlaying> {
    let progress = context
        .progress
        .map(|duration| Duration::from_millis(duration.num_milliseconds().max(0) as u64))
        .unwrap_or(Duration::ZERO);
    let is_playing = context.is_playing;

    match context.item? {
        PlayableItem::Track(track) => Some(NowPlaying {
            title: track.name,
            artists: track.artists.into_iter().map(|artist| artist.name).collect(),
            album: Some(track.album.name),
            image_url: track.album.images.first().map(|image| image.url.clone()),
            progress,
            duration: Duration::from_millis(
                track.duration.num_milliseconds().max(0) as u64,
            ),
            is_playing,
        }),
        PlayableItem::Episode(episode) => Some(NowPlaying {
            title: episode.name,
            artists: Vec::new(),
            album: None,
            image_url: None,
            progress,
            duration: Duration::from_millis(
                episode.duration.num_milliseconds().max(0) as u64,
            ),
            is_playing,
        }),
        PlayableItem::Unknown(value) => {
            let title = value
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or("(sem nome)")
                .to_string();
            let duration_ms = value
                .get("duration_ms")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let artists = value
                .get("artists")
                .and_then(|value| value.as_array())
                .map(|artists| {
                    artists
                        .iter()
                        .filter_map(|artist| artist.get("name").and_then(|name| name.as_str()))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();

            Some(NowPlaying {
                title,
                artists,
                album: value
                    .get("album")
                    .and_then(|album| album.get("name"))
                    .and_then(|name| name.as_str())
                    .map(str::to_owned),
                image_url: value
                    .get("album")
                    .and_then(|album| album.get("images"))
                    .and_then(|images| images.as_array())
                    .and_then(|images| images.first())
                    .and_then(|image| image.get("url"))
                    .and_then(|url| url.as_str())
                    .map(str::to_owned),
                progress,
                duration: Duration::from_millis(duration_ms),
                is_playing,
            })
        }
    }
}

fn publish_error(
    update_tx: &UnboundedSender<CoreUpdate>,
    operation: CoreOperation,
    message: String,
) {
    let _ = update_tx.send(CoreUpdate::Event(crate::events::CoreEvent::Error {
        operation,
        message,
    }));
}
