//! 対象 UID とプレビュー時点の内容を固定し、端末版への切替前に旧フォルダーを保全する。
use crate::{
    archive::{Stage, valid_uid},
    diff::{self, SyncDiff},
};
use anyhow::{Context, Result, bail, ensure};
use eap_core::{
    EventDocument,
    identity::{first_event_identifier, sha256_hex},
};
use eap_store::{
    DataRoot,
    atomic::write_atomic,
    crawl_lock::CrawlLock,
    events::{EVENT_JSON, EventStore},
    file_info::sha256_file,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

type Snapshot = BTreeMap<PathBuf, String>;
const JOURNAL_PREFIX: &str = "replace-";
const JOURNAL_SUFFIX: &str = ".pending.json";

fn ensure_unlinked(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    ensure!(
        !metadata.is_symlink(),
        "リンクを経由できません: {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "リンクを経由できません: {}",
            path.display()
        );
    }
    Ok(())
}

fn local_metadata(root: &Path, path: &Path) -> Result<Option<fs::Metadata>> {
    let mut current = root.to_path_buf();
    let mut found = None;
    for part in path.strip_prefix(root)?.components() {
        let Component::Normal(name) = part else {
            bail!("不正な相対パスです: {}", path.display());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure_unlinked(&current, &metadata)?;
                found = Some(metadata);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(found)
}

fn inspect(dir: &Path) -> Result<Snapshot> {
    let mut paths = vec![dir.to_owned()];
    let mut hashes = Snapshot::new();
    while let Some(path) = paths.pop() {
        let meta = fs::symlink_metadata(&path)?;
        ensure_unlinked(&path, &meta)?;
        if meta.is_dir() {
            for f in fs::read_dir(&path)? {
                paths.push(f?.path());
            }
        } else {
            ensure!(meta.is_file());
            hashes.insert(path.strip_prefix(dir)?.to_owned(), sha256_file(&path)?);
        }
    }
    Ok(hashes)
}

fn snapshot_hash(snapshot: &Snapshot) -> String {
    let mut entries = Vec::new();
    for (path, hash) in snapshot {
        let name = path.as_os_str().as_encoded_bytes();
        entries.extend_from_slice(&(name.len() as u64).to_le_bytes());
        entries.extend_from_slice(name);
        entries.extend_from_slice(hash.as_bytes());
    }
    sha256_hex(&entries)
}

fn sync_backup_dir(root: &DataRoot) -> PathBuf {
    root.generation_backups_dir().join("sync")
}

fn prepared_prefix(id: Uuid) -> String {
    format!(".prepare-{id}-")
}

#[derive(Deserialize, Serialize)]
struct PublishJournal {
    event_dir_name: String,
    prepared_dir_name: String,
    previous_hash: String,
    incoming_hash: String,
}

impl PublishJournal {
    fn read(path: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    fn prepared_path(&self, base: &Path, id: Uuid) -> Result<PathBuf> {
        let prefix = prepared_prefix(id);
        let suffix = self.prepared_dir_name.strip_prefix(prefix.as_str());
        ensure!(
            suffix
                .is_some_and(|name| !name.is_empty()
                    && name.bytes().all(|byte| byte.is_ascii_alphanumeric())),
            "同期の作業フォルダー名が不正です"
        );
        Ok(base.join(&self.prepared_dir_name))
    }
}

fn verify_snapshot(directory: &Path, expected: &str) -> Result<()> {
    let snapshot = inspect(directory)?;
    ensure!(
        snapshot.contains_key(Path::new(EVENT_JSON)) && snapshot_hash(&snapshot) == expected,
        "同期の記録と内容が一致しません: {}",
        directory.display()
    );
    Ok(())
}

/// 中断した端末からの反映を、元データまたは反映済みの状態へ収束させる。
/// 起動時、巡回や GUI の読み込みを始める前に呼ぶ。照合できないデータは変更せずエラーにする。
/// 戻り値は元フォルダーへ戻したイベント数。
pub fn recover_pending_publish(root: &DataRoot) -> Result<usize> {
    let base = sync_backup_dir(root);
    if local_metadata(root.path(), &base)?.is_none() {
        return Ok(0);
    }
    let mut restored = 0;
    for entry in fs::read_dir(&base)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix(JOURNAL_PREFIX))
            .and_then(|name| name.strip_suffix(JOURNAL_SUFFIX))
            .and_then(|part| Uuid::parse_str(part).ok())
        else {
            continue;
        };
        let journal_path = entry.path();
        restored += usize::from(
            recover_publish(root, &base, id, &journal_path)
                .with_context(|| format!("中断された同期の復旧（{}）", journal_path.display()))?,
        );
    }
    Ok(restored)
}

fn recover_publish(root: &DataRoot, base: &Path, id: Uuid, journal_path: &Path) -> Result<bool> {
    let Some(metadata) = local_metadata(root.path(), journal_path)? else {
        return Ok(false);
    };
    ensure!(metadata.is_file(), "同期の記録がファイルではありません");
    let journal = PublishJournal::read(journal_path)?;
    let events = root.events_dir();
    ensure!(
        local_metadata(root.path(), &events)?.is_some_and(|meta| meta.is_dir()),
        "イベントの親フォルダーを確認できません"
    );
    let live = EventStore::new(events).entry(&journal.event_dir_name)?.dir;
    let _lock = CrawlLock::acquire_at_existing_parent(&live)?;
    if local_metadata(root.path(), journal_path)?.is_none() {
        return Ok(false);
    }
    let prepared = journal.prepared_path(base, id)?;
    let backup = base.join(id.to_string());
    let backup_exists = local_metadata(root.path(), &backup)?.is_some();
    let live_exists = local_metadata(root.path(), &live)?.is_some();
    if backup_exists {
        verify_snapshot(&backup, &journal.previous_hash)?;
    }
    let restored = match (live_exists, backup_exists) {
        (false, true) => {
            fs::rename(&backup, &live)?;
            true
        }
        (true, true) => {
            verify_snapshot(&live, &journal.incoming_hash)?;
            false
        }
        (true, false) => {
            verify_snapshot(&live, &journal.previous_hash)?;
            false
        }
        (false, false) => bail!("復旧元が見つかりません: {}", backup.display()),
    };
    if local_metadata(root.path(), &prepared)?.is_some() {
        fs::remove_dir_all(prepared)?;
    }
    fs::remove_file(journal_path)?;
    Ok(restored)
}
/// 同期対象の UID を決め、`event.json` のルート `event_uid` に確定させる。戻り値は
/// `(UID, 書き換えたか)`。端末（`database.ts` の `validSingleEventUid`）と受信側
/// （`archive::parse`）はルートの `event_uid` を前提にするため、`locate` が使う
/// `first_event_identifier` と同じ UID を必ずルートへ置く。
///
/// - 既存の ID があれば変えない（`event.event_id` などルート以外にだけある場合は同じ値を
///   ルートへ写す）。同期 UID に使えない文字を含むときは、変えずにエラーにする。
/// - どこにも無いときだけ、フォルダー名から決まる `ev_<16桁>` を作る。
///
/// 他のキー・並び・内容は `EventDocument` がそのまま保つ。保存は呼び出し側が
/// `eap_store::events::save_event`（原子的な書込み・読み戻し・世代バックアップ）で行う。
pub fn assign_event_uid(document: &mut EventDocument, dir_name: &str) -> Result<(String, bool)> {
    if let Some(root) = document.extra().get("event_uid")
        && !root.is_null()
        && !root.is_string()
    {
        bail!("event.json のルート event_uid が文字列ではありません。値を確認してください");
    }
    let uid = match first_event_identifier(&document.to_value()) {
        Some(existing) => {
            ensure!(
                valid_uid(&existing),
                "既存のイベントID「{existing}」は同期UIDに使えない文字を含みます（使えるのは英数字・-・_、256文字以内）。値は変更していません"
            );
            existing
        }
        None => format!("ev_{}", &sha256_hex(dir_name.as_bytes())[..16]),
    };
    let stored = document.extra().get("event_uid").and_then(|v| v.as_str());
    if stored == Some(uid.as_str()) {
        return Ok((uid, false));
    }
    document.extra_mut().set("event_uid", uid.clone());
    Ok((uid, true))
}

/// 同じ UID を持つイベントのフォルダー。UID の取り方は `assign_event_uid` と同じ
/// （ルート `event_uid` → `event_id` など → `event`・`metadata` 内）。
pub fn locate(root: &DataRoot, uid: &str) -> Result<PathBuf> {
    let store = EventStore::new(root.events_dir());
    let mut found = None;
    for entry in store.list()? {
        let loaded = store
            .load(&entry)
            .with_context(|| format!("{} を読み込めません", entry.json_path.display()))?;
        if first_event_identifier(&loaded.document.to_value()).as_deref() == Some(uid) {
            ensure!(found.is_none(), "イベントUIDが重複しています");
            found = Some(entry.dir);
        }
    }
    found.context("同期先がありません")
}
pub struct Preview {
    uid: String,
    dir: PathBuf,
    original: Snapshot,
    incoming: Snapshot,
}
impl Preview {
    pub fn new(root: &DataRoot, stage: &Stage) -> Result<Self> {
        let data = stage.event.to_value();
        let uid = data["event_uid"].as_str().context("UIDなし")?.to_owned();
        let dir = locate(root, &uid)?;
        Ok(Self {
            uid,
            original: inspect(&dir)?,
            dir,
            incoming: inspect(stage.path())?,
        })
    }
    /// 受信内容を PC へ反映したとき、PC の内容に何が起きるか。反映はしない。
    pub fn diff(&self, stage: &Stage) -> Result<SyncDiff> {
        let local = EventDocument::parse(&fs::read(self.dir.join("event.json"))?)?;
        Ok(diff::build(
            &local.to_value(),
            &self.dir,
            &stage.event.to_value(),
            stage.path(),
        ))
    }
    /// PC の内容を端末へ送ったとき、端末（受信した内容）に何が起きるか。`diff` の逆向き。
    pub fn diff_to_device(&self, stage: &Stage) -> Result<SyncDiff> {
        let local = EventDocument::parse(&fs::read(self.dir.join("event.json"))?)?;
        Ok(diff::build(
            &stage.event.to_value(),
            stage.path(),
            &local.to_value(),
            &self.dir,
        ))
    }

    pub fn ensure_current(&self, root: &DataRoot) -> Result<()> {
        ensure!(
            locate(root, &self.uid)? == self.dir && inspect(&self.dir)? == self.original,
            "差分の確認後に PC 側のイベントが変更されました。同期を開始し直してください"
        );
        Ok(())
    }

    pub fn publish(self, root: &DataRoot, stage: &Stage) -> Result<PathBuf> {
        ensure!(locate(root, &self.uid)? == self.dir);
        ensure!(local_metadata(root.path(), &self.dir)?.is_some());
        let _lock = CrawlLock::acquire_at_existing_parent(&self.dir)?;
        ensure!(inspect(stage.path())? == self.incoming);
        let base = sync_backup_dir(root);
        local_metadata(root.path(), &base)?;
        fs::create_dir_all(&base)?;
        let id = Uuid::new_v4();
        let prepared = tempfile::Builder::new()
            .prefix(&prepared_prefix(id))
            .tempdir_in(&base)?;
        for path in self.incoming.keys() {
            let dest = prepared.path().join(path);
            fs::create_dir_all(dest.parent().context("親ディレクトリ")?)?;
            fs::copy(stage.path().join(path), &dest)?;
            fs::File::options().write(true).open(&dest)?.sync_all()?;
        }
        ensure!(inspect(prepared.path())? == self.incoming && locate(root, &self.uid)? == self.dir);
        ensure!(
            inspect(&self.dir)? == self.original,
            "プレビュー後に変更されました"
        );
        let journal_path = base.join(format!("{JOURNAL_PREFIX}{id}{JOURNAL_SUFFIX}"));
        let journal = PublishJournal {
            event_dir_name: self
                .dir
                .file_name()
                .and_then(|name| name.to_str())
                .context("イベントフォルダー名を取得できません")?
                .to_owned(),
            prepared_dir_name: prepared
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .context("同期の作業フォルダー名を取得できません")?
                .to_owned(),
            previous_hash: snapshot_hash(&self.original),
            incoming_hash: snapshot_hash(&self.incoming),
        };
        write_atomic(&journal_path, &serde_json::to_vec(&journal)?)?;
        let backup = base.join(id.to_string());
        if let Err(error) = fs::rename(&self.dir, &backup) {
            let _ = fs::remove_file(&journal_path);
            return Err(error.into());
        }
        if let Err(e) = fs::rename(prepared.path(), &self.dir) {
            ensure!(
                local_metadata(root.path(), &self.dir)?.is_none(),
                "元フォルダーへ復元できません（復元先が存在します）。復元元 {}",
                backup.display()
            );
            fs::rename(&backup, &self.dir)
                .with_context(|| format!("復元元 {}", backup.display()))?;
            let _ = fs::remove_file(&journal_path);
            return Err(e.into());
        }
        // 同期の反映は完了済み。記録を消せなかったときは次回起動で照合して片付ける。
        let _ = fs::remove_file(&journal_path);
        Ok(backup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &[u8] =
        br#"{"event_uid":"ev1","event":{"name":"Example"},"circles":[{"checked":0}]}"#;
    const AFTER: &[u8] =
        br#"{"event_uid":"ev1","event":{"name":"Example"},"circles":[{"checked":1}]}"#;

    struct InterruptedPublish {
        _temp: tempfile::TempDir,
        root: DataRoot,
        live: PathBuf,
        backup: PathBuf,
        prepared: PathBuf,
        journal_path: PathBuf,
    }

    fn write_event(directory: &Path, event: &[u8], asset: &[u8]) -> Result<()> {
        fs::create_dir_all(directory.join("maps"))?;
        fs::write(directory.join(EVENT_JSON), event)?;
        fs::write(directory.join("maps/floor.png"), asset)?;
        Ok(())
    }

    impl InterruptedPublish {
        fn new() -> Result<Self> {
            let temp = tempfile::tempdir()?;
            let root = DataRoot::new(temp.path());
            let event_dir_name = "即売会".to_owned();
            let live = root.events_dir().join(&event_dir_name);
            let base = sync_backup_dir(&root);
            let id = Uuid::new_v4();
            let prepared_dir_name = format!("{}test", prepared_prefix(id));
            let prepared = base.join(&prepared_dir_name);
            write_event(&live, BEFORE, b"original map")?;
            write_event(&prepared, AFTER, b"updated map")?;
            let journal = PublishJournal {
                event_dir_name,
                prepared_dir_name,
                previous_hash: snapshot_hash(&inspect(&live)?),
                incoming_hash: snapshot_hash(&inspect(&prepared)?),
            };
            let journal_path = base.join(format!("{JOURNAL_PREFIX}{id}{JOURNAL_SUFFIX}"));
            write_atomic(&journal_path, &serde_json::to_vec(&journal)?)?;
            Ok(Self {
                _temp: temp,
                root,
                live,
                backup: base.join(id.to_string()),
                prepared,
                journal_path,
            })
        }
    }

    #[test]
    fn restart_restores_event_and_assets_if_only_backup_move_completed() -> Result<()> {
        let fixture = InterruptedPublish::new()?;
        fs::rename(&fixture.live, &fixture.backup)?;
        let lock = CrawlLock::acquire_at_existing_parent(&fixture.live)?;
        assert!(recover_pending_publish(&fixture.root).is_err());
        assert!(!fixture.live.exists());
        drop(lock);

        assert_eq!(recover_pending_publish(&fixture.root)?, 1);
        assert_eq!(fs::read(fixture.live.join(EVENT_JSON))?, BEFORE);
        assert_eq!(
            fs::read(fixture.live.join("maps/floor.png"))?,
            b"original map"
        );
        assert!(!fixture.backup.exists());
        assert!(!fixture.prepared.exists());
        assert!(!fixture.journal_path.exists());
        assert_eq!(recover_pending_publish(&fixture.root)?, 0);
        Ok(())
    }

    #[test]
    fn restart_keeps_published_event_and_backup_if_both_moves_completed() -> Result<()> {
        let fixture = InterruptedPublish::new()?;
        fs::rename(&fixture.live, &fixture.backup)?;
        fs::rename(&fixture.prepared, &fixture.live)?;

        assert_eq!(recover_pending_publish(&fixture.root)?, 0);
        assert_eq!(fs::read(fixture.live.join(EVENT_JSON))?, AFTER);
        assert_eq!(
            fs::read(fixture.live.join("maps/floor.png"))?,
            b"updated map"
        );
        assert_eq!(fs::read(fixture.backup.join(EVENT_JSON))?, BEFORE);
        assert_eq!(
            fs::read(fixture.backup.join("maps/floor.png"))?,
            b"original map"
        );
        assert!(!fixture.journal_path.exists());
        Ok(())
    }

    #[test]
    fn restart_preserves_both_folders_when_live_data_conflicts() -> Result<()> {
        let fixture = InterruptedPublish::new()?;
        fs::rename(&fixture.live, &fixture.backup)?;
        write_event(&fixture.live, AFTER, b"independently restored map")?;

        assert!(recover_pending_publish(&fixture.root).is_err());
        assert_eq!(
            fs::read(fixture.live.join("maps/floor.png"))?,
            b"independently restored map"
        );
        assert_eq!(
            fs::read(fixture.backup.join("maps/floor.png"))?,
            b"original map"
        );
        assert!(fixture.prepared.is_dir());
        assert!(fixture.journal_path.is_file());
        Ok(())
    }
}
