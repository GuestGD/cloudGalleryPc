use crate::{AppState, SettingsInput, SettingsOutput, PreviewResult, VAULT_ID};
use crate::core::scheduler::Scheduler;
use crate::providers::vk::VkProvider;
use crate::providers::CloudProvider;
use crate::storage::config::AppConfig;
use crate::storage::secrets::Secrets;
use std::sync::Arc;
use tauri::{AppHandle, State as TauriState};
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
pub async fn get_status(state: TauriState<'_, AppState>) -> Result<serde_json::Value, String> {
    let state_arc = state.scheduler.state();
    let s = state_arc.lock().await;
    let status = s.status.clone();
    let last_sync_at = s.last_sync_at;
    let last_error = s.last_error.clone();
    let active_downloads_list = s.active_downloads_list.clone();
    let active_downloads = active_downloads_list.len();
    drop(s);
    let stats = state.db.get_stats(VAULT_ID).unwrap_or_default();
    Ok(serde_json::json!({
        "state": status,
        "total_items": stats.total_items,
        "downloaded_count": stats.downloaded_count,
        "pending_count": stats.pending_count,
        "deleted_locally_count": stats.deleted_locally_count,
        "error_count": stats.error_count,
        "active_downloads": active_downloads,
        "active_downloads_list": active_downloads_list,
        "last_sync_at": last_sync_at,
        "last_error": last_error,
    }))
}

#[tauri::command]
pub async fn get_recent_items(
    state: TauriState<'_, AppState>,
    limit: Option<i64>,
) -> Result<serde_json::Value, String> {
    let limit = limit.unwrap_or(50);
    let items = state.db.get_recent_items(VAULT_ID, limit).map_err(|e| e.to_string())?;
    Ok(serde_json::json!(items))
}

#[tauri::command]
pub async fn get_error_items(
    state: TauriState<'_, AppState>,
    limit: Option<usize>,
) -> Result<serde_json::Value, String> {
    let limit = limit.unwrap_or(200);
    let items = state
        .db
        .get_error_items(VAULT_ID, limit)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!(items))
}

#[tauri::command]
pub async fn get_settings(state: TauriState<'_, AppState>) -> Result<SettingsOutput, String> {
    let config = AppConfig::load(&state.app_data_dir);
    let has_token = Secrets::has_token().unwrap_or(false);
    Ok(SettingsOutput {
        download_dir: config.download_dir,
        group_id: config.group_id,
        peer_id: config.peer_id,
        interval_minutes: config.interval_minutes,
        max_concurrent_downloads: config.max_concurrent_downloads,
        start_minimized: config.start_minimized,
        redownload_deleted_locally: config.redownload_deleted_locally,
        organize_mode: config.organize_mode,
        has_token,
    })
}

#[tauri::command]
pub async fn preview_vk_connection(
    state: TauriState<'_, AppState>,
    vk_token: Option<String>,
    group_id: String,
    peer_id: String,
) -> Result<PreviewResult, String> {
    // Если токен не передан (None или пустая строка), берём сохранённый из state.token,
    // чтобы проверка VK работала при смене только папки или интервала.
    let token = match vk_token {
        Some(t) if !t.trim().is_empty() => Some(t),
        _ => state.token.lock().await.clone(),
    };
    let token = token.ok_or_else(|| "Укажи VK_TOKEN".to_string())?;
    let provider = VkProvider::new();
    let info = provider.test_connection(&token, &group_id, &peer_id).await
        .map_err(|e| format!("VK проверка не удалась: {}", e))?;
    Ok(PreviewResult {
        group_name: info.group_name,
        is_closed: info.is_closed,
        peer_label: info.peer_label,
    })
}

