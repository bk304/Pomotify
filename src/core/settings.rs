use std::{
    fs, io,
    path::{Path, PathBuf},
};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::events::{Phase, PhasePlaylists, PlaylistInfo, TimerDurations};

const SETTINGS_FILE: &str = "settings.json";

/// Configurações persistidas localmente. Não contém tokens do Spotify: o
/// rspotify continua responsável pelo cache/token de autenticação.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct PersistedSettings {
    default_device_id: Option<String>,
    phase_playlists: PhasePlaylists,
    timer_durations: TimerDurations,
}

/// Leitura e escrita das preferências locais do aplicativo.
///
/// Arquivo: `settings.json` dentro do diretório de configuração padrão do
/// sistema operacional, específico deste aplicativo.
pub(super) struct SettingsStore {
    path: Option<PathBuf>,
    settings: PersistedSettings,
}

impl SettingsStore {
    /// Configurações ausentes ou inválidas são ignoradas e substituídas pelos
    /// valores padrão, sem impedir a inicialização do aplicativo.
    pub(super) fn load() -> Self {
        let path = settings_path();
        let mut settings = path
            .as_deref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|contents| serde_json::from_str::<PersistedSettings>(&contents).ok())
            .unwrap_or_default();

        // Protege o timer contra valores inválidos em arquivos editados ou
        // gravados por versões antigas/incompatíveis do aplicativo.
        if !settings.timer_durations.is_valid() {
            settings.timer_durations = TimerDurations::default();
        }

        Self { path, settings }
    }

    pub(super) fn default_device_id(&self) -> Option<String> {
        self.settings.default_device_id.clone()
    }

    pub(super) fn phase_playlists(&self) -> PhasePlaylists {
        self.settings.phase_playlists.clone()
    }

    pub(super) fn timer_durations(&self) -> TimerDurations {
        self.settings.timer_durations
    }

    pub(super) fn set_default_device(&mut self, id: Option<String>) -> bool {
        if self.settings.default_device_id == id {
            return false;
        }

        self.settings.default_device_id = id;
        true
    }

    pub(super) fn set_timer_durations(&mut self, durations: TimerDurations) -> bool {
        if self.settings.timer_durations == durations {
            return false;
        }

        self.settings.timer_durations = durations;
        true
    }

    pub(super) fn set_playlist_for_phase(
        &mut self,
        phase: Phase,
        playlist_uri: Option<String>,
    ) -> bool {
        if self.settings.phase_playlists.get(phase) == playlist_uri.as_deref() {
            return false;
        }

        self.settings.phase_playlists.set(phase, playlist_uri);
        true
    }

    /// Remove associações de playlists que não aparecem mais na biblioteca
    /// retornada pelo Spotify. Cada fase é validada independentemente.
    pub(super) fn reconcile_playlists(&mut self, playlists: &[PlaylistInfo]) -> bool {
        let mut changed = false;

        for phase in [Phase::Work, Phase::ShortBreak, Phase::LongBreak] {
            let Some(uri) = self.settings.phase_playlists.get(phase).map(str::to_owned) else {
                continue;
            };

            let exists = playlists.iter().any(|playlist| playlist.uri == uri);
            if !exists {
                self.settings.phase_playlists.set(phase, None);
                changed = true;
            }
        }

        changed
    }

    pub(super) fn save(&self) -> io::Result<()> {
        let path = self.path.as_deref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Não foi possível determinar o diretório de configuração do aplicativo",
            )
        })?;

        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "O caminho do arquivo de configurações não possui diretório pai",
            )
        })?;

        fs::create_dir_all(parent)?;

        let contents = serde_json::to_vec_pretty(&self.settings)
            .map_err(|error| io::Error::other(error.to_string()))?;

        // Escreve primeiro em um arquivo temporário no mesmo diretório. O
        // rename evita deixar um JSON parcialmente escrito se o processo cair.
        let temporary_path = temporary_path(path);
        fs::write(&temporary_path, contents)?;

        #[cfg(windows)]
        if path.exists() {
            fs::remove_file(path)?;
        }

        if let Err(error) = fs::rename(&temporary_path, path) {
            let _ = fs::remove_file(&temporary_path);
            return Err(error);
        }

        Ok(())
    }
}

fn settings_path() -> Option<PathBuf> {
    ProjectDirs::from("com", "spotify-timer", "Spotify Timer App")
        .map(|directories| directories.config_dir().join(SETTINGS_FILE))
}

fn temporary_path(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}
