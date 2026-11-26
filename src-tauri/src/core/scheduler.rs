use crate::core::downloader::Downloader;
use crate::core::events::{ActiveDownloadInfo, StatusThrottler, SyncStatusEvent};
use crate::providers::CloudProvider;
use crate::storage::db::Db;
use std::sync::Arc;
use std::time::Duration;
use std::sync::RwLock;
use tokio::sync::{Mutex, watch};
use tokio::time::sleep;

#[derive(Debug, Clone, Default)]
pub struct SchedulerState {
    pub status: String,
    pub total_items: i64,
    pub downloaded_count: i64,
    pub pending_count: i64,
    pub deleted_locally_count: i64,
    pub error_count: i64,
    pub active_downloads: usize,
    pub active_downloads_list: Vec<ActiveDownloadInfo>,
    pub last_sync_at: i64,
    pub last_error: Option<String>,
    pub is_paused: bool,
    pub interval_minutes: u64,
}

pub struct Scheduler {
    db: Arc<Db>,
    provider: Arc<dyn CloudProvider>,
    downloader: Arc<Downloader>,
    token: Arc<RwLock<String>>,
    peer_id: Arc<RwLock<String>>,
    vault_id: String,
    interval_minutes: Arc<RwLock<u64>>,
    state: Arc<Mutex<SchedulerState>>,
    state_tx: watch::Sender<SchedulerState>,
    throttler: Arc<Mutex<StatusThrottler>>,
}

impl Scheduler {
    pub fn new(
        db: Arc<Db>,
        provider: Arc<dyn CloudProvider>,
        downloader: Arc<Downloader>,
        token: String,
        peer_id: String,
        vault_id: String,
        interval_minutes: u64,
    ) -> Self {
        let mut init_state = SchedulerState::default();
        init_state.interval_minutes = interval_minutes;
        let (state_tx, _) = watch::channel(init_state.clone());
        Self {
            db,
            provider,
            downloader,
            token: Arc::new(RwLock::new(token)),
            peer_id: Arc::new(RwLock::new(peer_id)),
            vault_id,
            interval_minutes: Arc::new(RwLock::new(interval_minutes)),
            state: Arc::new(Mutex::new(init_state)),
            state_tx,
            throttler: Arc::new(Mutex::new(StatusThrottler::new())),
        }
    }

    /// Обновить токен в рантайме (без перезапуска).
    pub fn update_token(&self, token: String) {
        let mut t = self.token.write().unwrap();
        *t = token;
    }

    /// Обновить peer_id в рантайме.
    pub fn update_peer_id(&self, peer_id: String) {
        let mut p = self.peer_id.write().unwrap();
        *p = peer_id;
    }

    /// Обновить интервал синхронизации в рантайме.
    pub fn update_interval(&self, interval_minutes: u64) {
        *self.interval_minutes.write().unwrap() = interval_minutes;
        if let Ok(mut s) = self.state.try_lock() {
            s.interval_minutes = interval_minutes;
            let _ = self.state_tx.send(s.clone());
        }
    }

    pub fn state_rx(&self) -> watch::Receiver<SchedulerState> {
        self.state_tx.subscribe()
    }

    pub fn state(&self) -> Arc<Mutex<SchedulerState>> {
        Arc::clone(&self.state)
    }

    pub async fn set_paused(&self, paused: bool) {
        let mut s = self.state.lock().await;
        s.is_paused = paused;
        s.status = if paused { "paused".into() } else { "idle".into() };
        let _ = self.state_tx.send(s.clone());
    }

    pub async fn is_paused(&self) -> bool {
        self.state.lock().await.is_paused
    }

