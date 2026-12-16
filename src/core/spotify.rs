use std::{env, sync::Arc, time::Duration};

use rspotify::{
    AuthCodePkceSpotify, Config, Credentials, OAuth,
    model::{PlayContextId, PlayableItem, PlaylistId},
    prelude::*,
    scopes,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{mpsc, oneshot};

mod token_store;

use crate::events::{CoreOperation, DeviceInfo, NowPlaying, PlaylistInfo};

use super::CoreUpdate;

const CLIENT_ID: &str = "da18775e05fa4acc80388fb434fcc51f";
const REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";

pub(super) enum Command {
    PausePlayback {
        device_id: Option<String>,
    },
    ResumePlayback {
        device_id: Option<String>,
    },
    PlayPlaylist {
        uri: String,
        device_id: Option<String>,
    },
    RefreshDevices,
    RefreshPlaylists,
    SetDefaultDevice {
        id: String,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

pub(super) struct SpotifyService {
    client: AuthCodePkceSpotify,
    default_device_id: Option<String>,
    current_context_uri: Option<String>,
    is_playing: bool,
}

impl SpotifyService {
    pub(super) async fn connect(default_device_id: Option<String>) -> Result<Self, String> {
        // O from_env() também carrega o .env quando a feature env-file
        // do rspotify está habilitada.
        let client_id = Credentials::from_env()
            .map(|credentials| credentials.id)
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| CLIENT_ID.to_owned());

        let redirect_uri = env::var("RSPOTIFY_REDIRECT_URI")
            .ok()
            .filter(|uri| !uri.trim().is_empty())
            .unwrap_or_else(|| REDIRECT_URI.to_owned());

        let credentials = Credentials::new_pkce(&client_id);

        let oauth = OAuth {
            redirect_uri,
            scopes: scopes!(
                "user-read-playback-state",
                "user-modify-playback-state",
                "playlist-read-private",
                "playlist-read-collaborative"
            ),
            ..Default::default()
        };

        let token_store = token_store::TokenStore::new(&client_id);

        // A API do Keyring é síncrona; evite fazer essa leitura
        // diretamente dentro de uma thread do runtime Tokio.
        let store_for_load = token_store.clone();

        let cached_token = tokio::task::spawn_blocking(move || store_for_load.load())
            .await
            .map_err(|error| format!("Falha ao consultar o Keyring: {error}"))??;

        let config = Config {
            // Desativa o cache JSON padrão do rspotify.
            token_cached: false,

            // Persiste tokens obtidos no login e durante refresh.
            token_callback_fn: Arc::new(Some(token_store.callback())),

            ..Default::default()
        };

        let client = if let Some(token) = cached_token {
            let client = AuthCodePkceSpotify::from_token_with_config(
                token,
                credentials.clone(),
                oauth.clone(),
                config.clone(),
            );

            if token_is_valid(&client).await {
                client
            } else {
                // Token inválido/revogado ou refresh falhou: apaga o registro
                // no Keyring para não reutilizá-lo e refaz o fluxo PKCE.
                let store_for_clear = token_store.clone();
                tokio::task::spawn_blocking(move || store_for_clear.clear())
                    .await
                    .map_err(|error| format!("Falha ao limpar o Keyring: {error}"))??;

                authorize_pkce(credentials, oauth, config).await?
            }
        } else {
            // Primeiro acesso: executa o fluxo PKCE normalmente.
            authorize_pkce(credentials, oauth, config).await?
        };

        Ok(Self {
            client,
            default_device_id,
            current_context_uri: None,
            is_playing: false,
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
        let _ = update_tx.send(CoreUpdate::InitialLoadComplete);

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
                    if self.handle_command(command, &update_tx).await {
                        break;
                    }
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
    ) -> bool {
        match command {
            Command::PausePlayback { device_id } => {
                let target = device_id.or_else(|| self.default_device_id.clone());
                match self.client.pause_playback(target.as_deref()).await {
                    Ok(()) => self.is_playing = false,
                    Err(error) => {
                        publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string())
                    }
                }
            }
            Command::ResumePlayback { device_id } => {
                let target = device_id.or_else(|| self.default_device_id.clone());
                match self.client.resume_playback(target.as_deref(), None).await {
                    Ok(()) => self.is_playing = true,
                    Err(error) => {
                        publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string())
                    }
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
                        return false;
                    }
                };

                // Atualiza a informação antes da comparação. O polling normal
                // acontece a cada poucos segundos e poderia estar defasado se
                // o usuário tivesse trocado de música em outro cliente.
                self.refresh_now_playing(update_tx).await;

                // Canonicaliza a URI antes da comparação: a mesma playlist pode
                // chegar como URI Spotify ou como ID simples.
                let canonical_uri = playlist_id.uri();

                if self.current_context_uri.as_deref() == Some(canonical_uri.as_str()) {
                    if self.is_playing {
                        // A playlist solicitada já está tocando. Não envie
                        // start_context_playback, pois isso reiniciaria a faixa.
                        return false;
                    }

                    // A playlist é a mesma, mas está pausada. Retoma de onde
                    // parou em vez de iniciar o contexto do começo.
                    let target = device_id.or_else(|| self.default_device_id.clone());
                    match self.client.resume_playback(target.as_deref(), None).await {
                        Ok(()) => self.is_playing = true,
                        Err(error) => publish_error(
                            update_tx,
                            CoreOperation::SpotifyPlayback,
                            error.to_string(),
                        ),
                    }
                    return false;
                }

                let context_id = PlayContextId::from(playlist_id);
                let target = device_id.or_else(|| self.default_device_id.clone());

                match self
                    .client
                    .start_context_playback(context_id, target.as_deref(), None, None)
                    .await
                {
                    Ok(()) => {
                        self.current_context_uri = Some(canonical_uri);
                        self.is_playing = true;
                    }
                    Err(error) => {
                        publish_error(update_tx, CoreOperation::SpotifyPlayback, error.to_string())
                    }
                }
            }
            Command::RefreshDevices => self.refresh_devices(update_tx).await,
            Command::RefreshPlaylists => self.refresh_playlists(update_tx).await,
            Command::SetDefaultDevice { id } => {
                self.default_device_id = Some(id.clone());
                let _ = update_tx.send(CoreUpdate::DefaultDevice(Some(id)));
            }
            Command::Shutdown { reply } => {
                // Usa o dispositivo ativo do Spotify, não necessariamente o
                // dispositivo padrão salvo pelo aplicativo. O erro é ignorado:
                // ao encerrar, não há mais interface para exibir esse aviso e
                // pode simplesmente não existir um player ativo.
                let _ = self.client.pause_playback(None).await;
                self.is_playing = false;
                let _ = reply.send(());
                return true;
            }
        }

        false
    }

    async fn refresh_devices(&mut self, update_tx: &UnboundedSender<CoreUpdate>) {
        let _ = update_tx.send(CoreUpdate::DevicesLoading(true));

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

                // O dispositivo salvo pode ter sido removido ou estar
                // indisponível nesta execução. Nesse caso, prefere o ativo e,
                // na ausência dele, o primeiro dispositivo retornado.
                let saved_device_is_available = self
                    .default_device_id
                    .as_ref()
                    .is_some_and(|id| devices.iter().any(|device| &device.id == id));

                if !saved_device_is_available {
                    self.default_device_id = devices
                        .iter()
                        .find(|device| device.is_active)
                        .or_else(|| devices.first())
                        .map(|device| device.id.clone());

                    let _ =
                        update_tx.send(CoreUpdate::DefaultDevice(self.default_device_id.clone()));
                }

                let _ = update_tx.send(CoreUpdate::Devices(devices));
            }
            Err(error) => {
                publish_error(update_tx, CoreOperation::SpotifyDevices, error.to_string());
            }
        }

        let _ = update_tx.send(CoreUpdate::DevicesLoading(false));
    }

    async fn refresh_playlists(&self, update_tx: &UnboundedSender<CoreUpdate>) {
        let _ = update_tx.send(CoreUpdate::PlaylistsLoading(true));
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
                    publish_error(
                        update_tx,
                        CoreOperation::SpotifyPlaylists,
                        error.to_string(),
                    );
                    let _ = update_tx.send(CoreUpdate::PlaylistsLoading(false));
                    return;
                }
            };

            let received = page.items.len() as u32;
            playlists.extend(page.items.into_iter().map(|playlist| PlaylistInfo {
                uri: playlist.id.uri(),
                name: playlist.name,
                owner: playlist.owner.display_name,
                track_count: Some(playlist.items.total),
            }));

            offset = offset.saturating_add(received);
            if received == 0 || offset >= page.total as u32 {
                break;
            }
        }

        let _ = update_tx.send(CoreUpdate::Playlists(playlists));
        let _ = update_tx.send(CoreUpdate::PlaylistsLoading(false));
    }

    async fn refresh_now_playing(&mut self, update_tx: &UnboundedSender<CoreUpdate>) {
        match self.client.current_playback(None, None::<Vec<_>>).await {
            Ok(context) => {
                self.current_context_uri = context.as_ref().and_then(|playback| {
                    playback.context.as_ref().map(|context| context.uri.clone())
                });
                self.is_playing = context.as_ref().is_some_and(|playback| playback.is_playing);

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
            artists: track
                .artists
                .into_iter()
                .map(|artist| artist.name)
                .collect(),
            album: Some(track.album.name),
            image_url: track.album.images.first().map(|image| image.url.clone()),
            progress,
            duration: Duration::from_millis(track.duration.num_milliseconds().max(0) as u64),
            is_playing,
        }),
        PlayableItem::Episode(episode) => Some(NowPlaying {
            title: episode.name,
            artists: Vec::new(),
            album: None,
            image_url: None,
            progress,
            duration: Duration::from_millis(episode.duration.num_milliseconds().max(0) as u64),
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

async fn token_is_valid(client: &AuthCodePkceSpotify) -> bool {
    // Faz uma chamada real para validar o token (e testar refresh se aplicável).
    client.current_playback(None, None::<Vec<_>>).await.is_ok()
}

async fn authorize_pkce(
    credentials: Credentials,
    oauth: OAuth,
    config: Config,
) -> Result<AuthCodePkceSpotify, String> {
    let mut client = AuthCodePkceSpotify::with_config(credentials, oauth, config);

    let authorize_url = client
        .get_authorize_url(None)
        .map_err(|error| format!("Não foi possível gerar a URL de autorização: {error}"))?;

    client
        .prompt_for_token(&authorize_url)
        .await
        .map_err(|error| format!("Falha na autenticação ou ao salvar o token: {error}"))?;

    Ok(client)
}
