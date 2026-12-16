//! イベントディレクトリのアセット（画像など）の一覧とハッシュ。
//! `asset_manifest.json` と `content_hash` / `asset_set_hash` の元になる（現行 `_event_asset_entries`）。

use std::fs;
use std::path::{Path, PathBuf};

use eap_core::archive_path::safe_archive_path;
use eap_core::identity::AssetEntry;

use crate::error::{IoContext, StoreError, StoreResult};
use crate::file_info::sha256_file;

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) -> StoreResult<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory).at("ディレクトリの読み込み", &directory)?;
        for entry in entries {
            let entry = entry.at("アセット一覧の読み込み", &directory)?;
            let path = entry.path();
            crate::file_info::check_path(&directory, &path)?;
            if path.is_dir() {
                pending.push(path);
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// イベントディレクトリ内の全ファイルを、パス順に並べて返す。
///
/// `event.json` と `.zip`、`skip` に挙げたファイル（作成中の ZIP など）は含めない。
/// 実体がイベントディレクトリの外にあるファイル（リンク経由）は、ホスト上の任意のファイルで
/// ハッシュが決まってしまうので拒否する。
pub fn event_asset_entries(event_dir: &Path, skip: &[&Path]) -> StoreResult<Vec<AssetEntry>> {
    let root = fs::canonicalize(event_dir).at("イベントディレクトリの解決", event_dir)?;
    let event_json = root.join("event.json");
    let skipped: Vec<PathBuf> = skip
        .iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect();

    let mut files = Vec::new();
    collect_files(event_dir, &mut files)?;
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        let resolved = fs::canonicalize(&file).at("パスの解決", &file)?;
        let is_zip = file
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
        if resolved == event_json || is_zip || skipped.contains(&resolved) {
            continue;
        }
        let relative = resolved.strip_prefix(&root).map_err(|_| {
            StoreError::Invalid(format!(
                "アセットがイベントディレクトリの外にあります: {}",
                file.display()
            ))
        })?;
        let logical = safe_archive_path(&relative.to_string_lossy())?;
        let size = fs::metadata(&resolved).at("サイズの取得", &resolved)?.len();
        entries.push(AssetEntry::sha256(logical, sha256_file(&resolved)?, size));
    }
    entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eap_core::identity::sha256_hex;

    #[test]
    fn lists_files_sorted_and_excludes_event_json_zip_and_skip() {
        let dir = tempfile::tempdir().unwrap();
        let event = dir.path().join("e");
        fs::create_dir_all(event.join("circles")).unwrap();
        fs::create_dir_all(event.join("maps")).unwrap();
        fs::write(event.join("event.json"), b"{}").unwrap();
        fs::write(event.join("circles").join("b.jpg"), b"bb").unwrap();
        fs::write(event.join("circles").join("a.jpg"), b"a").unwrap();
        fs::write(event.join("maps").join("map_01.png"), b"map").unwrap();
        fs::write(event.join("bundle.ZIP"), b"zip").unwrap();
        let partial = event.join(".out.zip.tmp");
        fs::write(&partial, b"partial").unwrap();

        let entries = event_asset_entries(&event, &[partial.as_path()]).unwrap();
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["circles/a.jpg", "circles/b.jpg", "maps/map_01.png"]);
        assert_eq!(entries[0].hash, sha256_hex(b"a"));
        assert_eq!(entries[1].size, 2);
        assert!(entries.iter().all(|entry| entry.algorithm == "sha256"));
    }

    #[test]
    fn empty_event_has_no_assets() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("event.json"), b"{}").unwrap();
        assert!(event_asset_entries(dir.path(), &[]).unwrap().is_empty());
    }
}
