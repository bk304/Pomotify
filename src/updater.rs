
use axoupdater::{AxoUpdater, AxoupdateError};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Debug, Default)]
pub enum UpdateState {
    #[default]
    Hidden,
    Available,
    Installing,
    Installed,
    Failed(String),
}

impl UpdateState {
    pub fn banner_height(&self) -> u16 {
        match self {
            Self::Hidden => 0,
            Self::Failed(_) => 2,
            _ => 1,
        }
    }

    pub fn can_install(&self) -> bool {
        matches!(self, Self::Available)
    }

    pub fn can_dismiss(&self) -> bool {
        matches!(self, Self::Available | Self::Failed(_))
    }
}

enum UpdateCommand {
    Install,
    Dismiss,
}

pub struct UpdaterHandle {
    state_rx: watch::Receiver<UpdateState>,
    command_tx: mpsc::UnboundedSender<UpdateCommand>,
}

impl UpdaterHandle {
    /// Inicia a verificação de atualizações em uma tarefa independente.
    pub fn start() -> Self {
        let (state_tx, state_rx) = watch::channel(UpdateState::Hidden);
        let (command_tx, command_rx) = mpsc::unbounded_channel();

        tokio::spawn(run_update_monitor(command_rx, state_tx));

        Self {
            state_rx,
            command_tx,
        }
    }

    /// Receiver independente para acompanhar o estado do updater.
    pub fn subscribe(&self) -> watch::Receiver<UpdateState> {
        self.state_rx.clone()
    }

    /// Solicita a instalação da atualização disponível.
    pub fn request_install(&self) {
        let _ = self.command_tx.send(UpdateCommand::Install);
    }

    /// Dispensa o aviso de atualização.
    pub fn dismiss(&self) {
        let _ = self.command_tx.send(UpdateCommand::Dismiss);
    }
}

async fn run_update_monitor(
    mut command_rx: mpsc::UnboundedReceiver<UpdateCommand>,
    state_tx: watch::Sender<UpdateState>,
) {
    let mut updater = AxoUpdater::new_for(env!("CARGO_PKG_NAME"));

    // Sem receipt, não temos uma instalação gerenciada pelo cargo-dist.
    // Nesse caso, não tentamos atualizar o executável.
    match updater.load_receipt() {
        Ok(_) => {}
        Err(AxoupdateError::NoReceipt { .. }) => return,
        Err(error) => {
            state_tx.send_replace(UpdateState::Failed(error.to_string()));
            return;
        }
    }

    // A consulta à release ocorre assincronamente.
    let update_available = match updater.is_update_needed().await {
        Ok(available) => available,
        Err(error) => {
            state_tx.send_replace(UpdateState::Failed(error.to_string()));
            return;
        }
    };

    if !update_available {
        return;
    }

    state_tx.send_replace(UpdateState::Available);

    // Aguarda a decisão do usuário.
    match command_rx.recv().await {
        Some(UpdateCommand::Install) => {
            state_tx.send_replace(UpdateState::Installing);

            // Evita que a saída do instalador sobrescreva a TUI.
            updater.disable_installer_output();

            match updater.run().await {
                Ok(Some(_)) => {
                    state_tx.send_replace(UpdateState::Installed);
                }
                Ok(None) => {
                    state_tx.send_replace(UpdateState::Hidden);
                }
                Err(error) => {
                    state_tx.send_replace(UpdateState::Failed(error.to_string()));
                }
            }
        }
        Some(UpdateCommand::Dismiss) | None => {
            state_tx.send_replace(UpdateState::Hidden);
        }
    }
}

