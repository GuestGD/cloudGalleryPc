use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Несекретные настройки приложения, хранятся в JSON (app_data_dir/config.json).
/// Токен VK НЕ хранится здесь — он в Windows Credential Manager (см. secrets.rs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub download_dir: String,
    pub group_id: String,
    pub peer_id: String,
    pub interval_minutes: u64,
    pub max_concurrent_downloads: usize,
    pub start_minimized: bool,
    pub redownload_deleted_locally: bool,
    pub organize_mode: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            download_dir: String::new(),
            group_id: String::new(),
            peer_id: String::new(),
            interval_minutes: 10,
            max_concurrent_downloads: 2,
            start_minimized: false,
            redownload_deleted_locally: false,
            organize_mode: "flat".to_string(),
        }
    }
}

impl AppConfig {
    /// Путь к файлу конфигурации в директории данных приложения.
    pub fn config_path(app_data_dir: &PathBuf) -> PathBuf {
        app_data_dir.join("config.json")
    }

    /// Загрузить конфиг из файла, если absent — вернуть Default.
    pub fn load(app_data_dir: &PathBuf) -> Self {
        let path = Self::config_path(app_data_dir);
        match fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Сохранить конфиг в файл.
    pub fn save(&self, app_data_dir: &PathBuf) -> Result<(), String> {
        let path = Self::config_path(app_data_dir);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let content = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, content).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Валидация обязательных полей перед сохранением.
    pub fn validate(&self) -> Result<(), String> {
        if self.group_id.trim().is_empty() {
            return Err("GROUP_ID не может быть пустым".into());
        }
        if self.peer_id.trim().is_empty() {
            return Err("ID пользователя (peer_id) не может быть пустым".into());
        }
        if !(1..=4).contains(&self.max_concurrent_downloads) {
            return Err("Число потоков должно быть в диапазоне 1..=4".into());
        }
        Ok(())
    }
}
