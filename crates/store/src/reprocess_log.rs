//! 再処理履歴のログ（`logs/eventtrail_studio.log`）の読み書き。
//!
//! ファイル名は既存のインストールとの互換のため旧版のまま。追記は 1 行ずつで、既存の行は
//! 書き換えない。受付の記録を保存できない時は、呼び出し側が再処理をキューへ入れない。

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use eap_core::reprocess_history::{HistoryEntry, ReprocessRecord, parse_history};

use crate::error::{IoContext, StoreResult};
use crate::layout::DataRoot;

/// 読み取る末尾の上限（現行と同じ 1MiB）。
const READ_LIMIT: u64 = 1024 * 1024;

static APPEND_LOCK: Mutex<()> = Mutex::new(());

pub fn log_path(root: &DataRoot) -> PathBuf {
    root.path().join("logs").join("eventtrail_studio.log")
}

/// 履歴を 1 行追記する。フォルダが無ければ作る。
pub fn append(root: &DataRoot, record: &ReprocessRecord) -> StoreResult<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    append_at(root, record, i64::try_from(at).unwrap_or(0))
}

pub fn append_at(root: &DataRoot, record: &ReprocessRecord, at: i64) -> StoreResult<()> {
    let path = log_path(root);
    let _guard = APPEND_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).at("ログフォルダの作成", parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .at("再処理履歴の保存", &path)?;
    writeln!(file, "{}", record.log_line(at)).at("再処理履歴の保存", &path)
}

/// 末尾 1MiB から履歴を読む。ログが無ければ空。
pub fn read(root: &DataRoot) -> StoreResult<Vec<HistoryEntry>> {
    let path = log_path(root);
    let mut file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(crate::StoreError::io_at(
                "再処理履歴の読み込み",
                &path,
                error,
            ));
        }
    };
    let len = file.metadata().at("再処理履歴の読み込み", &path)?.len();
    let offset = len.saturating_sub(READ_LIMIT);
    file.seek(SeekFrom::Start(offset))
        .at("再処理履歴の読み込み", &path)?;
    let mut bytes = Vec::new();
    file.take(READ_LIMIT)
        .read_to_end(&mut bytes)
        .at("再処理履歴の読み込み", &path)?;
    let text = String::from_utf8_lossy(&bytes);
    // 途中から読んだ時は、先頭の欠けた行を捨てる。
    let text = if offset > 0 {
        text.split_once('\n').map_or("", |(_, tail)| tail)
    } else {
        &text
    };
    Ok(parse_history(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eap_core::reprocess_history::ReprocessState;

    fn record(state: ReprocessState, name: &str) -> ReprocessRecord {
        ReprocessRecord {
            id: "0123456789abcdef0123456789abcdef".into(),
            state,
            name: name.into(),
            row: 3,
            event: "e".into(),
            url: "https://x.com/u/status/1".into(),
            identity: None,
        }
    }

    #[test]
    fn append_then_read_keeps_order_and_creates_the_log_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = DataRoot::new(dir.path());
        assert!(read(&root).unwrap().is_empty(), "ログが無ければ空");
        append_at(&root, &record(ReprocessState::Accepted, "一"), 10).unwrap();
        append_at(&root, &record(ReprocessState::Succeeded, "一"), 11).unwrap();
        let entries = read(&root).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].record.state, ReprocessState::Accepted);
        assert_eq!(entries[1].at, 11);
        assert!(log_path(&root).ends_with("logs/eventtrail_studio.log"));
    }

    #[test]
    fn append_fails_when_the_log_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        // `logs` をファイルにして、フォルダを作れない状態にする。
        fs::write(dir.path().join("logs"), "not a folder").unwrap();
        let root = DataRoot::new(dir.path());
        assert!(append(&root, &record(ReprocessState::Accepted, "一")).is_err());
    }

    #[test]
    fn only_the_tail_is_read_and_a_cut_first_line_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let root = DataRoot::new(dir.path());
        let path = log_path(&root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut body = String::new();
        // 上限を超える量の、履歴ではない行を先頭に置く。
        while (body.len() as u64) < READ_LIMIT + 1000 {
            body.push_str("[1] some other log line that is not history\n");
        }
        body.push_str(&record(ReprocessState::Failed, "末尾").log_line(99));
        body.push('\n');
        fs::write(&path, body).unwrap();
        let entries = read(&root).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].record.name, "末尾");
    }
}
