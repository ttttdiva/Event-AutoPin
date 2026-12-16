//! ZIP メンバー・アセット参照の相対パス検証（現行 `_safe_archive_path` と同じ規則）。

use crate::error::{CoreError, CoreResult};

/// 区切りを `/` に揃え、絶対パス・ドライブ指定・UNC・`..`・NUL を拒否する。
pub fn safe_archive_path(path: &str) -> CoreResult<String> {
    let normalized = path.replace('\\', "/");
    if normalized.contains('\0') {
        return Err(CoreError::UnsafePath("NUL を含むパスです".into()));
    }
    let bytes = normalized.as_bytes();
    let drive_qualified = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if normalized.starts_with('/') || drive_qualified {
        return Err(CoreError::UnsafePath(format!(
            "相対パスである必要があります: {path}"
        )));
    }
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.contains(&"..") {
        return Err(CoreError::UnsafePath(format!(
            "親ディレクトリへの参照は使えません: {path}"
        )));
    }
    if parts.is_empty() {
        return Err(CoreError::UnsafePath("空のパスです".into()));
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_separators_and_dots() {
        assert_eq!(
            safe_archive_path("circles\\a.jpg").unwrap(),
            "circles/a.jpg"
        );
        assert_eq!(
            safe_archive_path("./circles//a.jpg").unwrap(),
            "circles/a.jpg"
        );
    }

    #[test]
    fn rejects_unsafe_paths() {
        for bad in [
            "/etc/passwd",
            "C:foo",
            concat!("c:", "\\x"),
            "//server/share",
            "a/../b",
            "..",
            "",
            ".",
            "a\0b",
        ] {
            assert!(
                safe_archive_path(bad).is_err(),
                "{bad:?} は拒否される必要がある"
            );
        }
    }
}
