//! 出力先ごとのクロール排他。現行の Python（`crawl_output_lock`）と同じ
//! `events/.<ディレクトリ名>.crawl.lock` に OS のファイルロックを掛けるので、旧アプリ・CLI・
//! 新アプリが同じイベントを同時に書かないよう相互排他になる。
//!
//! ロックは開いているファイルハンドルに紐づき、プロセスが異常終了しても OS が解放する。
//! ファイルが残っていることは実行中を意味しない（古いロックの判定は不要）。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{IoContext, StoreError, StoreResult};

#[derive(Debug)]
pub struct CrawlLock {
    file: File,
    path: PathBuf,
}

impl CrawlLock {
    /// 出力先（イベントのディレクトリ）のロックを取る。ディレクトリが無ければ作る
    /// （クロールがそこへ書くため。現行と同じ）。他が保持中なら `Busy`。
    pub fn acquire(output_dir: &Path) -> StoreResult<Self> {
        fs::create_dir_all(output_dir).at("出力先の作成", output_dir)?;
        Self::acquire_at_existing_parent(output_dir)
    }

    /// 復旧では元フォルダーを復元するまで存在させず、兄弟のロックだけを取得する。
    pub fn acquire_at_existing_parent(output_dir: &Path) -> StoreResult<Self> {
        let name = output_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| {
                StoreError::Invalid(format!(
                    "出力先の名前を取得できません: {}",
                    output_dir.display()
                ))
            })?;
        let parent = output_dir.parent().unwrap_or(Path::new("."));
        let path = parent.join(format!(".{name}.crawl.lock"));
        crate::file_info::check_path(parent, &path)?;

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .at("ロックファイルを開く", &path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(StoreError::Busy(output_dir.to_path_buf()));
            }
            Err(TryLockError::Error(error)) => {
                return Err(StoreError::io_at("ロックの取得", &path, error));
            }
        }
        // 空のファイルには 1 バイト書く（現行と同じ内容）。ロックを持った後なので競合しない。
        let mut existing = Vec::new();
        file.read_to_end(&mut existing)
            .at("ロックファイルの読み込み", &path)?;
        if existing.is_empty() {
            file.write_all(b"0").at("ロックファイルの書込み", &path)?;
            file.flush().at("ロックファイルの書込み", &path)?;
        }
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CrawlLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_on_the_same_output_dir_is_busy_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("イベント_20261201");
        let first = CrawlLock::acquire(&output).unwrap();
        assert!(output.is_dir());
        assert!(first.path().ends_with(".イベント_20261201.crawl.lock"));
        assert_eq!(first.path().parent().unwrap(), dir.path());
        assert!(matches!(
            CrawlLock::acquire(&output).unwrap_err(),
            StoreError::Busy(_)
        ));
        // 別のイベントは同時に取れる。
        let other = CrawlLock::acquire(&dir.path().join("別イベント")).unwrap();
        drop(first);
        let again = CrawlLock::acquire(&output).unwrap();
        drop(other);
        drop(again);
    }

    #[test]
    fn leftover_lock_file_does_not_mean_running() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("e");
        drop(CrawlLock::acquire(&output).unwrap());
        let lock_file = dir.path().join(".e.crawl.lock");
        assert!(lock_file.is_file());
        assert_eq!(fs::read(&lock_file).unwrap(), b"0");
        // 残ったファイルがあっても、保持者がいなければ取得できる。
        assert!(CrawlLock::acquire(&output).is_ok());
    }

    #[test]
    fn recovery_lock_does_not_create_the_output_directory() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("missing");
        let first = CrawlLock::acquire_at_existing_parent(&output).unwrap();
        assert!(!output.exists());
        assert!(matches!(
            CrawlLock::acquire_at_existing_parent(&output).unwrap_err(),
            StoreError::Busy(_)
        ));
        drop(first);
        assert!(CrawlLock::acquire_at_existing_parent(&output).is_ok());
        assert!(!output.exists());
    }
}
