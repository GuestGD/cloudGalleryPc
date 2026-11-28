use crate::core::downloader::Downloader;
use crate::core::events::{ActiveDownloadInfo, StatusThrottler, SyncStatusEvent};
use crate::providers::CloudProvider;
use crate::storage::db::Db;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::sync::RwLock;
use tokio::sync::{Mutex, Notify, watch};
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
    last_tray_tooltip: Arc<std::sync::Mutex<(String, Option<Instant>)>>,
    sync_run_lock: Arc<Mutex<()>>,
    schedule_notify: Arc<Notify>,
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
            last_tray_tooltip: Arc::new(std::sync::Mutex::new((String::new(), None))),
            sync_run_lock: Arc::new(Mutex::new(())),
            schedule_notify: Arc::new(Notify::new()),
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
        let prev = {
            let mut guard = self.interval_minutes.write().unwrap();
            let old = *guard;
            *guard = interval_minutes;
            old
        };
        if let Ok(mut s) = self.state.try_lock() {
            s.interval_minutes = interval_minutes;
            let _ = self.state_tx.send(s.clone());
        }
        if prev != interval_minutes {
            self.schedule_notify.notify_one();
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

    /// Поставить на паузу: статус «paused», мгновенная остановка всех
    /// активных HTTP-потоков через downloader.cancel(), очистка списка
    /// активных загрузок (чтобы полоски прогресса не висели), затем эмит
    /// статуса в UI.
    pub async fn pause_sync(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        let mut s = self.state.lock().await;
        s.is_paused = true;
        s.status = "paused".into();
        s.active_downloads_list.clear();
        s.active_downloads = 0;
        let _ = self.state_tx.send(s.clone());
        drop(s);
        self.downloader.cancel();
        self.emit_status_forced(app_handle).await;
        Ok(())
    }

    /// Снять с паузы: сбрасываем флаг отмены, переводим статус в «idle» и
    /// запускаем полную фоновую синхронизацию (VK API + скачивание pending)
    /// через sync_now, чтобы IPC-команда сразу вернулась Ok(()).
    pub async fn resume_sync(self: Arc<Self>, app_handle: &tauri::AppHandle) -> Result<(), String> {
        {
            let mut s = self.state.lock().await;
            s.status = "idle".into();
            s.last_error = None;
            s.is_paused = false;
            let _ = self.state_tx.send(s.clone());
        }

        let self_arc = Arc::clone(&self);
        let app = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let _ = self_arc.sync_now(&app).await;
        });

        Ok(())
    }

    /// Установить статус «idle» и разослать его в UI, только если не на паузе.
    /// Финальный переход статуса всегда отправляется без троттлинга, чтобы
    /// фронтенд гарантированно получил «idle» после завершения скачивания.
    async fn set_idle_if_not_paused(&self, app_handle: &tauri::AppHandle) {
        let active_list = self.downloader.get_active_downloads();
        let mut s = self.state.lock().await;
        if s.status != "paused" {
            s.status = "idle".into();
        }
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
        self.emit_status_forced(app_handle).await;
    }

    /// Как emit_status, но без троттлинга — для гарантированной доставки
    /// финального состояния (idle / paused / error) на frontend.
    async fn emit_status_forced(&self, app_handle: &tauri::AppHandle) {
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
        let tip = crate::core::tray::format_tray_tooltip(&event);
        let state = event.state.clone();
        let mut throttler = self.throttler.lock().await;
        let _ = throttler.force_emit(app_handle, "sync:status", event);
        Self::update_tray_tooltip_throttled(app_handle, &tip, &state, &self.last_tray_tooltip);
    }

    pub async fn sync_now(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        {
            let s = self.state.lock().await;
            if s.status == "syncing" || s.status == "downloading" {
                return Err("уже выполняется синхронизация".into());
            }
        }
        // Дожидаемся полного выхода предыдущей очереди (например, сразу после паузы),
        // прежде чем сбрасывать флаг отмены и запускать новую синхронизацию.
        let _run_guard = self.sync_run_lock.lock().await;
        self.downloader.reset_cancel();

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
        // Ручной запуск синхронизации («Проверить сейчас» / «Продолжить»)
        // снимает паузу, чтобы оставшиеся pending-файлы докачались и фоновый
        // run_loop мог возобновить автосинхронизацию.
        s.is_paused = false;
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
                self.emit_status_forced(app_handle).await;
                return Err(format!("sync error: {}", e));
            }
        };

        if let Some(max_msg) = items.iter().map(|i| i.msg_id).max() {
            let _ = self.db.update_sync_cursor(&self.vault_id, &max_msg.to_string());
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

        // Пауза могла быть нажата, пока шла синхронизация истории ВК (этот
        // этап не прерывается мгновенно). В таком случае не запускаем
        // скачивание: файлы остаются в pending до «Продолжить» / «Проверить
        // сейчас», иначе пауза терялась бы при старте очереди.
        if self.is_paused().await {
            eprintln!("[Sync] Пауза во время синхронизации — скачивание не запускаем");
            self.set_idle_if_not_paused(app_handle).await;
            return Ok(());
        }

        // Сбрасываем флаг отмены перед стартом очереди, чтобы пауза из
        // предыдущего запуска не блокировала этот.
        self.downloader.reset_cancel();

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
        // Переводим в "idle" только если не на паузе (иначе статус остаётся "paused").
        self.set_idle_if_not_paused(app_handle).await;

        Ok(())
    }

    pub async fn retry_failed(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        let n = self.db.reset_errors_to_pending(&self.vault_id).unwrap_or(0);
        if n > 0 {
            // Ручной повтор ошибок — снимаем флаг отмены от прошлой паузы.
            self.downloader.reset_cancel();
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
            // Переводим в "idle" только если не на паузе.
            self.set_idle_if_not_paused(app_handle).await;
        }
        self.emit_status(app_handle).await;
        Ok(())
    }

    pub async fn restore_deleted_locally(&self, app_handle: &tauri::AppHandle) -> Result<(), String> {
        let n = self.db.reset_deleted_locally_to_pending(&self.vault_id).unwrap_or(0);
        if n > 0 {
            // Ручное восстановление — снимаем флаг отмены от прошлой паузы.
            self.downloader.reset_cancel();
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
            // Переводим в "idle" только если не на паузе.
            self.set_idle_if_not_paused(app_handle).await;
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
        let tip = crate::core::tray::format_tray_tooltip(&event);
        let state = event.state.clone();
        let mut throttler = self.throttler.lock().await;
        let _ = throttler.emit_if_ready(app_handle, "sync:status", event);
        Self::update_tray_tooltip_throttled(app_handle, &tip, &state, &self.last_tray_tooltip);
    }

    /// Колбэк, который downloader вызывает при изменении прогресса любого файла.
    /// Пересчитывает активные загрузки из downloader и эмитит статус с троттлингом.
    /// Если окно скрыто в трей, StatusThrottler пропускает emit (0% нагрузки на UI).
    pub fn progress_tick_callback(&self, app_handle: tauri::AppHandle) -> Arc<dyn Fn() + Send + Sync> {
        Self::progress_tick_callback_inner(
            app_handle,
            Arc::clone(&self.state),
            self.state_tx.clone(),
            Arc::clone(&self.db),
            self.vault_id.clone(),
            Arc::clone(&self.throttler),
            Arc::clone(&self.downloader),
            Arc::clone(&self.last_tray_tooltip),
        )
    }

    /// Колбэк прогресса для download_queue: пересчитывает активные загрузки и
    /// эмитит статус с троттлингом. Вынесена в отдельную функцию, чтобы
    /// spawned-задача в resume_sync могла использовать её без &self.
    fn progress_tick_callback_inner(
        app_handle: tauri::AppHandle,
        state: Arc<Mutex<SchedulerState>>,
        state_tx: watch::Sender<SchedulerState>,
        db: Arc<Db>,
        vault_id: String,
        throttler: Arc<Mutex<StatusThrottler>>,
        downloader: Arc<Downloader>,
        last_tray_tooltip: Arc<std::sync::Mutex<(String, Option<Instant>)>>,
    ) -> Arc<dyn Fn() + Send + Sync> {
        Arc::new(move || {
            let app_handle = app_handle.clone();
            let state = Arc::clone(&state);
            let state_tx = state_tx.clone();
            let db = Arc::clone(&db);
            let vault_id = vault_id.clone();
            let throttler = Arc::clone(&throttler);
            let downloader = Arc::clone(&downloader);
            let last_tray_tooltip = Arc::clone(&last_tray_tooltip);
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
                let tip = crate::core::tray::format_tray_tooltip(&event);
                let state = event.state.clone();
                let mut t = throttler.lock().await;
                let _ = t.emit_if_ready(&app_handle, "sync:status", event);
                Self::update_tray_tooltip_throttled(&app_handle, &tip, &state, &last_tray_tooltip);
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

    /// Обновить tooltip трея с троттлингом (не чаще 800 мс) и мгновенно при
    /// переходе в не-downloading статус (idle / paused / syncing / error).
    /// Работает независимо от того, открыто ли главное окно.
    fn update_tray_tooltip_throttled(
        app_handle: &tauri::AppHandle,
        tip: &str,
        state: &str,
        last: &Arc<std::sync::Mutex<(String, Option<Instant>)>>,
    ) {
        let mut guard = match last.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if tip == guard.0 {
            return; // текст не изменился — ничего не шлём в трей
        }
        let now = Instant::now();
        let elapsed_ms = guard
            .1
            .map(|t| now.duration_since(t).as_millis())
            .unwrap_or(u128::MAX);
        let is_non_downloading = matches!(state, "idle" | "paused" | "syncing" | "error");
        if elapsed_ms < 800 && !is_non_downloading {
            return; // троттлинг 800 мс
        }
        guard.0 = tip.to_string();
        guard.1 = Some(now);
        drop(guard);
        crate::core::tray::update_tray_tooltip(app_handle, &tip);
    }

    pub async fn run_loop(
        scheduler: Arc<Scheduler>,
        app_handle: tauri::AppHandle,
    ) {
        loop {
            let (is_paused, interval) = {
                let s = scheduler.state.lock().await;
                let interval = *scheduler.interval_minutes.read().unwrap();
                (s.is_paused, interval)
            };

            if !is_paused && interval > 0 {
                let _ = scheduler.sync_now(&app_handle).await;
            }

            let interval_after = *scheduler.interval_minutes.read().unwrap();
            if interval_after == 0 {
                scheduler.schedule_notify.notified().await;
            } else {
                let secs = interval_after * 60;
                tokio::select! {
                    _ = sleep(Duration::from_secs(secs)) => {}
                    _ = scheduler.schedule_notify.notified() => {}
                }
            }
        }
    }
}
