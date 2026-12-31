//! データルート（既存の Python 版・Tauri 版と共有するディレクトリ）の配置。
//!
//! 保存形式は変えない。新アプリが派生データ（バックアップ、検索索引、サムネイル）を
//! 置く場所は `.runtime/eap/` に限り、消しても再生成・再取得できる物だけを置く。

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataRoot {
    root: PathBuf,
}

impl DataRoot {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn events_dir(&self) -> PathBuf {
        self.root.join("events")
    }

    pub fn circle_master_json(&self) -> PathBuf {
        self.root.join("circle_master.json")
    }

    pub fn default_cuts_dir(&self) -> PathBuf {
        self.root.join("default_cuts")
    }

    pub fn config_yaml(&self) -> PathBuf {
        self.root.join("config.yaml")
    }

    pub fn desktop_config_json(&self) -> PathBuf {
        self.root.join("desktop.config.json")
    }

    /// 48 の通知に正しいイベントUIDが付かない投稿を、40 で人が確定した対応。
    /// 正規ユーザーデータ（派生物 `.runtime/eap` ではない）。
    pub fn catalog_links_json(&self) -> PathBuf {
        self.root.join("catalog_links.json")
    }

    pub fn dotenv(&self) -> PathBuf {
        self.root.join(".env")
    }

    pub fn site_patterns_json(&self) -> PathBuf {
        self.root
            .join("learned_patterns")
            .join("site_patterns.json")
    }

    /// X の Cookie（Netscape 形式）。
    pub fn cookies_dir(&self) -> PathBuf {
        self.root.join("cookies")
    }

    /// twscrape のアカウント DB。
    pub fn twscrape_accounts_db(&self) -> PathBuf {
        self.root.join("accounts.db")
    }

    /// 新アプリの派生データ置き場。Git 管理外。
    pub fn runtime_dir(&self) -> PathBuf {
        self.root.join(".runtime").join("eap")
    }

    /// 保存前の世代バックアップ（`event.json`・`circle_master.json`）。
    pub fn generation_backups_dir(&self) -> PathBuf {
        self.runtime_dir().join("backups")
    }

    /// 移行前などの全体バックアップ。
    pub fn data_backups_dir(&self) -> PathBuf {
        self.runtime_dir().join("data-backups")
    }
}
