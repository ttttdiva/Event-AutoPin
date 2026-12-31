//! 移行前などの全体バックアップと復元。
//!
//! 対象は新アプリが書き換え得る設定・データ（`events/*/event.json`、`circle_master.json`、
//! `config.yaml`、`desktop.config.json`、`.env`、`learned_patterns/site_patterns.json`）。
//! 画像（`default_cuts/`・イベントの画像）は Rust が上書きしないのでコピーせず、希望時にハッシュだけを
//! 記録して「復元後も画像が変わっていない」ことを確かめられるようにする。
//! 復元は、バックアップのハッシュを検証してから、現在の内容と違うファイルだけを戻し、
//! 上書きする前の内容を `.runtime/eap/pre-restore/` へ退避する。バックアップに無いファイルは削除しない。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use eap_core::archive_path::safe_archive_path;
use eap_core::identity::sha256_hex;
use serde::{Deserialize, Serialize};

use crate::atomic::write_atomic;
use crate::error::{IoContext, StoreError, StoreResult};
use crate::events::EventStore;
use crate::file_info::{check_path, sha256_file};
use crate::layout::DataRoot;

pub const BACKUP_FORMAT: &str = "eventautopin_data_backup";
pub const MANIFEST_NAME: &str = "manifest.json";
const FILES_DIR: &str = "files";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFile {
    /// データルートからの相対パス（`/` 区切り）。
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub format: String,
    pub version: u32,
    pub created_at: String,
    pub source_root: String,
    /// コピーしたファイル。
    pub files: Vec<BackupFile>,
    /// ハッシュだけを記録した画像（コピーしない）。
    pub references: Vec<BackupFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReport {
    pub dir: PathBuf,
    pub files: usize,
    pub bytes: u64,
    pub references: usize,
}

fn relative_slash(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// バックアップ対象の既存ファイル（相対パス, 実パス）。
pub fn backup_targets(root: &DataRoot) -> StoreResult<Vec<(String, PathBuf)>> {
    let mut targets = Vec::new();
    let events = EventStore::new(root.events_dir());
    check_path(root.path(), &root.events_dir())?;
    if root.events_dir().is_dir() {
        for entry in events.list()? {
            targets.push((
                relative_slash(root.path(), &entry.json_path),
                entry.json_path,
            ));
        }
    }
    for path in [
        root.circle_master_json(),
        root.catalog_links_json(),
        root.config_yaml(),
        root.desktop_config_json(),
        root.dotenv(),
        root.site_patterns_json(),
    ] {
        check_path(root.path(), &path)?;
        if path.is_file() {
            targets.push((relative_slash(root.path(), &path), path));
        }
    }
    Ok(targets)
}

pub(crate) fn reference_targets(root: &DataRoot) -> StoreResult<Vec<(String, PathBuf)>> {
    let cuts = root.default_cuts_dir();
    check_path(root.path(), &cuts)?;
    let mut targets = Vec::new();
    if cuts.is_dir() {
        let entries = fs::read_dir(&cuts).at("default_cuts の読み込み", &cuts)?;
        for entry in entries {
            let entry = entry.at("標準カット一覧の読み込み", &cuts)?;
            let path = entry.path();
            check_path(&cuts, &path)?;
            if path.is_file() {
                targets.push((relative_slash(root.path(), &path), path));
            }
        }
    }
    targets.sort();
    Ok(targets)
}

fn write_new(path: &Path, bytes: &[u8]) -> StoreResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).at("ディレクトリの作成", parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .at("ファイルの作成", path)?;
    file.write_all(bytes).at("書込み", path)?;
    file.sync_all().at("fsync", path)?;
    Ok(())
}

/// `dest_root/<時刻>/` へバックアップを作る。作成後にハッシュで検証する。
pub fn create_data_backup(
    root: &DataRoot,
    dest_root: &Path,
    include_asset_references: bool,
) -> StoreResult<BackupReport> {
    let targets = backup_targets(root)?;
    if targets.is_empty() {
        return Err(StoreError::Invalid("バックアップ対象がありません".into()));
    }
    let stamp = Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
    let dir = dest_root.join(&stamp);
    fs::create_dir_all(dest_root).at("バックアップ先の作成", dest_root)?;
    fs::create_dir(&dir).at("バックアップディレクトリの作成", &dir)?;

    let mut files = Vec::new();
    let mut bytes_total = 0u64;
    for (relative, path) in targets {
        let bytes = fs::read(&path).at("読み込み", &path)?;
        write_new(&dir.join(FILES_DIR).join(&relative), &bytes)?;
        bytes_total += bytes.len() as u64;
        files.push(BackupFile {
            path: relative,
            size: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        });
    }

    let mut references = Vec::new();
    if include_asset_references {
        for (relative, path) in reference_targets(root)? {
            let size = fs::metadata(&path).at("サイズの取得", &path)?.len();
            references.push(BackupFile {
                path: relative,
                size,
                sha256: sha256_file(&path)?,
            });
        }
    }

    let manifest = BackupManifest {
        format: BACKUP_FORMAT.to_string(),
        version: 1,
        created_at: Utc::now().to_rfc3339(),
        source_root: root.path().to_string_lossy().into_owned(),
        files,
        references,
    };
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| StoreError::Invalid(format!("マニフェストを作成できません: {error}")))?;
    write_new(&dir.join(MANIFEST_NAME), text.as_bytes())?;

    // 書いた内容を読み戻して検証する。
    verify_backup(&dir)?;
    Ok(BackupReport {
        dir,
        files: manifest.files.len(),
        bytes: bytes_total,
        references: manifest.references.len(),
    })
}

