use std::sync::atomic::Ordering;
use tauri::Manager;
use tauri::menu::{MenuBuilder, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;

use tauri::image::Image;

use crate::AppState;
use crate::core::events::SyncStatusEvent;

pub const TRAY_ID: &str = "main-tray";

pub fn setup_tray(app: &mut tauri::App) -> tauri::Result<()> {

    // --- menu items ---
    let open_item = MenuItem::new(app, "Открыть", true, None::<&str>)?;
    let open_id = open_item.id().clone();
    let sync_item = MenuItem::new(app, "Синхронизировать сейчас", true, None::<&str>)?;
    let sync_id = sync_item.id().clone();
    let pause_item = MenuItem::new(app, "Пауза", true, None::<&str>)?;
    let pause_id = pause_item.id().clone();
    let quit_item = MenuItem::new(app, "Выход", true, None::<&str>)?;
    let quit_id = quit_item.id().clone();

    let menu = MenuBuilder::new(app)
        .items(&[
            &open_item,
            &sync_item,
            &pause_item,
            &PredefinedMenuItem::separator(app)?,
            &quit_item,
        ])
        .build()?;

    // --- tray icon builder ---
    let icon = Image::from_bytes(include_bytes!("../../icons/32x32.png"))?;
    let _tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("CloudGalleryPc")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| {
            let state = app.state::<AppState>();
            match event.id() {
                id if open_id == id => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.set_focus();
                    } else {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Ok(builder) = tauri::WebviewWindowBuilder::from_config(
                                &app_handle,
                                &app_handle.config().app.windows[0],
                            ) {
                                let _ = builder.build();
                            }
                        });
                    }
                }
                id if sync_id == id => {
                    let scheduler = state.scheduler.clone();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = scheduler.sync_now(&app_handle).await;
                    });
                }
                id if pause_id == id => {
                    let scheduler = state.scheduler.clone();
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let is_paused = scheduler.is_paused().await;
                        if is_paused {
                            let _ = scheduler.resume_sync(&app_handle).await;
                        } else {
                            let _ = scheduler.pause_sync(&app_handle).await;
                        }
                    });
                }
                id if quit_id == id => {
                    state.is_quitting.store(true, Ordering::SeqCst);
                    app.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            if let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = event
            {
                // Левый клик (отпускание кнопки) — открыть/сфокусировать окно.
                // Правый клик уже открывает контекстное меню (show_menu_on_left_click(false)).
                if button == MouseButton::Left && button_state == MouseButtonState::Up {
                    let app = tray.app_handle();
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.set_focus();
                    } else {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            // Воссоздаём окно с теми же параметрами, что и стартовое (из tauri.conf.json).
                            if let Ok(builder) = tauri::WebviewWindowBuilder::from_config(
                                &app_handle,
                                &app_handle.config().app.windows[0],
                            ) {
                                let _ = builder.build();
                            }
                        });
                    }
                }
            }
        })
        .build(app)?;

    Ok(())
}

/// Сформировать текст tooltip для иконки в системном трее из события статуса.
/// Длина строки строго не более 127 символов (лимит Windows NOTIFYICONDATA.szTip).
pub fn format_tray_tooltip(event: &SyncStatusEvent) -> String {
    let text = match event.state.as_str() {
        "syncing" => "CloudGallery: Синхронизация истории VK...".to_string(),
        "downloading" => {
            let pcts: Vec<String> = event
                .active_downloads_list
                .iter()
                .take(2)
                .map(|d| {
                    if d.total_bytes > 0 {
                        let p = ((d.downloaded_bytes as f64 / d.total_bytes as f64) * 100.0)
                            .round()
                            .clamp(0.0, 100.0) as u64;
                        format!("{}%", p)
                    } else {
                        format!("{:.1} МБ", d.downloaded_bytes as f64 / (1024.0 * 1024.0))
                    }
                })
                .collect();
            if pcts.is_empty() {
                format!("CloudGallery: Скачивание (осталось {})", event.pending_count)
            } else {
                format!(
                    "CloudGallery: Скачивание (осталось {}) · {}",
                    event.pending_count,
                    pcts.join(", ")
                )
            }
        }
        "paused" => format!(
            "CloudGallery: На паузе (в очереди {}, скачано {})",
            event.pending_count, event.downloaded_count
        ),
        "error" => format!(
            "CloudGallery: Ошибка (ошибок {}, скачано {})",
            event.error_count, event.downloaded_count
        ),
        _ => {
            if event.error_count > 0 {
                format!(
                    "CloudGallery: Готово ({} скачано, ошибок: {})",
                    event.downloaded_count, event.error_count
                )
            } else if event.total_items == 0 {
                "CloudGallery: Ожидание (нет файлов)".to_string()
            } else {
                format!(
                    "CloudGallery: Всё синхронизировано ({})",
                    event.downloaded_count
                )
            }
        }
    };
    // Лимит Windows NOTIFYICONDATA.szTip — 127 символов.
    text.chars().take(127).collect()
}

/// Обновить tooltip иконки в системном трее по её фиксированному ID.
pub fn update_tray_tooltip(app: &tauri::AppHandle, text: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(text));
    }
}
