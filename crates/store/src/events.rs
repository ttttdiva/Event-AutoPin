//! `events/<名前_日付_接尾辞>/event.json` の列挙・読込・保存。
//!
//! 保存は現行の `save_event_json`（指紋・SHA-256 の照合、保存前バックアップ、読み戻し検証）と
//! 同じ安全性を保つ。この層が `event.json` の唯一の書き手になる想定で、Python の
//! パイプラインは staging への出力か差分の返却に寄せる（設計ノード 移行設計）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use eap_core::EventDocument;
use eap_core::fingerprint::{ExpectedBase, FileFingerprint};
use eap_core::history_search::{HistorySearch, HistorySearchResponse, Ymd};
use eap_core::identity::sha256_hex;
use eap_core::json::JsonStyle;

use crate::atomic::write_atomic;
use crate::error::{IoContext, StoreError, StoreResult};
use crate::file_info::fingerprint_of;
use crate::generations::{GenerationPolicy, snapshot_bytes};

pub const EVENT_JSON: &str = "event.json";

/// 保存の「確認→バックアップ→書込み→読み戻し」を 1 本に直列化する（プロセス内）。
static SAVE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventEntry {
    /// ディレクトリ名（スラッグ）。
    pub dir_name: String,
    pub dir: PathBuf,
    pub json_path: PathBuf,
}