#[tauri::command]
pub async fn save_settings(
    state: TauriState<'_, AppState>,
    input: SettingsInput,
    vk_token: Option<String>,
) -> Result<SettingsOutput, String> {
    // Валидация обязательных полей.
    let config_for_validation = AppConfig {
        download_dir: input.download_dir.clone(),
        group_id: input.group_id.clone(),
        peer_id: input.peer_id.clone(),
        interval_minutes: input.interval_minutes,
        max_concurrent_downloads: input.max_concurrent_downloads,
        start_minimized: input.start_minimized,
        redownload_deleted_locally: input.redownload_deleted_locally,
        organize_mode: input.organize_mode.clone(),
    };
    config_for_validation.validate().map_err(|e| e)?;

    // Определяем эффективный токен:
    // - если передан непустой новый токен — сохраняем его в keyring и используем дальше;
    // - если передан None/пустая строка — берём существующий из keyring / state.token.
    let effective_token: String = match vk_token {
        Some(t) if !t.trim().is_empty() => {
            // Сохраняем новый токен в Windows Credential Manager.
            Secrets::set_token(t.trim()).map_err(|e| format!("Не удалось сохранить токен в хранилище ключей Windows: {}", e))?;
            // Обновить токен в AppState, scheduler и downloader (в памяти).
            {
                let mut st = state.token.lock().await;
                *st = Some(t.trim().to_string());
            }
            state.downloader.update_token(t.trim().to_string());
            state.scheduler.update_token(t.trim().to_string());
            t.trim().to_string()
        }
        _ => {
            // Попробовать взять существующий токен из keyring.
            match Secrets::get_token() {
                Ok(Some(existing)) => existing,
                Ok(None) => {
                    // Токена нигде нет — ошибка.
                    return Err("Укажите VK_TOKEN".into());
                }
                Err(e) => return Err(format!("Ошибка чтения токена: {}", e)),
            }
        }
    };

    // Сохраняем несекретный конфиг.
    let config = AppConfig {
        download_dir: input.download_dir.clone(),
        group_id: input.group_id.clone(),
        peer_id: input.peer_id.clone(),
        interval_minutes: input.interval_minutes,
        max_concurrent_downloads: input.max_concurrent_downloads,
        start_minimized: input.start_minimized,
        redownload_deleted_locally: input.redownload_deleted_locally,
        organize_mode: input.organize_mode.clone(),
    };
    config.save(&state.app_data_dir).map_err(|e| e)?;

    // Обновляем только конфиг vault'а, не сбрасывая sync_cursor.
    state.db.ensure_vault(VAULT_ID, "vk", "VK Cloud")
        .map_err(|e| e.to_string())?;
    state.db.save_vault_config(VAULT_ID, &config)
        .map_err(|e| e.to_string())?;

    // Пропагация настроек в scheduler/downloader в рантайме (без перезапуска).
    state.scheduler.update_peer_id(input.peer_id.clone());
    state.scheduler.update_interval(input.interval_minutes);
    state.downloader.update_peer_id(input.peer_id.clone());
    state.downloader.update_download_dir(input.download_dir.clone());
    state.downloader.update_redownload_deleted_locally(input.redownload_deleted_locally);
    state.downloader.update_organize_mode(input.organize_mode.clone());

    let _ = effective_token;

    Ok(SettingsOutput {
        download_dir: config.download_dir,
        group_id: config.group_id,
        peer_id: config.peer_id,
        interval_minutes: config.interval_minutes,
        max_concurrent_downloads: config.max_concurrent_downloads,
        start_minimized: config.start_minimized,
        redownload_deleted_locally: config.redownload_deleted_locally,
        organize_mode: config.organize_mode,
        has_token: Secrets::has_token().unwrap_or(false),
    })
}



#[tauri::command]
pub async fn sync_now(app: AppHandle, state: TauriState<'_, AppState>) -> Result<(), String> {
    state.scheduler.sync_now(&app).await
}

#[tauri::command]
pub async fn pause_sync(app: AppHandle, state: TauriState<'_, AppState>) -> Result<(), String> {
    state.scheduler.pause_sync(&app).await
}

#[tauri::command]
pub async fn resume_sync(app: AppHandle, state: TauriState<'_, AppState>) -> Result<(), String> {
    Scheduler::resume_sync(Arc::clone(&state.scheduler), &app).await
}

#[tauri::command]
pub async fn retry_failed(app: AppHandle, state: TauriState<'_, AppState>) -> Result<(), String> {
    state.scheduler.retry_failed(&app).await
}


#[tauri::command]
pub async fn restore_deleted_locally(app: AppHandle, state: TauriState<'_, AppState>) -> Result<(), String> {
    state.scheduler.restore_deleted_locally(&app).await
}

#[tauri::command]
pub async fn open_download_folder(app: AppHandle, state: TauriState<'_, AppState>) -> Result<(), String> {
    let config = AppConfig::load(&state.app_data_dir);
    if config.download_dir.is_empty() {
        return Err("папка загрузок не задана".into());
    }
    let path = std::path::Path::new(&config.download_dir);
    if !path.exists() {
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
    }
    if !path.is_dir() {
        return Err("указанный путь не является папкой".into());
    }
    app.opener()
        .open_path(&config.download_dir, None::<&str>)
        .map_err(|e| e.to_string())?;
    Ok(())
}

