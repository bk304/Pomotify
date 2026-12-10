use trata::trata;

mod core;
mod events;
mod tui;
mod updater;

use clap::Parser;
use std::io;

use crate::core::{Core, CoreConfig};
use crate::events::CoreCommand;
use crate::updater::UpdaterHandle;

#[derive(Parser)]
#[command(version, about)]
struct Args;

#[tokio::main]
async fn main() -> io::Result<()> {
    let _args = Args::parse();
    env_logger::init();

    // Mantém os tempos curtos do main.rs original para facilitar os testes.
    // Altere para 25/5/15 quando quiser usar a configuração Pomodoro usual.
    let config = CoreConfig {
        timer: trata::Config {
            work_length_minutes: 1,
            short_break_length_minutes: 1,
            long_break_length_minutes: 1,
            has_long_break: true,
            timer_mode_will_rollover: false,
            work_sessions_before_long_break: 2,
        },
        ..CoreConfig::default()
    };

    // A autenticação do Spotify ocorre antes de a TUI assumir o terminal,
    // pois o fluxo PKCE do rspotify lê o redirect URI da entrada padrão.
    let core = Core::start(config).await.map_err(io::Error::other)?;

    let updater = UpdaterHandle::start();

    core.send(CoreCommand::StartTimer)
        .await
        .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error))?;

    let result = tui::run(core.clone(), updater).await;

    // O ciclo de vida do core pertence à aplicação, não à interface.
    // Também executa quando a TUI retorna por erro de I/O.
    core.shutdown().await;

    result
}