    pub async fn sync_now(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        let mut s = self.state.lock().await;
        if s.status == "syncing" || s.status == "downloading" {
            return Err("уже выполняется синхронизация".into());
        }
        // Проверка наличия токена перед обращением к VK API.
        let token = self.token.read().unwrap().clone();
        if token.trim().is_empty() {
            s.status = "idle".into();
            s.last_error = Some("Токен VK не настроен — укажите в Настройки".into());
            let _ = self.state_tx.send(s.clone());
            drop(s);
            let _ = self.emit_status(app_handle).await;
            return Err("Токен VK не настроен — укажите в Настройки".into());
        }
        s.status = "syncing".into();
        s.last_error = None;
        drop(s);
        let _ = self.state_tx.send(self.state.lock().await.clone());
        let _ = self.emit_status(app_handle).await;

        let since = self.db.get_sync_cursor(&self.vault_id).unwrap_or(0);
        // Сбросить застрявшие с ошибкой элементы в pending, чтобы при повторном
        // запуске («Проверить сейчас» / «Повторить ошибки») они обновили URL
        // и начали скачиваться вместо того, чтобы застревать в ошибке.
        let reset_n = self.db.reset_errors_to_pending(&self.vault_id).unwrap_or(0);
        if reset_n > 0 {
            eprintln!("[Sync] Сброшено {} элементов из error в pending", reset_n);
        }
        // Сверить скачанные элементы с диском: если файл удалён пользователем —
        // вернуть в pending (или пометить deleted_locally, если перекачка отключена).
        let should_redownload = self.downloader.is_redownload_deleted_locally();
        let downloaded_items = self.db.get_downloaded_items(&self.vault_id).unwrap_or_default();
        for item in downloaded_items {
            let path = std::path::Path::new(&item.local_path);
            if item.local_path.is_empty() || !path.exists() {
                if should_redownload {
                    eprintln!(
                        "[Sync] Файл '{}' отсутствует на диске — возвращаем в очередь на скачивание",
                        item.title
                    );
                    let _ = self.db.mark_pending(&item.item_key);
                } else {
                    let _ = self.db.mark_deleted_locally(&item.item_key);
                }
            }
        }

        // Если перекачка удалённых разрешена — вернуть в очередь уже помеченные
        // как deleted_locally (например, после включения галочки в настройках).
        // Этот блок должен выполняться ДО get_pending_items, чтобы restored
        // элементы попали в очередь скачивания в этом же запуске sync_now.
        if should_redownload {
            let restored = self.db.reset_deleted_locally_to_pending(&self.vault_id).unwrap_or(0);
            if restored > 0 {
                eprintln!("[Sync] Восстановлено из deleted_locally в очередь pending: {}", restored);
            }
        }
        let peer_id = self.peer_id.read().unwrap().clone();
        eprintln!(
            "[Sync] Start sync for peer_id={}, since={}",
            peer_id, since
        );
        let items = self.provider.sync_incremental(&token, &peer_id, since).await;
        let items = match items {
            Ok(v) => {
                let doc_count = v.iter().filter(|it| !it.title.is_empty()).count();
                eprintln!(
                    "[Sync] Fetched batch: {} messages, found {} doc attachments",
                    v.len(),
                    doc_count
                );
                v
            }
            Err(e) => {
                eprintln!("[Sync Error] sync error: {}", e);
                let mut s = self.state.lock().await;
                s.status = "error".into();
                s.last_error = Some(format!("sync error: {}", e));
                let _ = self.state_tx.send(s.clone());
                drop(s);
                let _ = self.emit_status(app_handle).await;
                return Err(format!("sync error: {}", e));
            }
        };

        if let Some(max_msg) = items.iter().map(|i| i.msg_id).max() {
            let _ = self.db.upsert_vault(&self.vault_id, "vk", "VK", "{}", &max_msg.to_string());
        }

        let mut inputs = Vec::new();
        for it in &items {
            inputs.push(crate::storage::db::CloudItemInput {
                item_key: it.doc_key.clone(),
                remote_id: format!("doc{}_{}", it.owner_id, it.doc_id),
                msg_id: it.msg_id,
                title: it.title.clone(),
                size: it.size,
                ext: it.ext.clone(),
                date: it.date,
                text: it.text.clone(),
                tags_json: serde_json::to_string(&it.tags).unwrap_or_default(),
                url: it.url.clone(),
                provider_meta_json: serde_json::to_string(&it.provider_meta).unwrap_or_default(),
            });
        }
        if !inputs.is_empty() {
            let inserted = self.db.upsert_items(&self.vault_id, &inputs).unwrap_or(0);
            eprintln!(
                "[Sync] Upserted items into DB: total new = {}",
                inserted
            );
        } else {
            eprintln!("[Sync] Upserted items into DB: total new = 0");
        }

        let mut pending = self.db.get_pending_items(&self.vault_id).unwrap_or_default();
        if pending.is_empty() {
            let stats = self.db.get_stats(&self.vault_id).unwrap_or_default();
            if stats.error_count > 0 {
                let n = self.db.reset_errors_to_pending(&self.vault_id).unwrap_or(0);
                eprintln!(
                    "[Sync] В очереди пусто, но есть {} файлов со статусом error — сбрасываем их в pending и перезапускаем скачивание",
                    n
                );
                pending = self.db.get_pending_items(&self.vault_id).unwrap_or_default();
            }
        }
        eprintln!(
            "[Sync] Queueing downloads: {} items",
            pending.len()
        );

        {
            let active_list = self.downloader.get_active_downloads();
            let mut s = self.state.lock().await;
            s.status = "downloading".into();
            s.active_downloads = active_list.len();
            s.active_downloads_list = active_list;
            let stats = self.db.get_stats(&self.vault_id).unwrap_or_default();
            s.total_items = stats.total_items;
            s.downloaded_count = stats.downloaded_count;
            s.pending_count = stats.pending_count;
            s.deleted_locally_count = stats.deleted_locally_count;
            s.error_count = stats.error_count;
            s.last_sync_at = crate::core::events::StatusThrottler::now_ts();
            drop(s);
            let _ = self.state_tx.send(self.state.lock().await.clone());
            let _ = self.emit_status(app_handle).await;
        }

        if !pending.is_empty() {
            self.downloader.download_queue(
                pending,
                Some(self.on_complete_callback(app_handle.clone())),
                Some(self.progress_tick_callback(app_handle.clone())),
            ).await;
        }

        // download_queue await'ит все download-handles — очередь полностью завершена,
        // только теперь переводим в "idle" ("Спящий режим").
        {
            let active_list = self.downloader.get_active_downloads();
            let mut s = self.state.lock().await;
            s.status = "idle".into();
            s.active_downloads = active_list.len();
            s.active_downloads_list = active_list;
            let stats = self.db.get_stats(&self.vault_id).unwrap_or_default();
            s.total_items = stats.total_items;
            s.downloaded_count = stats.downloaded_count;
            s.pending_count = stats.pending_count;
            s.deleted_locally_count = stats.deleted_locally_count;
            s.error_count = stats.error_count;
            s.last_sync_at = crate::core::events::StatusThrottler::now_ts();
            drop(s);
            let _ = self.state_tx.send(self.state.lock().await.clone());
            let _ = self.emit_status(app_handle).await;
        }

        Ok(())
    }

