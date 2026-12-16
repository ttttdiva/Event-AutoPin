//! サイト解析プレビュー（`parse_site_preview` / `reparse_with_feedback`）の結果の保存と表示用の要約。
//!
//! 結果は大きい（再解析に使う HTML を含む）ので、キューのログには要約だけを残し、全体は
//! `.runtime/eap/site_preview.json` へ置く。画面はこのファイルを読んで、抽出されたサークルの一覧を
//! 見せ、修正指示つきの再解析の入力にする。巡回・解析の実行そのものは別のジョブ（プレビューは
//! 画像を保存せず、`event.json` も書き換えない）。

use std::path::Path;

use anyhow::{Context, Result, ensure};
use eap_store::atomic::write_atomic;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 保存・表示するサークルの上限（巨大な応答で画面と保存先を膨らませない）。
const MAX_CIRCLES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SitePreview {
    /// 解析した URL。
    pub source_url: String,
    /// 使われたアダプター（`GenericAdapter` など。再解析では最初の解析のものを引き継ぐ）。
    pub adapter: String,
    /// 再解析に渡す HTML の要約文脈。
    pub html_context: String,
    /// 抽出されたサークル（ブリッジの形のまま）。
    pub circles: Vec<Value>,
    /// 修正指示で再解析した回数。
    pub rounds: u32,
}

/// 一覧に出す 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    pub name: String,
    pub penname: String,
    pub space: String,
}

impl SitePreview {
    /// ブリッジの応答から作る。`previous` があれば（再解析）、URL とアダプターを引き継ぎ、回数を進める。
    /// 抽出が 0 件のとき、または応答が失敗のときはエラー（空の結果で前の結果を消さない）。
    pub fn from_response(
        response: &Value,
        source_url: &str,
        previous: Option<&SitePreview>,
    ) -> Result<Self> {
        ensure!(response["status"] == "ok", "解析に失敗しました");
        let circles = response["circles"]
            .as_array()
            .context("応答にサークルの一覧がありません")?;
        ensure!(!circles.is_empty(), "サークルを 1 件も抽出できませんでした");
        let html_context = response["html_context"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| previous.map(|p| p.html_context.clone()))
            .unwrap_or_default();
        Ok(Self {
            source_url: previous.map_or_else(|| source_url.to_string(), |p| p.source_url.clone()),
            adapter: previous
                .map(|p| p.adapter.clone())
                .or_else(|| response["adapter_type"].as_str().map(str::to_string))
                .unwrap_or_default(),
            html_context,
            circles: circles.iter().take(MAX_CIRCLES).cloned().collect(),
            rounds: previous.map_or(0, |p| p.rounds + 1),
        })
    }

    pub fn rows(&self) -> Vec<PreviewRow> {
        let text = |circle: &Value, key: &str| -> String {
            circle[key]
                .as_str()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect()
        };
        self.circles
            .iter()
            .map(|circle| PreviewRow {
                name: text(circle, "name"),
                penname: text(circle, "penname"),
                space: text(circle, "space"),
            })
            .collect()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(path, &serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// 保存済みのプレビュー。ファイルが無い・壊れているときは `None`。
    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn response() -> Value {
        json!({
            "status": "ok", "adapter_type": "GenericAdapter", "html_context": "<table/>",
            "circles": [
                {"name": "サークルA", "penname": "あ", "space": "A-01", "twitter_url": "https://x.com/a"},
                {"name": "サークルB\n改行", "penname": "", "space": "B-02"}
            ]
        })
    }

    #[test]
    fn a_first_preview_keeps_the_circles_and_the_context_for_reparsing() {
        let preview =
            SitePreview::from_response(&response(), "https://example.com/e", None).unwrap();
        assert_eq!(preview.adapter, "GenericAdapter");
        assert_eq!(preview.source_url, "https://example.com/e");
        assert_eq!(preview.rounds, 0);
        let rows = preview.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            PreviewRow {
                name: "サークルA".into(),
                penname: "あ".into(),
                space: "A-01".into()
            }
        );
        assert_eq!(rows[1].name, "サークルB改行", "制御文字は表示用に落とす");
    }

    #[test]
    fn a_reparse_inherits_the_source_and_adapter_and_counts_the_round() {
        let first = SitePreview::from_response(&response(), "https://example.com/e", None).unwrap();
        let again = json!({"status": "ok", "circles": [{"name": "修正後", "space": "C-03"}], "html_context": ""});
        let second = SitePreview::from_response(&again, "ignored", Some(&first)).unwrap();
        assert_eq!(second.source_url, "https://example.com/e");
        assert_eq!(second.adapter, "GenericAdapter");
        assert_eq!(second.html_context, "<table/>", "空の文脈は前のものを使う");
        assert_eq!(second.rounds, 1);
        assert_eq!(second.circles.len(), 1);
    }

    #[test]
    fn an_empty_or_failed_response_is_an_error_and_never_replaces_a_saved_preview() {
        assert!(
            SitePreview::from_response(&json!({"status": "ok", "circles": []}), "u", None).is_err()
        );
        assert!(SitePreview::from_response(&json!({"status": "error"}), "u", None).is_err());
        assert!(SitePreview::from_response(&json!({"status": "ok"}), "u", None).is_err());
    }

    #[test]
    fn saved_previews_round_trip_and_broken_files_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("site_preview.json");
        let preview =
            SitePreview::from_response(&response(), "https://example.com/e", None).unwrap();
        preview.save(&path).unwrap();
        assert_eq!(SitePreview::load(&path), Some(preview));
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(SitePreview::load(&path), None);
        assert_eq!(SitePreview::load(&dir.path().join("none.json")), None);
    }
}
