//! 原子的なファイル書込み。同じディレクトリの一時ファイルへ書いて fsync し、
//! 置換リネームで公開する。途中で失敗しても元のファイルは壊れない。

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crate::error::{IoContext, StoreError, StoreResult};

/// Windows では同時の置換リネームが一時的に PermissionDenied になるため、
/// 公開操作をプロセス内で直列化し、短い再試行を挟む（現行 `atomic_write_json` と同じ）。
static REPLACE_LOCK: Mutex<()> = Mutex::new(());

const REPLACE_ATTEMPTS: u32 = 20;

/// `path` を `bytes` で置き換える。親ディレクトリが無いときは作らずに失敗する
/// （削除されたイベントを、遅れて動いた書き手が作り直してしまわないため）。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> StoreResult<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(StoreError::NotFound(parent.to_path_buf()));
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let mut temporary = tempfile::Builder::new()
        .prefix(&format!(".{file_name}."))
        .suffix(".tmp")
        .tempfile_in(parent)
        .at("一時ファイルの作成", parent)?;
    temporary.write_all(bytes).at("書込み", path)?;
    temporary.flush().at("書込み", path)?;
    temporary.as_file().sync_all().at("fsync", path)?;

    let _guard = REPLACE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut pending = temporary;
    for attempt in 1..=REPLACE_ATTEMPTS {
        match pending.persist(path) {
            Ok(_) => return Ok(()),
            Err(error) => {
                let retryable = error.error.kind() == std::io::ErrorKind::PermissionDenied;
                if !retryable || attempt == REPLACE_ATTEMPTS {
                    // 一時ファイルは `error.file` の Drop で削除される。
                    return Err(StoreError::io_at("ファイルの置換", path, error.error));
                }
                pending = error.file;
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    Err(StoreError::Invalid(
        "ファイルの置換を完了できませんでした".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_content_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("event.json");
        std::fs::write(&path, b"old").unwrap();
        write_atomic(&path, "新しい内容".as_bytes()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "新しい内容");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, ["event.json"]);
    }

    #[test]
    fn creates_a_new_file_but_never_a_missing_parent() {
        let dir = tempfile::tempdir().unwrap();
        write_atomic(&dir.path().join("a.json"), b"{}").unwrap();
        let missing = dir.path().join("deleted_event").join("event.json");
        let error = write_atomic(&missing, b"{}").unwrap_err();
        assert!(matches!(error, StoreError::NotFound(_)));
        assert!(!dir.path().join("deleted_event").exists());
    }

    #[test]
    fn concurrent_writers_always_leave_a_complete_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("event.json");
        std::fs::write(&path, b"0").unwrap();
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for round in 0..10 {
                        let body = format!("{index}-{round}").repeat(200);
                        write_atomic(&path, body.as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let content = std::fs::read_to_string(&path).unwrap();
        let first = &content[..content.find('-').unwrap() + 2];
        assert_eq!(content, first.repeat(200));
    }
}
