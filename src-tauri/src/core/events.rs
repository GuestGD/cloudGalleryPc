use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tauri::Emitter;

/// Троттлер для событий синхронизации: эмитит не чаще раз в MIN_INTERVAL_MS,
/// и только если главное окно сейчас открыто/существует.
pub struct StatusThrottler {
    min_interval_ms: u64,
    last_emit: Option<Instant>,
}

impl Default for StatusThrottler {
    fn default() -> Self {
        Self {
            min_interval_ms: 250,
            last_emit: None,
        }
    }
}

impl StatusThrottler {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn set_interval(&mut self, ms: u64) {
        self.min_interval_ms = ms;
    }

    /// Попробовать эмитит событие. Возвращает true, если событие было отправлено.
    /// Соблюдает троттлинг min_interval_ms.
    pub fn emit_if_ready<E: Clone + serde::Serialize + std::fmt::Debug>(
        &mut self,
        app_handle: &tauri::AppHandle,
        event: &str,
        payload: E,
    ) -> bool {
        let now = Instant::now();
        let ready = match self.last_emit {
            None => true,
            Some(last) => now.duration_since(last).as_millis() >= self.min_interval_ms as u128,
        };
        if !ready {
            return false;
        }
        let _ = app_handle.emit(event, payload);
        self.last_emit = Some(now);
        true
    }

    /// Принудительно отправить событие, игнорируя троттлинг.
    /// Использовать для финальных переходов статуса (idle / paused / error),
    /// чтобы фронтенд гарантированно получил конечное состояние.
    pub fn force_emit<E: Clone + serde::Serialize + std::fmt::Debug>(
        &mut self,
        app_handle: &tauri::AppHandle,
        event: &str,
        payload: E,
    ) -> bool {
        let now = Instant::now();
        let _ = app_handle.emit(event, payload);
        self.last_emit = Some(now);
        true
    }

    pub fn now_ts() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

/// Информация об одной активной загрузке для отображения прогресса на фронте.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ActiveDownloadInfo {
    pub item_key: String,
    pub title: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// Событие статуса синхронизации, отправляемое на фронт.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SyncStatusEvent {
    pub state: String,
    pub total_items: i64,
    pub downloaded_count: i64,
    pub pending_count: i64,
    pub deleted_locally_count: i64,
    pub error_count: i64,
    pub active_downloads: usize,
    pub active_downloads_list: Vec<ActiveDownloadInfo>,
    pub last_sync_at: i64,
    pub last_error: Option<String>,
}
