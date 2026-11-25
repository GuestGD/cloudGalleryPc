use std::path::{Path, PathBuf};

/// Windows-недопустимые символы в имени файла.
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
pub fn build_download_path(
    download_dir: &str,
    organize_mode: &str,
    item_title: &str,
    item_ext: &str,
    doc_key: &str,
    date_ts: i64,
) -> PathBuf {
    let dir = match organize_mode {
        "by_date_dir" => {
            let date = chrono_date_from_ts(date_ts);
            PathBuf::from(download_dir).join(date)
        }
        _ => PathBuf::from(download_dir),
    };

    let base_name = if item_title.is_empty() { "unnamed" } else { item_title };
    let safe = sanitize_filename(base_name);
    let name_with_ext = if safe.ends_with(item_ext) {
        safe
    } else {
        format!("{}{}", safe, item_ext)
    };

    let full = dir.join(name_with_ext);
    resolve_collision(&full, doc_key)
}

fn chrono_date_from_ts(ts: i64) -> String {
    // Простое представление даты без зависимости от chrono: YYYY-MM-DD.
    let secs = ts as i64;
    let days = secs / 86400;
    let year = 1970 + (days / 365) as i32; // приближённо, достаточно для имени папки
    let month = 1 + ((days % 365) / 30) as u32;
    let day = 1 + (days % 30) as u32;
    format!("{:04}-{:02}-{:02}", year, month, day)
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
        let path = build_download_path("/downloads", "flat", "фото", ".jpg", "doc1_2", 0);
        assert_eq!(path.parent().unwrap().to_string_lossy(), "/downloads");
        assert!(path.to_string_lossy().contains(".jpg"));
    }

    #[test]
    fn test_build_download_path_by_date() {
        let path = build_download_path("/downloads", "by_date_dir", "фото", ".jpg", "doc1_2", 1700000000);
        assert!(path.to_string_lossy().contains("2023"), "path: {:?}", path);
    }
}
