use std::path::{Path, PathBuf};

/// Windows-недопустимые символы в имени файла/папки.
const INVALID_CHARS: &[char] = &[
    '\\', '/', ':', '*', '?', '"', '<', '>', '|', '#', '%',
];

/// Зарезервированные имена устройств Windows (без расширения и с расширением).
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Максимальная длина имени файла (без расширения) для Windows.
const MAX_NAME_LEN: usize = 200;

/// Очистить имя файла для Windows: убрать недопустимые символы, зарезервированные имена,
/// обрезать длину, оставить расширение.
pub fn sanitize_filename(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return "unnamed".to_string();
    }

    // Разделить на имя + расширение по последней точке.
    let (base, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    };

    let base: String = base.chars().filter(|c| !INVALID_CHARS.contains(c)).collect();
    let base = base.trim().trim_end_matches('.').trim_end_matches(' ');

    let base = if base.is_empty() {
        "unnamed".to_string()
    } else if RESERVED_NAMES.contains(&base.to_uppercase().as_str()) {
        format!("{}_file", base)
    } else {
        base.to_string()
    };

    let truncated = if base.len() > MAX_NAME_LEN {
        base[..MAX_NAME_LEN].to_string()
    } else {
        base
    };

    format!("{}{}", truncated, ext)
}

/// Очистить имя папки для Windows: убрать недопустимые символы, зарезервированные имена,
/// обрезать длину. Возвращает "Other" для пустого результата.
pub fn sanitize_folder_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return "Other".to_string();
    }
    let base: String = name.chars().filter(|c| !INVALID_CHARS.contains(c)).collect();
    let base = base.trim().trim_end_matches('.').trim_end_matches(' ');
    if base.is_empty() {
        "Other".to_string()
    } else if RESERVED_NAMES.contains(&base.to_uppercase().as_str()) {
        format!("{}_folder", base)
    } else {
        base.to_string()
    }
}

/// Извлечь имя папки-источника из первых тегов вида #dir_<name>.
/// Если такого тега нет — возвращает "Other".
fn extract_dir_from_tags(tags: &[String]) -> String {
    for tag in tags {
        if let Some(name) = tag.strip_prefix("#dir_") {
            if !name.is_empty() {
                return sanitize_folder_name(name);
            }
        }
    }
    "Other".to_string()
}

/// Извлечь папку даты из тега #dYYYY_MM (где после #d сразу цифры),
/// а если такого тега нет — сформировать d{YYYY}_{MM} по Unix-таймстампу.
fn extract_date_folder(tags: &[String], date_ts: i64) -> String {
    for tag in tags {
        // Тег должен начинаться с #d, а следующий символ — цифра (чтобы не совпасть с #dir_).
        // Возвращаем строку без ведущего #, т.е. "d2025_12".
        if let Some(rest) = tag.strip_prefix('#') {
            if rest.starts_with('d') && rest.len() > 1 && rest.chars().nth(1).unwrap().is_ascii_digit() {
                return rest.to_string();
            }
        }
    }
    // Приближённый расчет YYYY_MM без зависимости от chrono.
    let secs = date_ts as i64;
    let days = secs / 86400;
    let year = 1970 + (days / 365) as i32;
    let month = 1 + ((days % 365) / 30) as u32;
    format!("d{:04}_{:02}", year, month)
}

/// Разрешить коллизию имён: если файл существует, добавить суффикс __{doc_key}.
pub fn resolve_collision(path: &Path, doc_key: &str) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let parent = path.parent().unwrap_or(Path::new(""));
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut counter: u64 = 1;
    loop {
        let candidate = if counter == 1 {
            format!("{}__{}", stem, doc_key)
        } else {
            format!("{}__{}_{}", stem, doc_key, counter)
        };
        let candidate_path = if ext.is_empty() {
            parent.join(candidate)
        } else {
            parent.join(format!("{}.{}", candidate, ext))
        };
        if !candidate_path.exists() {
            return candidate_path;
        }
        counter += 1;
        if counter > 1000 {
            return parent.join(format!("{}_{}", stem, doc_key));
        }
    }
}

