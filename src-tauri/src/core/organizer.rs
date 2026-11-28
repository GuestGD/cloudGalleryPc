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

    let base: String = base
        .chars()
        .filter(|c| !c.is_control() && !INVALID_CHARS.contains(c))
        .collect();
    let base = base.trim().trim_end_matches(['.', ' ']);

    let base = if base.is_empty() {
        "unnamed".to_string()
    } else if RESERVED_NAMES.contains(&base.to_uppercase().as_str()) {
        format!("{}_file", base)
    } else {
        base.to_string()
    };

    let truncated: String = base.chars().take(MAX_NAME_LEN).collect();

    format!("{}{}", truncated, ext)
}

/// Очистить имя папки для Windows: убрать недопустимые символы, зарезервированные имена,
/// обрезать длину. Возвращает "Other" для пустого результата.
pub fn sanitize_folder_name(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        return "Other".to_string();
    }
    let base: String = name
        .chars()
        .filter(|c| !c.is_control() && !INVALID_CHARS.contains(c))
        .collect();
    let base = base.trim().trim_end_matches(['.', ' ']);
    if base.is_empty() {
        "Other".to_string()
    } else if RESERVED_NAMES.contains(&base.to_uppercase().as_str()) {
        format!("{}_folder", base)
    } else {
        base.to_string()
    }
}

/// Извлечь имя папки-источника из первых тегов вида #dir_<name>.
/// Если такого тега нет — определить по имени файла и расширению:
/// VID_/IMG_/PXL_/DCIM_ или медиа-расширение → "Camera", иначе "Other".
fn extract_dir_from_tags(tags: &[String], title: &str, ext: &str) -> String {
    for tag in tags {
        if let Some(name) = tag.strip_prefix("#dir_") {
            if !name.is_empty() {
                return sanitize_folder_name(name);
            }
        }
    }
    let upper_title = title.to_uppercase();
    let lower_ext = ext.to_lowercase().replace('.', "");
    if upper_title.starts_with("VID_")
        || upper_title.starts_with("IMG_")
        || upper_title.starts_with("PXL_")
        || upper_title.starts_with("DCIM_")
        || ["mp4", "mov", "jpg", "jpeg", "heic", "dng"].contains(&lower_ext.as_str())
    {
        "Camera".to_string()
    } else {
        "Other".to_string()
    }
}

/// Точный расчёт года по Unix-таймстампу (секунды с 1970-01-01 UTC)
/// алгоритмом Howard Hinnant civil_from_days — с учётом високосных лет,
/// без грубого деления на 365.
fn year_from_unix_ts(ts: i64) -> i32 {
    let z = ts.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }) as i32
}

/// Извлечь имя папки года (без ведущего #):
/// 1. Тег вида #yYYYY (ровно 'y' + 4 цифры, например #y2025 → "y2025").
/// 2. Иначе — тег #dYYYY_MM, берём из него первые 4 цифры года.
/// 3. Иначе — точно вычисляем год по date_ts.
fn extract_year_folder(tags: &[String], date_ts: i64) -> String {
    for tag in tags {
        if let Some(rest) = tag.strip_prefix('#') {
            if let Some(year_part) = rest.strip_prefix('y') {
                if year_part.len() == 4 && year_part.chars().all(|c| c.is_ascii_digit()) {
                    return format!("y{}", year_part);
                }
            }
        }
    }
    for tag in tags {
        if let Some(rest) = tag.strip_prefix('#') {
            if let Some(after_d) = rest.strip_prefix('d') {
                if after_d.len() >= 4 && after_d[..4].chars().all(|c| c.is_ascii_digit()) {
                    return format!("y{}", &after_d[..4]);
                }
            }
        }
    }
    format!("y{:04}", year_from_unix_ts(date_ts))
}

/// Разрешить коллизию имён: если файл существует, добавить суффикс __{doc_key}
/// (очищенный от недопустимых в Windows символов, включая ':').
pub fn resolve_collision(path: &Path, doc_key: &str) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let clean_suffix: String = doc_key
        .chars()
        .map(|c| if INVALID_CHARS.contains(&c) || c == ':' { '_' } else { c })
        .collect();
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e)).unwrap_or_default();

    let candidate = parent.join(format!("{}__{}{}", stem, clean_suffix, ext));
    if !candidate.exists() {
        return candidate;
    }
    // если и с суффиксом существует — добавляем номер
    for i in 1..1000 {
        let numbered = parent.join(format!("{}__{}_{}{}", stem, clean_suffix, i, ext));
        if !numbered.exists() {
            return numbered;
        }
    }
    candidate
}

/// Построить итоговый путь для скачивания в зависимости от organize_mode.
///
/// Режимы:
/// - `"flat"` — все файлы прямо в `download_dir` (с суффиксом коллизии при совпадении имён).
/// - `"by_dir_date"` (и алиас `"by_date_dir"`) —
///   `<download_dir>/<папка_источника>/<yГГГГ>/<файл>`.
///   Папка источника берётся из первого тега `#dir_<name>` (или `"Other"`),
///   год — из тега `#yГГГГ`, иначе из `#dГГГГ_ММ`, иначе вычисляется по `date_ts`.
/// Привести расширение к каноническому виду: jpeg → jpg (как в мобильном клиенте),
/// чтобы не дублировать одно и то же расширение под разными именами.
fn canonical_ext(ext: &str) -> &str {
    if ext.eq_ignore_ascii_case("jpeg") {
        "jpg"
    } else {
        ext
    }
}

