use keyring::Entry;
use thiserror::Error;

const SERVICE: &str = "CloudGalleryPc";
const USER: &str = "vault_vk_default";

#[derive(Debug, Error)]
pub enum SecretsError {
    #[error("keyring error: {0}")]
    Keyring(#[from] keyring::Error),
}

/// Сохранение/чтение/удаление VK-токена в Windows Credential Manager через keyring.
pub struct Secrets;

impl Secrets {
    /// Сохранить токен.
    pub fn set_token(token: &str) -> Result<(), SecretsError> {
        let kr = Entry::new(SERVICE, USER)?;
        kr.set_password(token).map_err(SecretsError::Keyring)?;
        Ok(())
    }

    /// Прочитать токен. Возвращает None, если токен не найден.
    pub fn get_token() -> Result<Option<String>, SecretsError> {
        let kr = Entry::new(SERVICE, USER)?;
        match kr.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretsError::Keyring(e)),
        }
    }

    /// Удалить токен.
    #[allow(dead_code)]
    pub fn delete_token() -> Result<(), SecretsError> {
        let kr = Entry::new(SERVICE, USER)?;
        kr.delete_password().map_err(SecretsError::Keyring)?;
        Ok(())
    }

    /// Проверка Presence токена (без возврата значения).
    pub fn has_token() -> Result<bool, SecretsError> {
        Ok(Self::get_token()?.is_some())
    }
}