/// Построить итоговый путь для скачивания в зависимости от organize_mode.
///
/// Режимы:
/// - `"flat"` — все файлы прямо в `download_dir` (с суффиксом коллизии при совпадении имён).
/// - `"by_dir_date"` (и алиас `"by_date_dir"`) —
///   `<download_dir>/<папка_источника>/<dYYYY_MM>/<файл>`.
///   Папка источника берётся из первого тега `#dir_<name>` (или `"Other"`),
///   дата — из тега `#dYYYY_MM` (или формируется по `date_ts`).
pub fn build_download_path(
    download_dir: &str,
    organize_mode: &str,
    item_title: &str,
    item_ext: &str,
    doc_key: &str,
    date_ts: i64,
    tags: &[String],
) -> PathBuf {
    let base_dir = match organize_mode {
        "by_dir_date" | "by_date_dir" => {
            let dir_name = extract_dir_from_tags(tags);
            let date_folder = extract_date_folder(tags, date_ts);
            PathBuf::from(download_dir).join(dir_name).join(date_folder)
        }
        _ => PathBuf::from(download_dir), // "flat" и любое неизвестное значение
    };

    let base_name = if item_title.is_empty() { "unnamed" } else { item_title };
    let safe = sanitize_filename(base_name);
    let name_with_ext = if safe.ends_with(item_ext) {
        safe
    } else {
        format!("{}{}", safe, item_ext)
    };

    let full = base_dir.join(name_with_ext);
    resolve_collision(&full, doc_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_removes_invalid_chars() {
        let out = sanitize_filename("my/file:name*?\"<>|#%.txt");
        assert!(!out.contains('\\'));
        assert!(!out.contains('/'));
        assert!(!out.contains(':'));
        assert!(!out.contains('*'));
        assert!(!out.contains('?'));
        assert!(!out.contains('"'));
        assert!(!out.contains('<'));
        assert!(!out.contains('>'));
        assert!(!out.contains('|'));
        assert!(!out.contains('#'));
        assert!(!out.contains('%'));
        assert!(out.ends_with(".txt"));
    }

    #[test]
    fn test_sanitize_reserved_name() {
        let out = sanitize_filename("CON.txt");
        assert!(out.to_uppercase().starts_with("CON"), "reserved renamed: {}", out);
    }

    #[test]
    fn test_sanitize_preserves_extension() {
        let out = sanitize_filename("document.pdf");
        assert_eq!(out, "document.pdf");
    }

    #[test]
    fn test_resolve_collision_adds_suffix() {
        use std::fs::{File, create_dir_all};
        let dir = std::env::temp_dir().join("cloudgallery_test_collision");
        let _ = create_dir_all(&dir);
        let path = dir.join("file.txt");
        File::create(&path).unwrap();
        let resolved = resolve_collision(&path, "doc123_456");
        assert_ne!(resolved, path);
        assert!(resolved.to_string_lossy().contains("doc123_456"));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_build_download_path_flat() {
        let tags: Vec<String> = vec![];
        let path = build_download_path("/downloads", "flat", "фото", ".jpg", "doc1_2", 0, &tags);
        assert_eq!(path.parent().unwrap().to_string_lossy(), "/downloads");
        assert!(path.to_string_lossy().contains(".jpg"));
    }

    #[test]
    fn test_build_download_path_by_dir_date() {
        let tags = vec!["#dir_Camera".to_string(), "#d2025_12".to_string()];
        let path = build_download_path(
            "/downloads",
            "by_dir_date",
            "photo",
            ".jpg",
            "doc1_2",
            1735689600,
            &tags,
        );
        let path_str = path.to_string_lossy().to_string();
        assert!(path_str.contains("Camera"), "path: {}", path_str);
        assert!(path_str.contains("d2025_12"), "path: {}", path_str);
        assert!(path_str.contains("photo.jpg"), "path: {}", path_str);
    }

    #[test]
    fn test_build_download_path_by_date_dir_alias() {
        let tags = vec!["#dir_Camera".to_string(), "#d2025_12".to_string()];
        let path = build_download_path(
            "/downloads",
            "by_date_dir", // алиас, должен работать так же
            "photo",
            ".jpg",
            "doc1_2",
            1735689600,
            &tags,
        );
        let path_str = path.to_string_lossy().to_string();
        assert!(path_str.contains("Camera"), "path: {}", path_str);
        assert!(path_str.contains("d2025_12"), "path: {}", path_str);
        assert!(path_str.contains("photo.jpg"), "path: {}", path_str);
    }

    #[test]
    fn test_build_download_path_flat_ignores_tags() {
        let tags = vec!["#dir_Camera".to_string(), "#d2025_12".to_string()];
        let path = build_download_path(
            "/downloads",
            "flat",
            "photo",
            ".jpg",
            "doc1_2",
            1735689600,
            &tags,
        );
        assert_eq!(path.parent().unwrap().to_string_lossy(), "/downloads");
        assert!(path.to_string_lossy().contains("photo.jpg"));
    }

    #[test]
    fn test_build_download_path_default_dir_other() {
        let tags: Vec<String> = vec![]; // нет #dir_ тега
        let path = build_download_path(
            "/downloads",
            "by_dir_date",
            "photo",
            ".jpg",
            "doc1_2",
            1735689600,
            &tags,
        );
        let path_str = path.to_string_lossy().to_string();
        assert!(path_str.contains("Other"), "path: {}", path_str);
    }

    #[test]
    fn test_extract_dir_from_tags_sanitizes() {
        let tags = vec!["#dir_C:/Invalid|Name".to_string()];
        let dir = extract_dir_from_tags(&tags);
        assert!(!dir.contains(':'));
        assert!(!dir.contains('|'));
        assert_eq!(dir, "CInvalidName");
    }
}
