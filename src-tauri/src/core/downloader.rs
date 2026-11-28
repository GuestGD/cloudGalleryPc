use crate::core::events::ActiveDownloadInfo;
use crate::core::organizer::build_download_path;
use crate::providers::{CloudProvider, ProviderError};
use crate::storage::db::{CloudItemRow, Db};
use serde_json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::fs;
use tokio::sync::{Semaphore, watch};

const PART_SUFFIX: &str = ".part";

/// Результат загрузки одного файла. Отмена не считается ошибкой: элемент
/// остаётся в БД со статусом pending и будет докачан после «Продолжить».
#[derive(Debug, Clone, PartialEq, Eq)]
enum DownloadOutcome {
    Cancelled,
    Failed(String),
}

pub struct Downloader {
    db: Arc<Db>,
    provider: Arc<dyn CloudProvider>,
    token: Arc<RwLock<String>>,
    peer_id: Arc<RwLock<String>>,
    vault_id: String,
    download_dir: Arc<RwLock<String>>,
    organize_mode: Arc<RwLock<String>>,
    semaphore: Arc<Semaphore>,
    redownload_deleted_locally: Arc<RwLock<bool>>,
    cancel_tx: watch::Sender<bool>,
    /// Текущие активные загрузки: item_key -> информация о прогрессе.
    /// std::sync::Mutex (не async), не удерживать через .await.
    active_items: Arc<Mutex<HashMap<String, ActiveDownloadInfo>>>,
}

