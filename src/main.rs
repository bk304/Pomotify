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

    // Os tempos padrão são 25/5/15. Preferências salvas substituem esses
    // valores ao iniciar o Core.
    let config = CoreConfig::default();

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