/// 読み込んだ `event.json`。
#[derive(Debug, Clone)]
pub struct LoadedEvent {
    pub entry: EventEntry,
    pub document: EventDocument,
    /// 読み込み時のファイルの書式（保存時に同じ書式で書く）。
    pub style: JsonStyle,
    pub fingerprint: FileFingerprint,
    pub sha256: String,
    /// 読み込んだバイト列そのもの（照合・差分検出用）。
    pub raw: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct SaveOptions {
    /// 読み込み時の指紋。空なら照合しない（新規保存）。
    pub expected: ExpectedBase,
    /// 指定すると、上書きする前の内容を世代として残す。
    pub backup: Option<GenerationPolicy>,
    /// 未指定なら、既存ファイルの書式を検出し、無ければ `JsonStyle::EVENT`。
    pub style: Option<JsonStyle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveReceipt {
    pub path: PathBuf,
    pub saved_circles: usize,
    pub fingerprint: FileFingerprint,
    pub sha256: String,
    /// 内容が変わらなかったときは書き込まない（更新時刻も変えない）。
    pub written: bool,
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct EventStore {
    events_dir: PathBuf,
}

impl EventStore {
    pub fn new(events_dir: impl Into<PathBuf>) -> Self {
        Self {
            events_dir: events_dir.into(),
        }
    }

    pub fn events_dir(&self) -> &Path {
        &self.events_dir
    }

    /// `event.json` を持つイベントを、ディレクトリ名の順に返す。
    /// 隠しディレクトリ（`.` 始まり。ロックやステージング用）は対象外。
    pub fn list(&self) -> StoreResult<Vec<EventEntry>> {
        if !self.events_dir.is_dir() {
            return Err(StoreError::NotFound(self.events_dir.clone()));
        }
        let mut entries = Vec::new();
        let read =
            fs::read_dir(&self.events_dir).at("eventsフォルダの読み込み", &self.events_dir)?;
        for entry in read {
            let entry = entry.at("イベント一覧の読み込み", &self.events_dir)?;
            let dir = entry.path();
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            if dir_name.starts_with('.') || !dir.is_dir() {
                continue;
            }
            let json_path = dir.join(EVENT_JSON);
            crate::file_info::check_path(&self.events_dir, &json_path)?;
            if json_path.is_file() {
                entries.push(EventEntry {
                    dir_name,
                    dir,
                    json_path,
                });
            }
        }
        entries.sort_by(|left, right| left.dir_name.cmp(&right.dir_name));
        Ok(entries)
    }

    pub fn entry(&self, dir_name: &str) -> StoreResult<EventEntry> {
        if dir_name.is_empty()
            || dir_name.starts_with('.')
            || dir_name.contains(['/', '\\', ':'])
            || dir_name.ends_with([' ', '.'])
        {
            return Err(StoreError::Invalid("イベントフォルダー名が不正です".into()));
        }
        let dir = self.events_dir.join(dir_name);
        crate::file_info::check_path(&self.events_dir, &dir.join(EVENT_JSON))?;
        Ok(EventEntry {
            dir_name: dir_name.to_string(),
            json_path: dir.join(EVENT_JSON),
            dir,
        })
    }

    pub fn load(&self, entry: &EventEntry) -> StoreResult<LoadedEvent> {
        load_event(entry)
    }

    pub fn load_by_name(&self, dir_name: &str) -> StoreResult<LoadedEvent> {
        load_event(&self.entry(dir_name)?)
    }

    /// 過去出展検索。読めない `event.json` は件数だけ報告して続ける。
    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
        today: Ymd,
    ) -> StoreResult<HistorySearchResponse> {
        let mut search = HistorySearch::new(query, today)?;
        for entry in self.list()? {
            match load_event(&entry) {
                Ok(loaded) => {
                    let dir_text = entry.dir.to_string_lossy().replace('\\', "/");
                    search.add_event(&entry.dir_name, &dir_text, &loaded.document);
                }
                Err(_) => search.skip_event(),
            }
        }
        Ok(search.finish(limit))
    }
}

pub fn load_event(entry: &EventEntry) -> StoreResult<LoadedEvent> {
    let raw = match fs::read(&entry.json_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(StoreError::NotFound(entry.json_path.clone()));
        }
        Err(error) => {
            return Err(StoreError::io_at(
                "event.json の読み込み",
                &entry.json_path,
                error,
            ));
        }
    };
    let metadata = fs::metadata(&entry.json_path).at("event.json の状態取得", &entry.json_path)?;
    let document = EventDocument::parse(&raw)?;
    Ok(LoadedEvent {
        entry: entry.clone(),
        style: JsonStyle::detect(&raw),
        fingerprint: fingerprint_of(&metadata, &raw),
        sha256: sha256_hex(&raw),
        document,
        raw,
    })
}

/// `json_path` へ保存する。`options.expected` が空でなければ、現在のファイルと照合して
/// 不一致なら保存しない。
pub fn save_event(
    json_path: &Path,
    document: &EventDocument,
    options: &SaveOptions,
) -> StoreResult<SaveReceipt> {
    let _guard = SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let original = match fs::read(json_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(StoreError::io_at("event.json の読み込み", json_path, error)),
    };
    if !options.expected.is_empty() {
        let Some(bytes) = original.as_deref() else {
            return Err(StoreError::NotFound(json_path.to_path_buf()));
        };
        let metadata = fs::metadata(json_path).at("event.json の状態取得", json_path)?;
        options
            .expected
            .check(&fingerprint_of(&metadata, bytes), bytes)?;
    }

    let style = options
        .style
        .or_else(|| original.as_deref().map(JsonStyle::detect))
        .unwrap_or(JsonStyle::EVENT);
    let new_bytes = document.to_bytes(style);

    let backup = match (&options.backup, original.as_deref()) {
        (Some(policy), Some(bytes)) => {
            let key = json_path.parent().and_then(Path::file_name).map_or_else(
                || "event".to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            Some(snapshot_bytes(&key, "json", bytes, policy)?)
        }
        _ => None,
    };

    let unchanged = original.as_deref() == Some(new_bytes.as_slice());
    if !unchanged {
        // 確認からここまでに別の処理が書き換えていないか。
        if let Some(bytes) = original.as_deref()
            && fs::read(json_path).ok().as_deref() != Some(bytes)
        {
            return Err(StoreError::ChangedDuringSave(
                "event.json が保存の途中で変更されました。読み込み直してください".into(),
            ));
        }
        write_atomic(json_path, &new_bytes)?;
        let saved = fs::read(json_path).at("保存結果の読み戻し", json_path)?;
        if saved != new_bytes {
            return Err(StoreError::ChangedDuringSave(
                "保存後の event.json が書き込んだ内容と一致しません".into(),
            ));
        }
    }

    let final_bytes = if unchanged {
        &new_bytes
    } else {
        &fs::read(json_path).at("読み込み", json_path)?
    };
    let metadata = fs::metadata(json_path).at("event.json の状態取得", json_path)?;
    Ok(SaveReceipt {
        path: json_path.to_path_buf(),
        saved_circles: document.circles().len(),
        fingerprint: fingerprint_of(&metadata, final_bytes),
        sha256: sha256_hex(final_bytes),
        written: !unchanged,
        backup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eap_core::json::{LineEnding, to_pretty_bytes};
    use serde_json::{Value, json};

    fn sample() -> Value {
        json!({
            "event": {"name": "テスト", "date": "2026-12-01", "future_key": [1, {"a": null}]},
            "circles": [{"name": "A", "checked": 0, "pin_x": 0.5, "pin_y": 0.25, "items": [{"name": "新刊", "price": 500}]}],
            "metadata": {"format_version": "3.0"},
            "event_uid": "uid-1"
        })
    }

    fn write_event(root: &Path, slug: &str, value: &Value) -> PathBuf {
        let dir = root.join(slug);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(EVENT_JSON);
        fs::write(&path, to_pretty_bytes(value, JsonStyle::EVENT)).unwrap();
        path
    }

    #[test]
    fn list_skips_hidden_dirs_and_dirs_without_event_json() {
        let dir = tempfile::tempdir().unwrap();
        write_event(dir.path(), "b_event", &sample());
        write_event(dir.path(), "a_event", &sample());
        write_event(dir.path(), ".staging", &sample());
        fs::create_dir_all(dir.path().join("empty")).unwrap();
        fs::write(dir.path().join(".x.crawl.lock"), b"0").unwrap();
        let names: Vec<_> = EventStore::new(dir.path())
            .list()
            .unwrap()
            .into_iter()
            .map(|entry| entry.dir_name)
            .collect();
        assert_eq!(names, ["a_event", "b_event"]);
        assert!(EventStore::new(dir.path().join("none")).list().is_err());
    }

    #[test]
    fn load_then_save_without_changes_does_not_touch_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_event(dir.path(), "e", &sample());
        let store = EventStore::new(dir.path());
        let loaded = store.load_by_name("e").unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        let receipt = save_event(&path, &loaded.document, &SaveOptions::default()).unwrap();
        assert!(!receipt.written);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(receipt.fingerprint, loaded.fingerprint);
        assert_eq!(receipt.sha256, loaded.sha256);
    }

    #[test]
    fn edit_and_save_preserves_unknown_keys_style_and_other_circles() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_event(dir.path(), "e", &sample());
        let loaded = EventStore::new(dir.path()).load_by_name("e").unwrap();
        let mut document = loaded.document.clone();
        document.circles_mut()[0].set_status(eap_core::purchase::PurchaseStatus::Bought);
        let options = SaveOptions {
            expected: ExpectedBase {
                content_hash: Some(loaded.fingerprint.content_hash.clone()),
                sha256: Some(loaded.sha256.clone()),
                ..ExpectedBase::default()
            },
            ..SaveOptions::default()
        };
        let receipt = save_event(&path, &document, &options).unwrap();
        assert!(receipt.written);
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut expected = sample();
        expected["circles"][0]["checked"] = json!(1);
        assert_eq!(saved, expected);
        // 書式は LF・末尾改行ありのまま。
        let bytes = fs::read(&path).unwrap();
        assert_eq!(JsonStyle::detect(&bytes).line_ending, LineEnding::Lf);
        assert!(bytes.ends_with(b"}\n"));
    }

    #[test]
    fn stale_fingerprint_refuses_to_save_and_leaves_the_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_event(dir.path(), "e", &sample());
        let loaded = EventStore::new(dir.path()).load_by_name("e").unwrap();
        // 他の処理（Python の再処理など）が書き換えた。
        let mut changed = sample();
        changed["event"]["name"] = json!("別の処理が変更");
        fs::write(&path, to_pretty_bytes(&changed, JsonStyle::EVENT)).unwrap();
        let on_disk = fs::read(&path).unwrap();

        let options = SaveOptions {
            expected: ExpectedBase {
                content_hash: Some(loaded.fingerprint.content_hash.clone()),
                ..ExpectedBase::default()
            },
            ..SaveOptions::default()
        };
        let mut document = loaded.document.clone();
        document.event_mut().set("memo", "自分の変更");
        let error = save_event(&path, &document, &options).unwrap_err();
        assert!(matches!(error, StoreError::Conflict(_)), "{error}");
        assert_eq!(fs::read(&path).unwrap(), on_disk);

        let sha_options = SaveOptions {
            expected: ExpectedBase {
                sha256: Some(loaded.sha256.clone()),
                ..ExpectedBase::default()
            },
            ..SaveOptions::default()
        };
        assert!(matches!(
            save_event(&path, &document, &sha_options).unwrap_err(),
            StoreError::Conflict(_)
        ));
        assert_eq!(fs::read(&path).unwrap(), on_disk);
    }

    #[test]
    fn expected_base_on_a_missing_file_is_not_found_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone").join(EVENT_JSON);
        let document = EventDocument::from_value(sample()).unwrap();
        let options = SaveOptions {
            expected: ExpectedBase {
                file_size: Some(1),
                ..ExpectedBase::default()
            },
            ..SaveOptions::default()
        };
        assert!(matches!(
            save_event(&path, &document, &options).unwrap_err(),
            StoreError::NotFound(_)
        ));
        assert!(!dir.path().join("gone").exists());
    }