impl Downloader {
    pub fn new(
        db: Arc<Db>,
        provider: Arc<dyn CloudProvider>,
        token: String,
        peer_id: String,
        vault_id: String,
        download_dir: String,
        max_concurrent: usize,
        redownload_deleted_locally: bool,
        organize_mode: String,
    ) -> Self {
        Self {
            db,
            provider,
            token: Arc::new(RwLock::new(token)),
            peer_id: Arc::new(RwLock::new(peer_id)),
            vault_id,
            download_dir: Arc::new(RwLock::new(download_dir)),
            organize_mode: Arc::new(RwLock::new(organize_mode)),
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            redownload_deleted_locally: Arc::new(RwLock::new(redownload_deleted_locally)),
            cancel_tx: watch::channel(false).0,
            active_items: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Обновить токен в рантайме.
    pub fn update_token(&self, token: String) {
        let mut t = self.token.write().unwrap();
        *t = token;
    }

    /// Обновить peer_id в рантайме.
    pub fn update_peer_id(&self, peer_id: String) {
        let mut p = self.peer_id.write().unwrap();
        *p = peer_id;
    }

    /// Обновить папку загрузок в рантайме.
    pub fn update_download_dir(&self, download_dir: String) {
        let mut d = self.download_dir.write().unwrap();
        *d = download_dir;
    }

    /// Обновить флаг перекачки удалённых локально в рантайме.
    pub fn update_redownload_deleted_locally(&self, flag: bool) {
        let mut f = self.redownload_deleted_locally.write().unwrap();
        *f = flag;
    }

    /// Текущее значение флага перекачки удалённых локально.
    pub fn redownload_deleted_locally(&self) -> bool {
        *self.redownload_deleted_locally.read().unwrap()
    }

    /// Текущее значение флага перекачки удалённых локально (именованный геттер для scheduler).
    pub fn is_redownload_deleted_locally(&self) -> bool {
        *self.redownload_deleted_locally.read().unwrap()
    }

    /// Возвращает список активных загрузок, отсортированный по названию файла.
    pub fn get_active_downloads(&self) -> Vec<ActiveDownloadInfo> {
        let map = self.active_items.lock().unwrap();
        let mut v: Vec<ActiveDownloadInfo> = map.values().cloned().collect();
        v.sort_by(|a, b| a.title.cmp(&b.title));
        v
    }

    /// Обновить режим организации папок в рантайме.
    pub fn update_organize_mode(&self, mode: String) {
        let mut m = self.organize_mode.write().unwrap();
        *m = mode;
    }

    pub fn cancel_rx(&self) -> watch::Receiver<bool> {
        self.cancel_tx.subscribe()
    }

    /// Запросить отмену всех текущих загрузок (сигнал во все cancel_rx).
    ///
    /// Важно: используем `send_replace`, а не `send`. `send` завершается
    /// ошибкой и НЕ сохраняет значение, если в этот момент нет ни одного
    /// получателя (все задачи загрузки уже завершились). После паузы это
    /// оставляло флаг `true` навсегда, и следующая очередь (`download_queue`)
    /// сразу завершалась, даже не начав скачивание.
    pub fn cancel(&self) {
        self.cancel_tx.send_replace(true);
    }

    pub fn request_cancel(&self) {
        self.cancel_tx.send_replace(true);
    }

    pub fn reset_cancel(&self) {
        self.cancel_tx.send_replace(false);
    }

    pub async fn download_queue(
        &self,
        items: Vec<CloudItemRow>,
        on_complete: Option<Arc<dyn Fn() + Send + Sync>>,
        on_progress_tick: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        // Флаг отмены сбрасывает вызывающий код (reset_cancel) непосредственно
        // перед запуском очереди. Здесь его сбрасывать нельзя: пауза могла
        // быть нажата уже после проверки статуса, и очередь не должна её
        // молча отменять.

        // Убедиться, что папка загрузок существует на диске.
        let download_dir = self.download_dir.read().unwrap().clone();
        if !download_dir.is_empty() {
            if let Err(e) = tokio::fs::create_dir_all(&download_dir).await {
                eprintln!(
                    "[Downloader] Failed to create download dir '{}': {}",
                    download_dir, e
                );
            } else {
                eprintln!(
                    "[Downloader] Ensured download dir exists: {}",
                    download_dir
                );
            }
        }

        let mut handles = Vec::new();
        // Один получатель на весь цикл — проверяем флаг отмены паузой
        // перед взятием семафора и сразу после (аксесوار может прийти
        // пока задача ждала освобождения семафора).
        let queue_cancel_rx = self.cancel_tx.subscribe();
        for item in items {
            if *queue_cancel_rx.borrow() {
                break;
            }
            let permit = self.semaphore.clone().acquire_owned().await;
            if *queue_cancel_rx.borrow() {
                break;
            }
            let dl = Self {
                db: Arc::clone(&self.db),
                provider: Arc::clone(&self.provider),
                token: self.token.clone(),
                peer_id: self.peer_id.clone(),
                vault_id: self.vault_id.clone(),
                download_dir: self.download_dir.clone(),
                organize_mode: Arc::clone(&self.organize_mode),
                semaphore: Arc::clone(&self.semaphore),
                redownload_deleted_locally: Arc::clone(&self.redownload_deleted_locally),
                cancel_tx: self.cancel_tx.clone(),
                active_items: Arc::clone(&self.active_items),
            };
            let mut cancel_rx = self.cancel_tx.subscribe();
            let on_complete = on_complete.clone();
            let on_progress_tick = on_progress_tick.clone();
            let active_items = Arc::clone(&self.active_items);
            let item_key = item.item_key.clone();
            let item_title = item.title.clone();
            let item_size = item.size.max(0) as u64;
            handles.push(tokio::spawn(async move {
                let _permit = permit;
                // Зарегистрировать файл как активную загрузку перед стартом.
                {
                    let mut map = active_items.lock().unwrap();
                    map.insert(
                        item_key.clone(),
                        ActiveDownloadInfo {
                            item_key: item_key.clone(),
                            title: item_title.clone(),
                            downloaded_bytes: 0,
                            total_bytes: item_size,
                        },
                    );
                }
                // Гарантированно удалить запись при любом выходе из задачи
                // (успех, ошибка, отмена) — до вызова on_complete.
                let _guard = ActiveGuard {
                    active_items: Arc::clone(&active_items),
                    item_key: item_key.clone(),
                };
                let res = dl
                    .download_one(item.clone(), &mut cancel_rx, on_progress_tick)
                    .await;
                match &res {
                    Err(DownloadOutcome::Failed(e)) => {
                        eprintln!("[Downloader Error] '{}': {}", item.title, e);
                    }
                    Err(DownloadOutcome::Cancelled) => {
                        // Отмена пользователем (пауза) — не ошибка. Элемент
                        // остаётся в БД со статусом pending и докачается после
                        // нажатия «Продолжить»; mark_error не вызываем.
                        eprintln!("[Downloader] '{}': отменено пользователем", item.title);
                    }
                    Ok(()) => {}
                }
                drop(_guard);
                // Сообщить планировщику, что файл завершён (успех или ошибка),
                // чтобы счётчики в UI обновились в реальном времени.
                if let Some(cb) = &on_complete {
                    cb();
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }

    }

    async fn download_one(
        &self,
        item: CloudItemRow,
        cancel_rx: &mut watch::Receiver<bool>,
        on_progress_tick: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<(), DownloadOutcome> {
        // Проверка: уже скачан и файл существует с тем же размером.
        if !item.local_path.is_empty() {
            let p = Path::new(&item.local_path);
            if p.exists() {
                if let Ok(meta) = fs::metadata(p).await {
                    let size = meta.len();
                    if size == item.size as u64 {
                        let _ = self.db.mark_downloaded(&item.item_key, &item.local_path);
                        return Ok(());
                    }
                    // Огрызок: файл существует, но намного меньше ожидаемого — удалить и перекачать.
                    if item.size > 1_000_000 && size < 100_000 {
                        let _ = fs::remove_file(p).await;
                    }
                }
            } else if !self.is_redownload_deleted_locally() {
                // Пользователь запретил докачивать удалённые файлы вручную.
                let _ = self.db.mark_deleted_locally(&item.item_key);
                return Ok(());
            }
        }

        let token = self.token.read().unwrap().clone();
        let peer_id = self.peer_id.read().unwrap().clone();
        if peer_id.trim().is_empty() {
            let msg = "peer_id не задан — невозможно обновить URL документа".to_string();
            eprintln!("[Downloader Error] '{}': {}", item.title, msg);
            let _ = self.db.mark_error(&item.item_key, &msg);
            return Err(DownloadOutcome::Failed(msg));
        }
        // Если URL уже сохранён при синхронизации — качаем сразу по нему,
        // не обращаясь к VK API.
        let mut url = item.url.clone();
        if url.is_empty() {
            let refreshed = self.provider.refresh_urls(&token, &peer_id, &[item.msg_id]).await;
            match refreshed {
                Ok(v) => {
                    if let Some((_, fresh_url)) =
                        v.into_iter().find(|(id, _)| *id == item.msg_id)
                    {
                        // Сохраняем свежий URL в базе, чтобы при повторных запусках
                        // не запрашивать его у VK API заново.
                        let _ = self.db.update_item_url(&item.item_key, &fresh_url);
                        url = fresh_url;
                    } else {
                        let msg = "не удалось получить URL документа".to_string();
                        eprintln!("[Downloader Error] '{}': {}", item.title, msg);
                        let _ = self.db.mark_error(&item.item_key, &msg);
                        return Err(DownloadOutcome::Failed(msg));
                    }
                }
                Err(e) => {
                    let msg = format!("refresh_urls: {}", e);
                    eprintln!("[Downloader Error] '{}': {}", item.title, msg);
                    let _ = self.db.mark_error(&item.item_key, &msg);
                    return Err(DownloadOutcome::Failed(msg));
                }
            }
        }

        let download_dir = self.download_dir.read().unwrap().clone();
        let organize_mode = self.organize_mode.read().unwrap().clone();
        // Теги из товара (хранятся как JSON-массив строк в tags_json).
        let tags: Vec<String> = serde_json::from_str(&item.tags_json).unwrap_or_default();
        // Итоговый путь + .part.
        let final_path = build_download_path(
            &download_dir,
            &organize_mode,
            &item.title,
            &item.ext,
            &item.item_key,
            item.date,
            &tags,
        );
        let part_path = format!("{}{}", final_path.display(), PART_SUFFIX);

        // Родительские подпапки должны существовать на диске перед созданием .part файла,
        // иначе download_stream упадёт с "cannot create part file".
        if let Some(parent) = final_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| DownloadOutcome::Failed(format!("Не удалось создать папку {:?}: {}", parent, e)))?;
        }

        eprintln!(
            "[Downloader] Starting download: {} -> {}",
            item.title, final_path.display()
        );

        let expected_size = item.size.max(0) as u64;
        let mut url_refreshed = false;
        let mut network_attempts: u32 = 0;
        loop {
            if *cancel_rx.borrow() {
                // Не удаляем .part при паузе — файл докачается после «Продолжить».
                return Err(DownloadOutcome::Cancelled);
            }

            // Точка докачки пересчитывается перед каждой попыткой: после
            // сетевого обрыва .part мог отрасти на несколько чанков.
            let resume_from = if expected_size > 0 {
                match fs::metadata(&part_path).await {
                    Ok(meta) => {
                        let len = meta.len();
                        if len >= expected_size {
                            // .part уже весит как ожидаемый файл (или больше) —
                            // значит он битый, качаем с нуля.
                            let _ = fs::remove_file(&part_path).await;
                            None
                        } else if len > 0 {
                            Some(len)
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            } else {
                None
            };
            if let Some(offset) = resume_from {
                eprintln!("[Downloader] Докачка '{}' с {} байт", item.title, offset);
                {
                    let mut map = self.active_items.lock().unwrap();
                    if let Some(info) = map.get_mut(&item.item_key) {
                        info.downloaded_bytes = offset;
                    }
                }
                if let Some(cb) = &on_progress_tick {
                    cb();
                }
            }

            // Прогресс-колбэк с троттлингом (~250 мс): обновляет active_items и
            // вызывает on_progress_tick не чаще раза в 250 мс (или при завершении).
            let on_progress_tick = on_progress_tick.clone();
            let active_items = Arc::clone(&self.active_items);
            let item_key = item.item_key.clone();
            let total_bytes = item.size.max(0) as u64;
            let last_tick = Arc::new(Mutex::new(Instant::now()));
            let progress_cb: Box<dyn Fn(u64, u64) + Send + Sync> =
                Box::new(move |done: u64, total: u64| {
                    let total = if total == 0 { total_bytes } else { total };
                    {
                        let mut map = active_items.lock().unwrap();
                        if let Some(info) = map.get_mut(&item_key) {
                            info.downloaded_bytes = done;
                            info.total_bytes = total;
                        }
                    }
                    let ready = {
                        let mut last = last_tick.lock().unwrap();
                        let now = Instant::now();
                        let elapsed = now.duration_since(*last).as_millis() >= 250;
                        let finished = total > 0 && done >= total;
                        if elapsed || finished {
                            *last = now;
                            true
                        } else {
                            false
                        }
                    };
                    if ready {
                        if let Some(cb) = &on_progress_tick {
                            cb();
                        }
                    }
                });

            let res = self
                .provider
                .download_stream(
                    &url,
                    &part_path,
                    Some(progress_cb),
                    Some(cancel_rx.clone()),
                    resume_from,
                )
                .await;
            match res {
                Ok(size) => {
                    // Если ожидаемый размер известен (> 0), скачанный файл не должен
                    // быть в разы меньше — защита от HTML-заглушек вместо медиафайла.
                    if item.size > 0 && size < (item.size as u64) / 2 && size < 1_000_000 {
                        let _ = fs::remove_file(&part_path).await;
                        let msg = format!(
                            "Файл повреждён или недокачан: получено {} байт из {}",
                            size, item.size
                        );
                        eprintln!("[Downloader Error] '{}': {}", item.title, msg);
                        let _ = self.db.mark_error(&item.item_key, &msg);
                        return Err(DownloadOutcome::Failed(msg));
                    }
                    let rename_result = fs::rename(&part_path, &final_path).await;
                    if rename_result.is_err() {
                        // Fallback для Windows: copy + delete (освобождает файл,
                        // захваченный индексатором Explorer — os error 87).
                        if let Err(e) = fs::copy(&part_path, &final_path).await {
                            let _ = fs::remove_file(&part_path).await;
                            let msg = format!("save error: {}", e);
                            eprintln!("[Downloader Error] '{}': {}", item.title, msg);
                            let _ = self.db.mark_error(&item.item_key, &msg);
                            return Err(DownloadOutcome::Failed(msg));
                        }
                        let _ = fs::remove_file(&part_path).await;
                    }
                    let _ = self.db.mark_downloaded(&item.item_key, final_path.to_str().unwrap_or(""));
                    eprintln!(
                        "[Downloader] Finished: {}",
                        item.title
                    );
                    return Ok(());
                }
                Err(e) => {
                    // Отмена пользователем (пауза) — не ошибка: .part сохраняем
                    // для докачки через Range после нажатия «Продолжить».
                    if matches!(e, ProviderError::Cancelled) {
                        return Err(DownloadOutcome::Cancelled);
                    }
                    // Сетевой обрыв — не помечаем ошибкой сразу, пробуем ещё раз.
                    // .part файл не удаляем: следующая попытка докачается с того же места.
                    if matches!(e, ProviderError::Network(_)) && network_attempts < 3 {
                        network_attempts += 1;
                        eprintln!(
                            "[Downloader] Сетевой обрыв для '{}', попытка {}/3, повтор через 2с...",
                            item.title, network_attempts
                        );
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        continue;
                    }

                    let msg = provider_error_message(&e);
                    let lower = msg.to_lowercase();
                    let is_expired = matches!(e, ProviderError::UrlExpired)
                        || lower.contains("403")
                        || lower.contains("404")
                        || lower.contains("url expired");

                    if is_expired && !url_refreshed {
                        if let Ok(v) =
                            self.provider.refresh_urls(&token, &peer_id, &[item.msg_id]).await
                        {
                            if let Some((_, fresh_url)) =
                                v.into_iter().find(|(id, _)| *id == item.msg_id)
                            {
                                if fresh_url != url {
                                    // Не удаляем .part: после долгой паузы URL мог протухнуть,
                                    // но по свежему URL можно продолжить докачку с того же смещения.
                                    eprintln!(
                                        "[Downloader] Refreshed expired URL for '{}', retrying...",
                                        item.title
                                    );
                                    let _ = self.db.update_item_url(&item.item_key, &fresh_url);
                                    url_refreshed = true;
                                    url = fresh_url;
                                    continue;
                                }
                            }
                        }
                    }

                    let _ = fs::remove_file(&part_path).await;
                    eprintln!("[Downloader Error] '{}': {}", item.title, msg);
                    let _ = self.db.mark_error(&item.item_key, &msg);
                    return Err(DownloadOutcome::Failed(msg));
                }
            }
    }
}
}

/// Guard, гарантирующий удаление записи об активной загрузке при любом выходе
/// из задачи (успех, ошибка, отмена).
struct ActiveGuard {
    active_items: Arc<Mutex<HashMap<String, ActiveDownloadInfo>>>,
    item_key: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let _ = self.active_items.lock().unwrap().remove(&self.item_key);
    }
}

fn provider_error_message(e: &ProviderError) -> String {
    match e {
        ProviderError::Network(s) | ProviderError::Fatal(s) => s.clone(),
        ProviderError::UrlExpired => "url expired".to_string(),
        ProviderError::Cancelled => "отменено пользователем".to_string(),
        ProviderError::RateLimited { retry_after_secs } => {
            format!("rate limited, retry after {retry_after_secs} seconds")
        }
        ProviderError::NotFound => "not found".to_string(),
    }
}

const MAX_PART_AGE_SECS: u64 = 7 * 24 * 60 * 60;

/// Очистка старых осиротевших .part файлов (старше 7 дней) в директории загрузок.
/// Свежие .part файлы сохраняются для докачки после паузы или перезапуска приложения.
pub async fn cleanup_part_files(download_dir: &str) {
    let Ok(mut entries) = fs::read_dir(download_dir).await else { return };
    let now = std::time::SystemTime::now();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("part") {
            let is_stale = match fs::metadata(&path).await.and_then(|m| m.modified()) {
                Ok(modified) => now
                    .duration_since(modified)
                    .map(|age| age.as_secs() > MAX_PART_AGE_SECS)
                    .unwrap_or(false),
                Err(_) => false,
            };
            if is_stale {
                let _ = fs::remove_file(&path).await;
            }
        }
    }
}