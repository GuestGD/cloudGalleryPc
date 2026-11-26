use crate::core::tray::setup_tray;
use crate::core::{downloader::Downloader, scheduler::Scheduler};
use crate::core::events::SyncStatusEvent;
use crate::providers::vk::VkProvider;
use crate::storage::{config::AppConfig, db::Db, secrets::Secrets};
use serde::{Deserialize, Serialize};
use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::Manager;
use tokio::sync::Mutex as TokioMutex;

mod commands;
mod core;
mod providers;
mod storage;

pub struct AppState {
    pub db: Arc<Db>,
    pub scheduler: Arc<Scheduler>,
    pub downloader: Arc<Downloader>,
    pub provider: Arc<VkProvider>,
    pub token: TokioMutex<Option<String>>,
    pub is_quitting: AtomicBool,
    pub app_data_dir: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SettingsInput {
    pub download_dir: String,
    pub group_id: String,
    pub peer_id: String,
    pub interval_minutes: u64,
    pub max_concurrent_downloads: usize,
    pub start_minimized: bool,
    pub redownload_deleted_locally: bool,
    pub organize_mode: String,
}

#[derive(Debug, Serialize)]
pub struct SettingsOutput {
    pub download_dir: String,
    pub group_id: String,
    pub peer_id: String,
    pub interval_minutes: u64,
    pub max_concurrent_downloads: usize,
    pub start_minimized: bool,
    pub redownload_deleted_locally: bool,
    pub organize_mode: String,
    pub has_token: bool,
}

#[derive(Debug, Serialize)]
pub struct PreviewResult {
    pub group_name: String,
    pub is_closed: bool,
    pub peer_label: String,
}

const VAULT_ID: &str = "vk_default";

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .setup(|app| {
            let app_data_dir = app.handle().path().app_data_dir().expect("app_data_dir");
            let _ = std::fs::create_dir_all(&app_data_dir);

            let db = Arc::new(Db::new(&app_data_dir));
            db.init().expect("db init");

            db.upsert_vault(VAULT_ID, "vk", "VK Cloud", "{}", "0").expect("upsert vault");

            let config = AppConfig::load(&app_data_dir);
            let token = Secrets::get_token().ok().flatten();

            let provider = Arc::new(VkProvider::new());
            let downloader = Arc::new(Downloader::new(
                Arc::clone(&db),
                Arc::clone(&provider) as Arc<dyn CloudProvider>,
                token.clone().unwrap_or_default(),
                config.peer_id.clone(),
                VAULT_ID.to_string(),
                config.download_dir.clone(),
                config.max_concurrent_downloads,
                config.redownload_deleted_locally,
                config.organize_mode.clone(),
            ));
            let scheduler = Arc::new(Scheduler::new(
                Arc::clone(&db),
                Arc::clone(&provider) as Arc<dyn CloudProvider>,
                Arc::clone(&downloader),
                token.clone().unwrap_or_default(),
                config.peer_id.clone(),
                VAULT_ID.to_string(),
                config.interval_minutes,
            ));

            let state = AppState {
                db: Arc::clone(&db),
                scheduler: Arc::clone(&scheduler),
                downloader,
                provider,
                token: TokioMutex::new(token),
                is_quitting: AtomicBool::new(false),
                app_data_dir,
            };
            app.manage(state);

            setup_tray(app)?;

            let app_handle = app.handle();

            // Начальный tooltip трея по текущим счётчикам из БД — работает,
            // даже если главное окно стартовало закрытым (в трее).
            let stats = db.get_stats(VAULT_ID).unwrap_or_default();
            let init_event = SyncStatusEvent {
                state: "idle".to_string(),
                total_items: stats.total_items,
                downloaded_count: stats.downloaded_count,
                pending_count: stats.pending_count,
                deleted_locally_count: stats.deleted_locally_count,
                error_count: stats.error_count,
                active_downloads: 0,
                active_downloads_list: Vec::new(),
                last_sync_at: 0,
                last_error: None,
            };
            let init_tip = crate::core::tray::format_tray_tooltip(&init_event);
            crate::core::tray::update_tray_tooltip(&app_handle, &init_tip);

            // Удалить осиротевшие .part файлы после внезапного выключения ПК.
            if !config.download_dir.is_empty() {
                let download_dir = config.download_dir.clone();
                tauri::async_runtime::spawn(async move {
                    crate::core::downloader::cleanup_part_files(&download_dir).await;
                });
            }

            // Если start_minimized в конфиге или передан аргумент --minimized — закрываем окно,
            // остаётся только иконка в трее (WebView2 выгружается из RAM).
            let start_minimized = config.start_minimized
                || env::args().any(|a| a == "--minimized");
            if start_minimized {
                if let Some(win) = app_handle.get_webview_window("main") {
                    let _ = win.close();
                }
            }

            let scheduler_handle = Arc::clone(&scheduler);
            let app_handle_clone = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                Scheduler::run_loop(scheduler_handle, app_handle_clone).await;
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::get_recent_items,
            commands::get_error_items,
            commands::get_settings,
            commands::preview_vk_connection,
            commands::save_settings,
            commands::sync_now,
            commands::pause_sync,
            commands::resume_sync,
            commands::retry_failed,
            commands::restore_deleted_locally,
            commands::open_download_folder,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                let state = app.state::<AppState>();
                if !state.is_quitting.load(Ordering::SeqCst) {
                    api.prevent_exit();
                }
            }
        });
}

use crate::providers::CloudProvider;