/// マニフェストを読み、全ファイルのサイズ・SHA-256 を検証する。
pub fn verify_backup(dir: &Path) -> StoreResult<BackupManifest> {
    let manifest_path = dir.join(MANIFEST_NAME);
    let bytes = fs::read(&manifest_path).at("マニフェストの読み込み", &manifest_path)?;
    let manifest: BackupManifest = serde_json::from_slice(&bytes)
        .map_err(|error| StoreError::Invalid(format!("マニフェストが不正です: {error}")))?;
    if manifest.format != BACKUP_FORMAT || manifest.version != 1 || manifest.files.is_empty() {
        return Err(StoreError::Invalid(format!(
            "未対応のバックアップ形式です: {}",
            manifest.format
        )));
    }
    let mut paths = std::collections::HashSet::new();
    for file in &manifest.files {
        let logical = safe_archive_path(&file.path)?;
        let parts: Vec<_> = logical.split('/').collect();
        let allowed = matches!(
            logical.as_str(),
            "config.yaml"
                | ".env"
                | "circle_master.json"
                | "catalog_links.json"
                | "desktop.config.json"
                | "learned_patterns/site_patterns.json"
        ) || matches!(parts.as_slice(),["events",name,"event.json"] if !name.starts_with('.') && !name.ends_with([' ','.']) && !name.contains(':'));
        if !allowed || logical != file.path || !paths.insert(logical.to_lowercase()) {
            return Err(StoreError::Invalid(
                "復元対象外または重複したパスです".into(),
            ));
        }
        let path = dir.join(FILES_DIR).join(&logical);
        check_path(dir, &path)?;
        let actual = fs::read(&path)
            .map_err(|source| StoreError::io_at("バックアップファイルの読み込み", &path, source))?;
        if actual.len() as u64 != file.size || sha256_hex(&actual) != file.sha256 {
            return Err(StoreError::Invalid(format!(
                "バックアップが壊れています（{}）。復元しません",
                file.path
            )));
        }
    }
    Ok(manifest)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// 現在の内容と違っていたため書き戻したファイル。
    pub restored: Vec<String>,
    /// 現在の内容がバックアップと同じで、何もしなかったファイル。
    pub unchanged: Vec<String>,
    /// バックアップに無い、現在のイベント（削除しない）。
    pub events_not_in_backup: Vec<String>,
    /// 上書き前の内容の退避先（`dry_run` のときは作らない）。
    pub safety_snapshot: Option<PathBuf>,
    /// `dry_run` で、書き戻す予定だけを返したか。
    pub dry_run: bool,
    /// 記録した画像のうち、現在ハッシュが一致しないもの。
    pub changed_references: Vec<String>,
}

