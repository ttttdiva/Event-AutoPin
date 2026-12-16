//! Event AutoPin のファイル保存層。
//!
//! 保存形式は既存（Python 版・Tauri 版・Android アプリと共有）のまま変えない。
//! `event.json` や `circle_master.json` の書き手をこの層に一本化し、未知のキー・キー順・
//! 改行形式を保って読み書きする。

pub mod assets;
pub mod atomic;
pub mod circle_master_store;
pub mod config_store;
pub mod cookie;
pub mod crawl_lock;
pub mod data_backup;
pub mod env_file;
pub mod error;
pub mod event_monitor;
pub mod events;
pub mod file_info;
pub mod foam;
pub mod generations;
pub mod instance_lock;
pub mod layout;
pub mod reprocess_log;

pub use error::{StoreError, StoreResult};
pub use layout::DataRoot;
pub mod audit;
