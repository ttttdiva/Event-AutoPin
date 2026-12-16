//! `eap-store` の失敗の型。パスと操作を含め、画面にそのまま出せる日本語の文面にする。

use std::path::{Path, PathBuf};

use eap_core::CoreError;
use eap_core::fingerprint::BaseMismatch;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Core(#[from] CoreError),
    /// 読み込み後にファイルが変更されている（保存を拒否）。
    #[error(transparent)]
    Conflict(#[from] BaseMismatch),
    #[error("見つかりません: {0}")]
    NotFound(PathBuf),
    /// 保存の直前〜直後に別の処理がファイルを書き換えた。
    #[error("{0}")]
    ChangedDuringSave(String),
    #[error("別のクロールが実行中です: {0}")]
    Busy(PathBuf),
    /// 同じデータルートで別の Event AutoPin が起動している。
    #[error("Event AutoPin はこのデータルートですでに起動しています（{0}）")]
    AlreadyRunning(PathBuf),
    #[error("YAML を処理できません: {0}")]
    Yaml(String),
    #[error("{0}")]
    Invalid(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

impl StoreError {
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub fn io_at(action: &str, path: &Path, source: std::io::Error) -> Self {
        Self::io(
            format!("{action}に失敗しました（{}）", path.display()),
            source,
        )
    }
}

/// `std::io::Result` へパスと操作を付ける。
pub trait IoContext<T> {
    fn at(self, action: &str, path: &Path) -> StoreResult<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, action: &str, path: &Path) -> StoreResult<T> {
        self.map_err(|source| StoreError::io_at(action, path, source))
    }
}
