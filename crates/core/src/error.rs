//! `eap-core` の失敗の型。境界（CLI・GUI・HTTP）で表示用に変換する。

use thiserror::Error;

#[derive(Debug, Error, PartialEq)]
pub enum CoreError {
    /// JSON として読めない、またはイベント文書の形になっていない。
    #[error("event.json を読み込めません: {0}")]
    InvalidDocument(String),
    /// 値が許容範囲に無い（ピン座標、購入状態など）。
    #[error("値が不正です: {0}")]
    InvalidValue(String),
    /// ZIP やアセットの相対パスが安全でない。
    #[error("安全でないパスです: {0}")]
    UnsafePath(String),
    /// 検索語などの入力条件を満たさない。
    #[error("{0}")]
    InvalidInput(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
