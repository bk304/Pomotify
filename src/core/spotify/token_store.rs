use keyring::{Entry, Error as KeyringError};
use rspotify::{CallbackError, Token, TokenCallback};

const SERVICE: &str = "Pomotify";

#[derive(Clone)]
pub(super) struct TokenStore {
    username: String,
}

impl TokenStore {
    pub(super) fn new(client_id: &str) -> Self {
        Self {
            username: client_id.to_owned(),
        }
    }

    fn entry(&self) -> Result<Entry, String> {
        Entry::new(SERVICE, &self.username)
            .map_err(|error| format!("Falha ao acessar o Keyring: {error}"))
    }

    pub(super) fn load(&self) -> Result<Option<Token>, String> {
        let entry = self.entry()?;

        let serialized = match entry.get_password() {
            Ok(serialized) => serialized,
            Err(KeyringError::NoEntry) => return Ok(None),
            Err(error) => {
                return Err(format!("Falha ao ler o token do Keyring: {error}"));
            }
        };

        let token = serde_json::from_str(&serialized)
            .map_err(|error| format!("Token armazenado inválido: {error}"))?;

        Ok(Some(token))
    }

    pub(super) fn clear(&self) -> Result<(), String> {
        let entry = self.entry()?;

        match entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(format!("Falha ao remover o token do Keyring: {error}")),
        }
    }

    fn save(&self, token: &Token) -> Result<(), String> {
        let serialized = serde_json::to_string(token)
            .map_err(|error| format!("Falha ao serializar o token: {error}"))?;

        self.entry()?
            .set_password(&serialized)
            .map_err(|error| format!("Falha ao salvar o token no Keyring: {error}"))
    }

    pub(super) fn callback(&self) -> TokenCallback {
        let store = self.clone();

        TokenCallback(Box::new(move |token| {
            store.save(&token).map_err(CallbackError::CustomizedError)
        }))
    }
}
