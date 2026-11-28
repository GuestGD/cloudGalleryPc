use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

/// Описание документа, полученного от провайдера.
#[derive(Debug, Clone)]
pub struct RemoteDocItem {
    pub doc_key: String,   // doc{owner_id}_{doc_id}
    pub owner_id: i64,
    pub doc_id: i64,
    pub title: String,
    pub size: i64,
    pub ext: String,
    pub date: i64,
    pub text: String,
    pub tags: Vec<String>,
    pub msg_id: i64,
    pub url: String,
    pub provider_meta: Value,
}

/// Информация о подключении (результат test_connection).
#[derive(Debug, Clone)]
pub struct ConnectionInfo {
    pub group_name: String,
    pub is_closed: bool,
    pub peer_label: String,
}

/// Возможности провайдера.
#[derive(Debug, Clone)]
pub struct ProviderCapabilities {
    pub supports_streaming: bool,
    pub max_concurrent_downloads: usize,
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("rate limited, retry after {retry_after_secs} seconds")]
    RateLimited { retry_after_secs: u64 },
    #[error("download url expired")]
    UrlExpired,
    #[error("скачивание отменено пользователем")]
    Cancelled,
    #[error("fatal: {0}")]
    Fatal(String),
    #[error("network: {0}")]
    Network(String),
    #[error("not found")]
    NotFound,
}

pub mod vk;

pub type ProviderResult<T> = Result<T, ProviderError>;

#[async_trait]
pub trait CloudProvider: Send + Sync {
    fn name(&self) -> &str;
    fn capabilities(&self) -> ProviderCapabilities;

    /// Проверить токен и права, вернуть информацию о сообществе и получателе.
    async fn test_connection(&self, token: &str, group_id: &str, peer_id: &str) -> ProviderResult<ConnectionInfo>;

    /// Инкрементальная синхронизация документов.
    async fn sync_incremental(&self, token: &str, peer_id: &str, since_msg_id: i64) -> ProviderResult<Vec<RemoteDocItem>>;

    /// Обновить прямые URL для скачивания списка msg_id.
    async fn refresh_urls(&self, token: &str, peer_id: &str, msg_ids: &[i64]) -> ProviderResult<Vec<(i64, String)>>;

    /// Потоковое скачивание файла по URL в .part файл.
    /// `cancel` — сигнал отмены паузы: если получен `true`, поток должен
    /// немедленно прерваться с ProviderError::Cancelled.
    async fn download_stream(
        &self,
        url: &str,
        dest_part_path: &str,
        on_progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
        cancel: Option<tokio::sync::watch::Receiver<bool>>,
        resume_from: Option<u64>,
    ) -> ProviderResult<u64>;
}