pub fn restore_data_backup(
    backup_dir: &Path,
    root: &DataRoot,
    dry_run: bool,
) -> StoreResult<RestoreReport> {
    let manifest = verify_backup(backup_dir)?;
    let mut report = RestoreReport {
        dry_run,
        ..RestoreReport::default()
    };

    let mut to_restore = Vec::new();
    for file in &manifest.files {
        let logical = safe_archive_path(&file.path)?;
        let target = root.path().join(&logical);
        check_path(root.path(), &target)?;
        let current = match fs::read(&target) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(StoreError::io_at("復元前の読み込み", &target, e)),
        };
        if current.as_deref().map(sha256_hex).as_deref() == Some(file.sha256.as_str()) {
            report.unchanged.push(logical);
        } else {
            let source = backup_dir.join(FILES_DIR).join(&logical);
            let bytes = fs::read(&source).at("バックアップファイルの読み込み", &source)?;
            if sha256_hex(&bytes) != file.sha256 {
                return Err(StoreError::ChangedDuringSave(
                    "バックアップが検証後に変わりました".into(),
                ));
            }
            to_restore.push((logical, target, current, bytes));
        }
    }

    let backed_up_events: std::collections::HashSet<&str> = manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    if root.events_dir().is_dir() {
        for entry in EventStore::new(root.events_dir()).list()? {
            let relative = relative_slash(root.path(), &entry.json_path);
            if !backed_up_events.contains(relative.as_str()) {
                report.events_not_in_backup.push(entry.dir_name);
            }
        }
    }

    for reference in &manifest.references {
        let logical = safe_archive_path(&reference.path)?;
        if !matches!(logical.split('/').collect::<Vec<_>>().as_slice(),["default_cuts",file] if !file.contains(':'))
        {
            return Err(StoreError::Invalid("標準カットの参照先が不正です".into()));
        }
        let target = root.path().join(&logical);
        check_path(root.path(), &target)?;
        let matches =
            target.is_file() && sha256_file(&target).is_ok_and(|actual| actual == reference.sha256);
        if !matches {
            report.changed_references.push(logical);
        }
    }

    if dry_run {
        report.restored = to_restore
            .into_iter()
            .map(|(logical, ..)| logical)
            .collect();
        return Ok(report);
    }

    if to_restore
        .iter()
        .any(|(_, _, current, _)| current.is_some())
    {
        let snapshot = root
            .runtime_dir()
            .join("pre-restore")
            .join(Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string());
        check_path(root.path(), &snapshot)?;
        fs::create_dir_all(&snapshot).at("復元前の退避先作成", &snapshot)?;
        for (logical, _, current, _) in &to_restore {
            if let Some(bytes) = current {
                write_new(&snapshot.join(FILES_DIR).join(logical), bytes)?;
            }
        }
        report.safety_snapshot = Some(snapshot);
    }
    for (logical, target, current, bytes) in to_restore {
        check_path(root.path(), &target)?;
        let unchanged = match fs::read(&target) {
            Ok(actual) => current.as_ref() == Some(&actual),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound && current.is_none(),
        };
        if !unchanged {
            return Err(StoreError::ChangedDuringSave(format!(
                "復元中に {logical} が変更されました"
            )));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).at("ディレクトリの作成", parent)?;
        }
        write_atomic(&target, &bytes)?;
        report.restored.push(logical);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn populate(root: &Path) {
        let event = root.join("events").join("イベント_20261201");
        fs::create_dir_all(&event).unwrap();
        fs::write(
            event.join("event.json"),
            b"{\"event\": {\"name\": \"a\"}}\n",
        )
        .unwrap();
        fs::write(event.join("photo.jpg"), b"image-bytes").unwrap();
        fs::create_dir_all(root.join("events").join(".hidden")).unwrap();
        fs::write(
            root.join("events").join(".hidden").join("event.json"),
            b"{}",
        )
        .unwrap();
        fs::write(root.join("circle_master.json"), b"{\"circles\": {}}").unwrap();
        fs::write(root.join("config.yaml"), b"url: x\n").unwrap();
        fs::write(root.join(".env"), b"OPENAI_API_KEY=secret\n").unwrap();
        fs::create_dir_all(root.join("default_cuts")).unwrap();
        fs::write(root.join("default_cuts").join("0000.jpg"), b"cut").unwrap();
    }

    #[test]
    fn backup_copies_data_files_and_records_asset_hashes_without_copying_images() {
        let work = tempfile::tempdir().unwrap();
        populate(work.path());
        let root = DataRoot::new(work.path());
        let report = create_data_backup(&root, &root.data_backups_dir(), true).unwrap();
        assert_eq!(report.files, 4);
        assert_eq!(report.references, 1);
        let manifest = verify_backup(&report.dir).unwrap();
        let names: Vec<_> = manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert!(names.contains(&"events/イベント_20261201/event.json"));
        assert!(names.contains(&".env"));
        assert!(
            !names
                .iter()
                .any(|name| name.contains("photo.jpg") || name.contains(".hidden"))
        );
        assert!(!report.dir.join("files").join("default_cuts").exists());
    }

    #[test]
    fn restore_brings_back_changed_and_deleted_files_and_keeps_a_safety_snapshot() {
        let work = tempfile::tempdir().unwrap();
        populate(work.path());
        let root = DataRoot::new(work.path());
        let report = create_data_backup(&root, &root.data_backups_dir(), true).unwrap();

        // 移行後に起きた変更: 書換え、削除、新しいイベントの追加、画像の変更。
        fs::write(work.path().join("circle_master.json"), b"CORRUPTED").unwrap();
        fs::remove_file(work.path().join("config.yaml")).unwrap();
        let new_event = work.path().join("events").join("新イベント");
        fs::create_dir_all(&new_event).unwrap();
        fs::write(new_event.join("event.json"), b"{}").unwrap();
        fs::write(
            work.path().join("default_cuts").join("0000.jpg"),
            b"changed",
        )
        .unwrap();

        let dry = restore_data_backup(&report.dir, &root, true).unwrap();
        assert!(dry.dry_run && dry.safety_snapshot.is_none());
        assert_eq!(dry.restored.len(), 2);
        assert_eq!(
            fs::read(work.path().join("circle_master.json")).unwrap(),
            b"CORRUPTED"
        );

        let restored = restore_data_backup(&report.dir, &root, false).unwrap();
        assert_eq!(restored.restored, ["circle_master.json", "config.yaml"]);
        assert_eq!(restored.unchanged.len(), 2);
        assert_eq!(restored.events_not_in_backup, ["新イベント"]);
        assert_eq!(restored.changed_references, ["default_cuts/0000.jpg"]);
        assert_eq!(
            fs::read(work.path().join("circle_master.json")).unwrap(),
            b"{\"circles\": {}}"
        );
        assert_eq!(
            fs::read(work.path().join("config.yaml")).unwrap(),
            b"url: x\n"
        );
        // 退避: 壊れた内容が残っている。バックアップに無いイベントは削除されない。
        let snapshot = restored.safety_snapshot.unwrap();
        assert_eq!(
            fs::read(snapshot.join("files").join("circle_master.json")).unwrap(),
            b"CORRUPTED"
        );
        assert!(new_event.join("event.json").is_file());

        // もう一度復元しても何も変わらない（冪等）。
        let again = restore_data_backup(&report.dir, &root, false).unwrap();
        assert!(again.restored.is_empty() && again.safety_snapshot.is_none());
    }

    #[test]
    fn corrupted_backup_is_refused_before_anything_is_written() {
        let work = tempfile::tempdir().unwrap();
        populate(work.path());
        let root = DataRoot::new(work.path());
        let report = create_data_backup(&root, &root.data_backups_dir(), false).unwrap();
        fs::write(work.path().join("circle_master.json"), b"CURRENT").unwrap();
        fs::write(report.dir.join("files").join("config.yaml"), b"tampered").unwrap();
        assert!(restore_data_backup(&report.dir, &root, false).is_err());
        assert_eq!(
            fs::read(work.path().join("circle_master.json")).unwrap(),
            b"CURRENT"
        );
    }

    #[test]
    fn manifest_paths_cannot_escape_the_root() {
        let work = tempfile::tempdir().unwrap();
        populate(work.path());
        let root = DataRoot::new(work.path());
        let report = create_data_backup(&root, &root.data_backups_dir(), false).unwrap();
        let manifest_path = report.dir.join(MANIFEST_NAME);
        let text = fs::read_to_string(&manifest_path)
            .unwrap()
            .replace("config.yaml", "../evil.yaml");
        fs::write(&manifest_path, text).unwrap();
        assert!(restore_data_backup(&report.dir, &root, false).is_err());
        assert!(!work.path().parent().unwrap().join("evil.yaml").exists());
    }
}
