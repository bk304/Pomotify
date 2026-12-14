use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Work,
    ShortBreak,
    LongBreak,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Work => "Trabalho",
            Self::ShortBreak => "Pausa Curta",
            Self::LongBreak => "Pausa Longa",
        }
    }
}

/// Durações configuráveis das três fases do Pomodoro, em minutos.
/// O intervalo aceito pela interface é de 1 a 180 minutos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimerDurations {
    pub work_minutes: u8,
    pub short_break_minutes: u8,
    pub long_break_minutes: u8,
}

impl TimerDurations {
    pub const MIN_MINUTES: u8 = 1;
    pub const MAX_MINUTES: u8 = 180;

    pub fn is_valid(self) -> bool {
        [
            self.work_minutes,
            self.short_break_minutes,
            self.long_break_minutes,
        ]
        .into_iter()
        .all(|minutes| (Self::MIN_MINUTES..=Self::MAX_MINUTES).contains(&minutes))
    }
}

impl Default for TimerDurations {
    fn default() -> Self {
        Self {
            work_minutes: 25,
            short_break_minutes: 5,
            long_break_minutes: 15,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimerStatus {
    /// O timer ainda não foi iniciado ou foi reiniciado.
    #[default]
    Idle,
    Running,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TimerState {
    pub phase: Phase,
    pub remaining: Duration,
    pub status: TimerStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NowPlaying {
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub progress: Duration,
    pub duration: Duration,
    pub image_url: Option<String>,
    pub is_playing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub is_active: bool,
    pub volume: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistInfo {
    pub uri: String,
    pub name: String,
    pub owner: Option<String>,
    pub track_count: Option<u32>,
}

/// Playlist configurada para cada fase do timer.
///
/// Os campos guardam URIs, não cópias de `PlaylistInfo`, pois a lista de
/// playlists pode ser atualizada independentemente desta configuração.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhasePlaylists {
    pub work: Option<String>,
    pub short_break: Option<String>,
    pub long_break: Option<String>,
}

impl PhasePlaylists {
    pub fn get(&self, phase: Phase) -> Option<&str> {
        match phase {
            Phase::Work => self.work.as_deref(),
            Phase::ShortBreak => self.short_break.as_deref(),
            Phase::LongBreak => self.long_break.as_deref(),
        }
    }

    pub fn set(&mut self, phase: Phase, uri: Option<String>) {
        match phase {
            Phase::Work => self.work = uri,
            Phase::ShortBreak => self.short_break = uri,
            Phase::LongBreak => self.long_break = uri,
        }
    }
}

/// Snapshot do estado atual da aplicação. É publicado via `watch`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreState {
    pub timer: TimerState,
    pub timer_durations: TimerDurations,
    pub now_playing: Option<NowPlaying>,
    pub devices: Vec<DeviceInfo>,
    pub devices_loading: bool,
    pub playlists: Vec<PlaylistInfo>,
    pub playlists_loading: bool,
    pub default_device_id: Option<String>,
    pub phase_playlists: PhasePlaylists,
}

/// Intenções enviadas pela GUI/TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreCommand {
    // Timer
    StartTimer,
    PauseTimer,
    ResumeTimer,
    SkipPhase,
    ResetTimer,
    SetTimerDurations {
        durations: TimerDurations,
    },

    // Spotify playback
    #[allow(dead_code)]
    PausePlayback {
        device_id: Option<String>,
    },
    #[allow(dead_code)]
    ResumePlayback {
        device_id: Option<String>,
    },
    #[allow(dead_code)]
    PlayPlaylist {
        uri: String,
        device_id: Option<String>,
    },

    // Spotify data
    RefreshDevices,
    RefreshPlaylists,

    // Preferência local de dispositivo padrão
    SetDefaultDevice {
        id: String,
    },

    // Playlist associada a uma fase; `None` remove a associação.
    SetPlaylistForPhase {
        phase: Phase,
        playlist_uri: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreOperation {
    Timer,
    SpotifyPlayback,
    SpotifyDevices,
    SpotifyPlaylists,
    SpotifySettings,
}

/// Acontecimentos pontuais publicados via `broadcast`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreEvent {
    SessionStarted {
        phase: Phase,
    },
    SessionEnded {
        phase: Phase,
    },
    Error {
        operation: CoreOperation,
        message: String,
    },
}