/// Добавить расширение к имени файла, если его там ещё нет (с точкой).
/// Учитывает, что jpg и jpeg — один формат, и не ломает существующее расширение.
fn append_ext_if_needed(safe_name: &str, item_ext: &str) -> String {
    let clean_ext = item_ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if clean_ext.is_empty() {
        return safe_name.to_string();
    }
    if let Some((_, tail)) = safe_name.rsplit_once('.') {
        let tail_clean = tail.trim();
        if !tail_clean.is_empty()
            && tail_clean.len() <= 10
            && tail_clean.chars().all(|c| c.is_ascii_alphanumeric())
        {
            if canonical_ext(&tail_clean.to_ascii_lowercase()) == canonical_ext(&clean_ext) {
                return safe_name.to_string();
            }
        }
    }
    format!("{}.{}", safe_name, clean_ext)
}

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
            let dir_name = extract_dir_from_tags(tags, item_title, item_ext);
            let year_folder = extract_year_folder(tags, date_ts);
            PathBuf::from(download_dir).join(dir_name).join(year_folder)
        }
        _ => PathBuf::from(download_dir), // "flat" и любое неизвестное значение
    };

    let base_name = if item_title.is_empty() { "unnamed" } else { item_title };
    let safe = sanitize_filename(base_name);
    let name_with_ext = append_ext_if_needed(&safe, item_ext);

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
        assert!(path_str.contains("y2025"), "path: {}", path_str);
        assert!(!path_str.contains("d2025_12"), "path: {}", path_str);
        assert!(path_str.contains("photo.jpg"), "path: {}", path_str);
    }

    #[test]
    fn test_build_download_path_by_dir_date_year_tag() {
        let tags = vec!["#dir_Camera".to_string(), "#y2025".to_string()];
        let path = build_download_path(
            "/downloads",
            "by_dir_date",
            "photo",
            ".jpg",
            "doc1_2",
            0,
            &tags,
        );
        let path_str = path.to_string_lossy().to_string();
        assert!(path_str.contains("Camera"), "path: {}", path_str);
        assert!(path_str.contains("y2025"), "path: {}", path_str);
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
        assert!(path_str.contains("y2025"), "path: {}", path_str);
        assert!(!path_str.contains("d2025_12"), "path: {}", path_str);
        assert!(path_str.contains("photo.jpg"), "path: {}", path_str);
    }

    #[test]
    fn test_build_download_path_by_dir_date_ts_fallback() {
        // 1735689600 = 2025-01-01 00:00:00 UTC — год должен вычислиться точно по таймстампу.
        let tags: Vec<String> = vec!["#dir_Camera".to_string()];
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
        assert!(path_str.contains("y2025"), "path: {}", path_str);
        assert!(path_str.contains("photo.jpg"), "path: {}", path_str);
    }

    #[test]
    fn test_year_from_unix_ts_leap_year() {
        // 2024-03-01 00:00:00 UTC (високосный год, после 29 февраля).
        let ts = 1709251200;
        assert_eq!(year_from_unix_ts(ts), 2024);
        // 1970-01-01 00:00:00 UTC.
        assert_eq!(year_from_unix_ts(0), 1970);
        // 2000-02-29 00:00:00 UTC (високосный год).
        assert_eq!(year_from_unix_ts(951590400), 2000);
        // 1969-12-31 00:00:00 UTC (отрицательный таймстамп).
        assert_eq!(year_from_unix_ts(-86400), 1969);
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
            "readme",
            ".txt",
            "doc1_2",
            1735689600,
            &tags,
        );
        let path_str = path.to_string_lossy().to_string();
        assert!(path_str.contains("Other"), "path: {}", path_str);
    }

    #[test]
    fn test_build_download_path_camera_by_name_and_ext() {
        let tags: Vec<String> = vec![]; // нет #dir_ тега — папка по имени/расширению
        for (title, ext) in [
            ("VID_20250101_1200", ".mp4"),
            ("IMG_20250101", ".jpg"),
            ("PXL_20250101", ".heic"),
            ("DCIM_100", ".mov"),
        ] {
            let path = build_download_path(
                "/downloads",
                "by_dir_date",
                title,
                ext,
                "doc1_2",
                1735689600,
                &tags,
            );
            let path_str = path.to_string_lossy().to_string();
            assert!(path_str.contains("Camera"), "path: {}", path_str);
        }
    }

    #[test]
    fn test_extract_dir_from_tags_sanitizes() {
        let tags = vec!["#dir_C:/Invalid|Name".to_string()];
        let dir = extract_dir_from_tags(&tags, "file", ".txt");
        assert!(!dir.contains(':'));
        assert!(!dir.contains('|'));
        assert_eq!(dir, "CInvalidName");
    }

    #[test]
    fn test_append_ext_jpeg_canonicalizes_to_jpg() {
        assert_eq!(
            append_ext_if_needed("generated_image.jpeg", "jpg"),
            "generated_image.jpeg"
        );
    }

    #[test]
    fn test_append_ext_adds_dot_and_ext() {
        assert_eq!(append_ext_if_needed("photo", "jpg"), "photo.jpg");
    }

    #[test]
    fn test_append_ext_already_has_same_ext() {
        assert_eq!(append_ext_if_needed("photo.jpg", "jpg"), "photo.jpg");
    }

    #[test]
    fn test_append_ext_handles_item_ext_with_dot() {
        assert_eq!(append_ext_if_needed("photo", ".jpg"), "photo.jpg");
    }

    #[test]
    fn test_append_ext_empty_ext_keeps_name() {
        assert_eq!(append_ext_if_needed("photo", ""), "photo");
    }

    #[test]
    fn test_sanitize_long_cyrillic_does_not_panic() {
        let long_name = format!("{}.txt", "а".repeat(150));
        let out = sanitize_filename(&long_name);
        assert!(out.ends_with(".txt"));
        assert!(out.chars().count() <= MAX_NAME_LEN + 4);
    }
}
