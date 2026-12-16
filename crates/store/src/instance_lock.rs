//! アプリの多重起動の検知。
//!
//! 同じデータルートで 2 つのアプリが `event.json` を編集すると、保存が競合する。新アプリどうしは
//! `.runtime/eap/instance.lock` の OS ファイルロックで防ぐ（プロセスが異常終了しても OS が解放する）。
//! 旧版（Tauri 0.1.54）はこのロックを取らないので、同じ実行ファイル名で動いている別のプロセスを
//! 一覧から探して警告に使う。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use crate::error::{IoContext, StoreError, StoreResult};
use crate::layout::DataRoot;

/// アプリ起動中は保持するロック。破棄で解放する。
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// データルートのロックを取る。別のアプリが保持中なら `AlreadyRunning`。
    pub fn acquire(root: &DataRoot) -> StoreResult<Self> {
        let dir = root.runtime_dir();
        fs::create_dir_all(&dir).at("実行時ディレクトリの作成", &dir)?;
        let path = dir.join("instance.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .at("ロックファイルを開く", &path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file, path }),
            Err(TryLockError::WouldBlock) => Err(StoreError::AlreadyRunning(path)),
            Err(TryLockError::Error(error)) => Err(StoreError::io_at("ロックの取得", &path, error)),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// `tasklist /FO CSV /NH` の出力から、`image_name` と同名で `own_pid` 以外のプロセスの PID を返す。
/// 該当なしのときの `INFO: ...` 行や壊れた行は無視する。
pub fn parse_tasklist_csv(output: &str, image_name: &str, own_pid: u32) -> Vec<u32> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let inner = line.strip_prefix('"')?.strip_suffix('"')?;
            let mut columns = inner.split("\",\"");
            let name = columns.next()?;
            let pid: u32 = columns.next()?.trim().parse().ok()?;
            (name.eq_ignore_ascii_case(image_name) && pid != own_pid).then_some(pid)
        })
        .collect()
}

/// 自分と同じ実行ファイル名で動いている別のプロセス（旧版を含む）の PID。
/// 一覧を取れないときは空（警告を出せないだけで、起動は妨げない）。
#[cfg(windows)]
pub fn other_running_instances() -> Vec<u32> {
    use std::os::windows::process::CommandExt;
    let Some(image_name) = std::env::current_exe()
        .ok()
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
    else {
        return Vec::new();
    };
    let Ok(output) = std::process::Command::new("tasklist")
        .args([
            "/FO",
            "CSV",
            "/NH",
            "/FI",
            &format!("IMAGENAME eq {image_name}"),
        ])
        .creation_flags(0x0800_0000)
        .output()
    else {
        return Vec::new();
    };
    parse_tasklist_csv(
        &String::from_utf8_lossy(&output.stdout),
        &image_name,
        std::process::id(),
    )
}

#[cfg(not(windows))]
pub fn other_running_instances() -> Vec<u32> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_instance_is_refused_until_the_first_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = DataRoot::new(dir.path());
        let first = InstanceLock::acquire(&root).unwrap();
        assert!(
            first.path().ends_with(".runtime/eap/instance.lock")
                || first.path().ends_with(r".runtime\eap\instance.lock")
        );
        match InstanceLock::acquire(&root) {
            Err(StoreError::AlreadyRunning(path)) => assert_eq!(path, first.path()),
            other => panic!("2つ目は拒否されるはず: {other:?}"),
        }
        drop(first);
        InstanceLock::acquire(&root).expect("解放後は取れる");
    }

    #[test]
    fn different_data_roots_do_not_block_each_other() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let _first = InstanceLock::acquire(&DataRoot::new(a.path())).unwrap();
        InstanceLock::acquire(&DataRoot::new(b.path())).expect("別のルートは独立");
    }

    #[test]
    fn tasklist_output_lists_other_processes_with_the_same_image_name() {
        let output = "\"EventAutoPin.exe\",\"4242\",\"Console\",\"1\",\"85,000 K\"\r\n\
                      \"EventAutoPin.exe\",\"100\",\"Console\",\"1\",\"40,000 K\"\r\n\
                      \"eventautopin.exe\",\"7\",\"Console\",\"1\",\"1 K\"\r\n\
                      \"other.exe\",\"9\",\"Console\",\"1\",\"1 K\"\r\n";
        assert_eq!(
            parse_tasklist_csv(output, "EventAutoPin.exe", 100),
            vec![4242, 7]
        );
        // 該当なし・壊れた行は無視する。
        assert!(
            parse_tasklist_csv(
                "INFO: 指定された条件に一致するタスクは実行されていません。\r\nfoo\r\n",
                "EventAutoPin.exe",
                1
            )
            .is_empty()
        );
    }
}
