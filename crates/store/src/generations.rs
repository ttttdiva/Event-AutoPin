//! 保存前の世代バックアップ。上書きする直前のバイト列を `.runtime/eap/backups/<キー>/` へ
//! 時刻付きで残し、古い世代から消す。直前の世代と同じ内容なら増やさない。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use eap_core::identity::sha256_hex;

use crate::error::{IoContext, StoreError, StoreResult};

#[derive(Debug, Clone)]
pub struct GenerationPolicy {
    /// 例: `<データルート>/.runtime/eap/backups`
    pub root: PathBuf,
    /// 残す世代数（1 以上）。
    pub keep: usize,
}

impl GenerationPolicy {
    pub fn new(root: impl Into<PathBuf>, keep: usize) -> Self {
        Self {
            root: root.into(),
            keep: keep.max(1),
        }
    }
}

fn sanitize_key(key: &str) -> String {
    key.chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

/// `bytes`（上書き前の内容）を世代として保存し、そのパスを返す。
/// 直前の世代と同一内容なら新しい世代は作らず、その既存のパスを返す。
pub fn snapshot_bytes(
    key: &str,
    extension: &str,
    bytes: &[u8],
    policy: &GenerationPolicy,
) -> StoreResult<PathBuf> {
    if key.trim_end_matches([' ', '.']).is_empty()
        || extension.is_empty()
        || !extension.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(crate::StoreError::Invalid("世代保存名が不正です".into()));
    }
    let directory = policy.root.join(sanitize_key(key));
    crate::file_info::check_path(&policy.root, &directory)?;
    fs::create_dir_all(&directory).at("バックアップ先の作成", &directory)?;
    let digest = sha256_hex(bytes);
    let short = &digest[..8];

    let mut existing = list_generations(&directory)?;
    if let Some(latest) = existing.last()
        && latest
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains(&format!("-{short}.")))
        && fs::read(latest).is_ok_and(|current| current == bytes)
    {
        return Ok(latest.clone());
    }

    let stamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ");
    let path = directory.join(format!("{stamp}-{short}.{extension}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .at("バックアップの作成", &path)?;
    file.write_all(bytes).at("バックアップの書込み", &path)?;
    file.sync_all().at("バックアップの fsync", &path)?;
    drop(file);
    let written = fs::read(&path).at("バックアップの検証", &path)?;
    if sha256_hex(&written) != digest {
        return Err(StoreError::Invalid(format!(
            "バックアップの検証に失敗しました: {}",
            path.display()
        )));
    }

    existing.push(path.clone());
    while existing.len() > policy.keep.max(1) {
        let oldest = existing.remove(0);
        // 古い世代の削除に失敗しても保存自体は続ける。
        let _ = fs::remove_file(oldest);
    }
    Ok(path)
}

/// 古い順に並べた世代のパス。
pub fn list_generations(directory: &Path) -> StoreResult<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(StoreError::io_at("世代一覧の取得", directory, e)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.at("世代一覧の取得", directory)?.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some((stamp, hash)) = stem.split_once('-') else {
            continue;
        };
        if stamp.len() == 19
            && stamp.as_bytes()[8] == b'T'
            && stamp.ends_with('Z')
            && hash.len() == 8
            && hash.bytes().all(|c| c.is_ascii_hexdigit())
            && path.is_file()
        {
            crate::file_info::check_path(directory, &path)?;
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unrelated_files_and_rejects_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let policy = GenerationPolicy::new(dir.path(), 1);
        assert!(snapshot_bytes("..", "json", b"{}", &policy).is_err());
        fs::create_dir(dir.path().join("event")).unwrap();
        let note = dir.path().join("event/000.txt");
        fs::write(&note, "残す").unwrap();
        snapshot_bytes("event", "json", b"{}", &policy).unwrap();
        assert!(note.exists());
    }

    #[test]
    fn keeps_only_the_newest_generations_and_skips_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let policy = GenerationPolicy::new(dir.path(), 3);
        let first = snapshot_bytes("event_a", "json", b"v1", &policy).unwrap();
        let again = snapshot_bytes("event_a", "json", b"v1", &policy).unwrap();
        assert_eq!(first, again);
        for version in ["v2", "v3", "v4", "v5"] {
            std::thread::sleep(std::time::Duration::from_millis(3));
            snapshot_bytes("event_a", "json", version.as_bytes(), &policy).unwrap();
        }
        let kept = list_generations(&dir.path().join("event_a")).unwrap();
        assert_eq!(kept.len(), 3);
        let contents: Vec<String> = kept
            .iter()
            .map(|path| fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(contents, ["v3", "v4", "v5"]);
    }

    #[test]
    fn unsafe_characters_in_keys_do_not_escape_the_backup_root() {
        let dir = tempfile::tempdir().unwrap();
        let policy = GenerationPolicy::new(dir.path(), 2);
        let path = snapshot_bytes(r"..\evil/名前:x", "json", b"{}", &policy).unwrap();
        assert!(path.starts_with(dir.path()));
        assert_eq!(path.parent().unwrap().parent().unwrap(), dir.path());
    }
}
