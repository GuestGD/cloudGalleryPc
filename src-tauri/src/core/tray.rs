use std::sync::atomic::Ordering;
use tauri::Manager;
use tauri::menu::{MenuBuilder, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::WebviewUrl;
use tauri::image::Image;

use crate::AppState;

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
            &PredefinedMenuItem::separator(app)?,
            &open_item,
            &sync_item,
            &pause_item,
            &PredefinedMenuItem::separator(app)?,
            &quit_item,
        ])
        .build()?;

    // --- tray icon builder ---
    let icon = Image::from_bytes(include_bytes!("../../icons/32x32.png"))?;
    let _tray = TrayIconBuilder::new()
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
                            let _ = tauri::WebviewWindowBuilder::new(&app_handle, "main", WebviewUrl::App("/".into()))
                                .build();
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
                    tauri::async_runtime::spawn(async move {
                        let is_paused = scheduler.is_paused().await;
                        scheduler.set_paused(!is_paused).await;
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
