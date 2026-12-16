//! Event AutoPin のドメイン型と純粋なロジック。
//!
//! ファイル・ネットワーク・時計・スレッドに直接触れない。保存は `eap-store`、
//! ジョブ実行は後続の `eap-jobs` が担当し、画面（GPUI）とCLIは入出力と型の変換だけを持つ。

pub mod archive_path;
pub mod circle_master;
pub mod config;
pub mod desktop_config;
pub mod error;
pub mod event;
pub mod fingerprint;
pub mod history_search;
pub mod identity;
pub mod json;
pub mod llm_settings;
pub mod pin;
pub mod purchase;
pub mod purchase_history;
pub mod record;
pub mod reprocess_history;
pub mod row_theme;
pub mod validate;

pub use error::{CoreError, CoreResult};
pub use event::{Circle, DocumentSummary, EventDocument, ItemRef};
pub use record::Record;