    #[test]
    fn save_creates_a_generation_backup_of_the_previous_content() {
        let dir = tempfile::tempdir().unwrap();
        let backups = tempfile::tempdir().unwrap();
        let path = write_event(dir.path(), "e", &sample());
        let original = fs::read(&path).unwrap();
        let loaded = EventStore::new(dir.path()).load_by_name("e").unwrap();
        let mut document = loaded.document.clone();
        document.event_mut().set("memo", "変更");
        let options = SaveOptions {
            backup: Some(GenerationPolicy::new(backups.path(), 5)),
            ..SaveOptions::default()
        };
        let receipt = save_event(&path, &document, &options).unwrap();
        let backup = receipt.backup.unwrap();
        assert_eq!(fs::read(backup).unwrap(), original);
        assert_ne!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn crlf_files_keep_crlf_when_saved() {
        let dir = tempfile::tempdir().unwrap();
        let event_dir = dir.path().join("e");
        fs::create_dir_all(&event_dir).unwrap();
        let path = event_dir.join(EVENT_JSON);
        let style = JsonStyle {
            line_ending: LineEnding::CrLf,
            trailing_newline: false,
        };
        fs::write(&path, to_pretty_bytes(&sample(), style)).unwrap();
        let loaded = load_event(&EventStore::new(dir.path()).entry("e").unwrap()).unwrap();
        assert_eq!(loaded.style, style);
        let mut document = loaded.document.clone();
        document.event_mut().set("memo", "m");
        save_event(&path, &document, &SaveOptions::default()).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(JsonStyle::detect(&bytes), style);
    }

    #[test]
    fn invalid_json_is_an_error_not_an_empty_document() {
        let dir = tempfile::tempdir().unwrap();
        let event_dir = dir.path().join("broken");
        fs::create_dir_all(&event_dir).unwrap();
        fs::write(event_dir.join(EVENT_JSON), b"{not json").unwrap();
        let store = EventStore::new(dir.path());
        assert!(store.load_by_name("broken").is_err());
        assert!(matches!(
            store.load_by_name("missing"),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn history_search_reads_the_store_and_counts_unreadable_events() {
        let dir = tempfile::tempdir().unwrap();
        write_event(
            dir.path(),
            "past",
            &json!({"event": {"name": "過去イベント", "date": "2024-05-03"},
                "circles": [{"name": "ことのは工房", "items": [{"name": "琴葉BOOK"}]}]}),
        );
        let broken = dir.path().join("broken");
        fs::create_dir_all(&broken).unwrap();
        fs::write(broken.join(EVENT_JSON), b"{").unwrap();
        let today = Ymd::new(2026, 1, 1).unwrap();
        let response = EventStore::new(dir.path())
            .search_history("ことのは", 10, today)
            .unwrap();
        assert_eq!(response.scanned_events, 1);
        assert_eq!(response.skipped_events, 1);
        assert_eq!(response.total_matches, 1);
        assert!(response.results[0].event_dir.ends_with("/past"));
    }
}