    pub async fn retry_failed(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        let n = self.db.reset_errors_to_pending(&self.vault_id).unwrap_or(0);
        if n > 0 {
            let pending = self.db.get_pending_items(&self.vault_id).unwrap_or_default();
            {
                let active_list = self.downloader.get_active_downloads();
                let mut s = self.state.lock().await;
                s.status = "downloading".into();
                s.active_downloads = active_list.len();
                s.active_downloads_list = active_list;
                let _ = self.state_tx.send(s.clone());
            }
            let _ = self.emit_status(app_handle).await;
            if !pending.is_empty() {
                self.downloader.download_queue(
                    pending,
                    Some(self.on_complete_callback(app_handle.clone())),
                    Some(self.progress_tick_callback(app_handle.clone())),
                ).await;
            }
            {
                let active_list = self.downloader.get_active_downloads();
                let mut s = self.state.lock().await;
                s.status = "idle".into();
                s.active_downloads = active_list.len();
                s.active_downloads_list = active_list;
                let stats = self.db.get_stats(&self.vault_id).unwrap_or_default();
                s.total_items = stats.total_items;
                s.downloaded_count = stats.downloaded_count;
                s.pending_count = stats.pending_count;
                s.deleted_locally_count = stats.deleted_locally_count;
                s.error_count = stats.error_count;
                s.last_sync_at = crate::core::events::StatusThrottler::now_ts();
                drop(s);
                let _ = self.state_tx.send(self.state.lock().await.clone());
            }
        }
        self.emit_status(app_handle).await;
        Ok(())
    }

    pub async fn restore_deleted_locally(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        let n = self.db.reset_deleted_locally_to_pending(&self.vault_id).unwrap_or(0);
        if n > 0 {
            let pending = self.db.get_pending_items(&self.vault_id).unwrap_or_default();
            {
                let active_list = self.downloader.get_active_downloads();
                let mut s = self.state.lock().await;
                s.status = "downloading".into();
                s.active_downloads = active_list.len();
                s.active_downloads_list = active_list;
                let _ = self.state_tx.send(s.clone());
            }
            let _ = self.emit_status(app_handle).await;
            if !pending.is_empty() {
                self.downloader.download_queue(
                    pending,
                    Some(self.on_complete_callback(app_handle.clone())),
                    Some(self.progress_tick_callback(app_handle.clone())),
                ).await;
            }
            {
                let active_list = self.downloader.get_active_downloads();
                let mut s = self.state.lock().await;
                s.status = "idle".into();
                s.active_downloads = active_list.len();
                s.active_downloads_list = active_list;
                let stats = self.db.get_stats(&self.vault_id).unwrap_or_default();
                s.total_items = stats.total_items;
                s.downloaded_count = stats.downloaded_count;
                s.pending_count = stats.pending_count;
                s.deleted_locally_count = stats.deleted_locally_count;
                s.error_count = stats.error_count;
                s.last_sync_at = crate::core::events::StatusThrottler::now_ts();
                drop(s);
                let _ = self.state_tx.send(self.state.lock().await.clone());
            }
        }
        self.emit_status(app_handle).await;
        Ok(())
    }

    pub async fn emit_status(&self, app_handle: &tauri::AppHandle) {
        let stats = self.db.get_stats(&self.vault_id).unwrap_or_default();
        let s = self.state.lock().await.clone();
        let active_list = self.downloader.get_active_downloads();
        let event = SyncStatusEvent {
            state: s.status,
            total_items: stats.total_items,
            downloaded_count: stats.downloaded_count,
            pending_count: stats.pending_count,
            deleted_locally_count: stats.deleted_locally_count,
            error_count: stats.error_count,
            active_downloads: active_list.len(),
            active_downloads_list: active_list,
            last_sync_at: s.last_sync_at,
            last_error: s.last_error,
        };
        let mut throttler = self.throttler.lock().await;
        let _ = throttler.emit_if_ready(app_handle, "sync:status", event);
    }

    /// Колбэк, который downloader вызывает при изменении прогресса любого файла.
    /// Пересчитывает активные загрузки из downloader и эмитит статус с троттлингом.
    /// Если окно скрыто в трей, StatusThrottler пропускает emit (0% нагрузки на UI).
    pub fn progress_tick_callback(&self, app_handle: tauri::AppHandle) -> Arc<dyn Fn() + Send + Sync> {
        let app_handle = Arc::new(app_handle);
        let state = Arc::clone(&self.state);
        let state_tx = self.state_tx.clone();
        let db = Arc::clone(&self.db);
        let vault_id = self.vault_id.clone();
        let throttler = Arc::clone(&self.throttler);
        let downloader = Arc::clone(&self.downloader);
        Arc::new(move || {
            let app_handle = Arc::clone(&app_handle);
            let state = Arc::clone(&state);
            let state_tx = state_tx.clone();
            let db = Arc::clone(&db);
            let vault_id = vault_id.clone();
            let throttler = Arc::clone(&throttler);
            let downloader = Arc::clone(&downloader);
            tokio::spawn(async move {
                let active_list = downloader.get_active_downloads();
                let active_downloads = active_list.len();
                {
                    let mut s = state.lock().await;
                    s.active_downloads = active_downloads;
                    s.active_downloads_list = active_list.clone();
                    let _ = state_tx.send(s.clone());
                }
                let stats = db.get_stats(&vault_id).unwrap_or_default();
                let s = state.lock().await.clone();
                let event = SyncStatusEvent {
                    state: s.status,
                    total_items: stats.total_items,
                    downloaded_count: stats.downloaded_count,
                    pending_count: stats.pending_count,
                    deleted_locally_count: stats.deleted_locally_count,
                    error_count: stats.error_count,
                    active_downloads,
                    active_downloads_list: active_list,
                    last_sync_at: s.last_sync_at,
                    last_error: s.last_error,
                };
                let mut t = throttler.lock().await;
                let _ = t.emit_if_ready(&app_handle, "sync:status", event);
            });
        })
    }

    /// Один файл завершён (успех или ошибка): уменьшить active_downloads
    /// и разослать обновлённые счётчики в UI.
    pub async fn item_completed(&self, app_handle: &tauri::AppHandle) {
        let mut s = self.state.lock().await;
        if s.active_downloads > 0 {
            s.active_downloads -= 1;
        }
        let state = s.clone();
        drop(s);
        let _ = self.state_tx.send(state.clone());
        let _ = self.emit_status(app_handle).await;
    }

    /// Создать callback, который downloader вызывает после завершения каждого
    /// файла (успех или ошибка). Активные загрузки берутся из downloader
    /// (запись уже удалена guard'ом до вызова этого колбэка).
    fn on_complete_callback(&self, app_handle: tauri::AppHandle) -> Arc<dyn Fn() + Send + Sync> {
        self.progress_tick_callback(app_handle)
    }

    pub async fn run_loop(
        scheduler: Arc<Scheduler>,
        app_handle: tauri::AppHandle,
    ) {
        loop {
            {
                let s = scheduler.state.lock().await;
                let interval = *scheduler.interval_minutes.read().unwrap();
                if !s.is_paused && interval > 0 {
                    drop(s);
                    let _ = scheduler.sync_now(&app_handle).await;
                } else {
                    drop(s);
                }
            }
            let secs = *scheduler.interval_minutes.read().unwrap() as u64 * 60;
            sleep(Duration::from_secs(secs.max(1))).await;
        }
    }
}
