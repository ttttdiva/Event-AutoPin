//! プロバイダー API から取得した利用可能モデルの一覧（設定画面の候補）。
//!
//! 取得は Python ブリッジの `list_model_catalog`（一覧の GET だけ。モデルは呼ばない）。画面の明示操作
//! 1 回につき 1 回だけ呼び、API キーは Rust 側では扱わない（ブリッジが `.env` から読む）。固定の候補
//! リストを正本にせず、取得できた一覧を優先し、取得できなかった provider は理由を示して手入力に任せる。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{Local, NaiveDate};
use serde_json::{Value, json};

use crate::queue::call_bridge;

/// 応答を待つ上限。provider ごとの待ち時間（8 秒）と複数ページを見込む。
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const CANDIDATES: &str = "candidates_v1";

fn is_text_candidate(provider: &str, id: &str) -> bool {
    if !matches!(provider, "openai" | "gemini") {
        return true;
    }
    let id = id.to_lowercase();
    ![
        "embedding",
        "moderation",
        "transcrib",
        "audio",
        "tts",
        "whisper",
        "dall-e",
        "gpt-image",
        "image-generation",
        "realtime",
    ]
    .iter()
    .any(|marker| id.contains(marker))
}

fn error_status(message: &Value) -> &'static str {
    match message.as_str() {
        Some("HTTP 401" | "HTTP 403") => "permission_denied",
        Some("HTTP 429") => "rate_limited",
        Some("timeout") => "timeout",
        _ => "transport_error",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogModel {
    pub provider: String,
    pub id: String,
    pub label: String,
    pub availability: String,
    pub image_input: Option<bool>,
    /// API が広告している推論強度（無ければ空）。
    pub efforts: Vec<String>,
}

impl CatalogModel {
    /// 提供終了済みのモデルは候補にしない。
    pub fn is_selectable(&self) -> bool {
        self.availability != "retired"
    }
}

/// 取得できなかった provider とその理由（`permission_denied` / `rate_limited` / `timeout` など）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogProblem {
    pub provider: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelCatalog {
    pub models: Vec<CatalogModel>,
    pub problems: Vec<CatalogProblem>,
    pub queried: Vec<String>,
    pub without_key: Vec<String>,
}

fn safe_text(value: &Value, limit: usize) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn names(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|name| safe_text(name, 40))
        .filter(|name| !name.is_empty())
        .collect()
}

/// 画面に出す provider 名。
pub fn provider_label(provider: &str) -> &str {
    match provider {
        "openai" => "OpenAI",
        "gemini" => "Gemini",
        "anthropic" => "Anthropic",
        "xai" => "xAI",
        other => other,
    }
}

/// 設定の provider 値（`api:openai`）から、一覧の provider 名（`openai`）。CLI の provider は `None`。
pub fn catalog_provider(setting: &str) -> Option<&str> {
    setting.strip_prefix("api:")
}

fn problem_label(status: &str) -> &'static str {
    match status {
        "permission_denied" => "キーが無効か権限がありません",
        "rate_limited" => "利用制限中です",
        "timeout" => "時間切れです",
        _ => "通信できませんでした",
    }
}

impl ModelCatalog {
    /// ブリッジの応答から作る。`models` が配列でなければ失敗（空の一覧を成功扱いにしない）。
    pub fn from_response(response: &Value) -> Result<Self> {
        Self::from_response_on(response, Local::now().date_naive())
    }

    fn from_response_on(response: &Value, today: NaiveDate) -> Result<Self> {
        // 旧ブリッジ・スタブは一覧を確定済み。新形式の応答だけを分類する。
        let native = response["catalog_format"] == CANDIDATES;
        let items = response["models"]
            .as_array()
            .context("モデル一覧を取得できませんでした（応答に一覧がありません）")?;
        let mut models = Vec::new();
        for group in items.chunk_by(|a, b| a["provider"] == b["provider"]) {
            let mut entries: Vec<_> = group.iter().collect();
            if native {
                // 取得順を保ち、表示用の文字数制限をかける前の ID で比較する。
                entries.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
            }
            models.extend(entries.into_iter().filter_map(|item| {
                let id = safe_text(&item["id"], 200);
                let provider = safe_text(&item["provider"], 40);
                if id.is_empty() || provider.is_empty() {
                    return None;
                }
                if native && !is_text_candidate(&provider, item["id"].as_str()?) {
                    return None;
                }
                let mut availability = safe_text(&item["availability"], 40);
                if native
                    && provider == "openai"
                    && let Some(date) = item["shutdown_date"].as_str()
                    && let Ok(shutdown) = date.parse::<NaiveDate>()
                {
                    availability = if shutdown <= today {
                        "retired"
                    } else {
                        "scheduled_retirement"
                    }
                    .to_string();
                }
                let label = safe_text(&item["label"], 200);
                Some(CatalogModel {
                    provider,
                    label: if label.is_empty() { id.clone() } else { label },
                    id,
                    availability,
                    image_input: item["image_input"].as_bool(),
                    efforts: names(&item["reasoning_efforts"]),
                })
            }));
        }
        let problems = response["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| CatalogProblem {
                provider: safe_text(&item["provider"], 40),
                status: if native {
                    error_status(&item["message"]).to_string()
                } else {
                    safe_text(&item["status"], 40)
                },
            })
            .collect();
        Ok(Self {
            models,
            problems,
            queried: names(&response["providers_queried"]),
            without_key: names(&response["providers_without_key"]),
        })
    }

    /// `api:openai` のような設定値に対応する、選べるモデル（提供終了を除く）。
    pub fn models_for(&self, setting: &str) -> Vec<&CatalogModel> {
        let Some(provider) = catalog_provider(setting) else {
            return Vec::new();
        };
        self.models
            .iter()
            .filter(|model| model.provider == provider && model.is_selectable())
            .collect()
    }

    /// 取得結果の 1 行表示（provider ごとの件数、取得できなかった理由、キー未設定）。
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for provider in &self.queried {
            if let Some(problem) = self.problems.iter().find(|p| &p.provider == provider) {
                parts.push(format!(
                    "{}: {}",
                    provider_label(provider),
                    problem_label(&problem.status)
                ));
            } else {
                let count = self
                    .models
                    .iter()
                    .filter(|m| &m.provider == provider && m.is_selectable())
                    .count();
                parts.push(format!("{}: {count} 件", provider_label(provider)));
            }
        }
        if !self.without_key.is_empty() {
            let labels: Vec<&str> = self.without_key.iter().map(|p| provider_label(p)).collect();
            parts.push(format!("キー未設定（{}）", labels.join("・")));
        }
        if parts.is_empty() {
            "取得できる provider がありません".to_string()
        } else {
            parts.join(" / ")
        }
    }
}

/// モデル一覧を 1 回だけ取得する。`bridge_root` はブリッジを動かす場所、`project_root` は `.env` を読む場所。
pub fn fetch_model_catalog(
    bridge_root: &Path,
    project_root: &Path,
    python: &Path,
) -> Result<ModelCatalog> {
    let payload = json!({
        "project_root": project_root.to_string_lossy().replace('\\', "/"),
        "catalog_format": CANDIDATES,
    });
    let response = call_bridge(
        "list_model_catalog",
        &payload,
        bridge_root,
        python,
        Some(FETCH_TIMEOUT),
    )?;
    ModelCatalog::from_response(&response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_catalog_matches_standalone_bridge_without_network() -> Result<()> {
        use std::{fs, path::PathBuf};
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("src"))?;
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
        fs::write(
            root.join("src/__init__.py"),
            format!("__path__.append({})\n", json!(source))
                + r#"
import os, urllib.request
from src.utils import model_catalog as catalog
for names in catalog.KEY_ENV_NAMES.values():
    for name in names:
        os.environ.pop(name, None)
os.environ.update(OPENAI_API_KEY="synthetic", GEMINI_API_KEY="synthetic")
def blocked(*args, **kwargs):
    raise AssertionError("network not allowed")
urllib.request.build_opener = blocked
def get(url, headers):
    if url == catalog.ENDPOINTS["openai"]:
        return {"data":[{"id":"z"},{"id":"old","shutdown_date":"2001-01-01"},
                        {"id":"a"},{"id":"audio-example"}]}
    raise catalog.CatalogError("HTTP 429")
original = catalog.list_model_catalog
catalog.list_model_catalog = lambda **kwargs: original(get_json=get, **kwargs)
"#,
        )?;
        let python = std::env::var_os("LOCAL_CHECK_PYTHON")
            .map_or_else(|| PathBuf::from("python"), PathBuf::from);
        let legacy = call_bridge(
            "list_model_catalog",
            &json!({"project_root":root}),
            root,
            &python,
            Some(FETCH_TIMEOUT),
        )?;
        let actual = fetch_model_catalog(root, root, &python)?;
        assert_eq!(actual, ModelCatalog::from_response(&legacy)?);
        assert_eq!(actual.models_for("api:openai").len(), 2);
        assert_eq!(actual.problems[0].status, "rate_limited");
        Ok(())
    }

    #[test]
    fn native_catalog_matches_legacy_selection_and_errors() -> Result<()> {
        let mut candidates = response();
        candidates["catalog_format"] = json!(CANDIDATES);
        candidates["models"] = json!([
            {"provider":"openai", "id":"old", "shutdown_date":"2026-02-01"},
            {"provider":"openai", "id":"WHISPER-1"},
            {"provider":"openai", "id":"gpt-5.6-luna", "availability":"available"},
            {"provider":"gemini", "id":"text-Embedding"},
            {"provider":"xai", "id":"grok-4.7", "label":"Grok 4.7\n", "availability":"available",
             "image_input":true, "reasoning_efforts":["low","high"]}
        ]);
        candidates["errors"] = json!([{"provider":"gemini","message":"HTTP 403"}]);
        let today = "2026-02-01".parse()?;
        let catalog = ModelCatalog::from_response_on(&candidates, today)?;
        assert_eq!(catalog, ModelCatalog::from_response(&response())?);
        candidates["models"][0]["shutdown_date"] = json!("2026-02-02");
        let scheduled = ModelCatalog::from_response_on(&candidates, today)?;
        assert_eq!(
            scheduled.models_for("api:openai")[1].availability,
            "scheduled_retirement"
        );
        Ok(())
    }

    #[test]
    fn native_catalog_preserves_provider_order_and_legacy_responses() -> Result<()> {
        let mut result = json!({
            "models":[
                {"provider":"xai","id":"z-audio"},
                {"provider":"xai","id":"a"},
                {"provider":"anthropic","id":"audio"},
                {"provider":"openai","id":"audio"}
            ],
            "errors":[{"status":"legacy","message":"HTTP 429"}]
        });
        let legacy = ModelCatalog::from_response(&result)?;
        assert_eq!(legacy.models.len(), 4);
        assert_eq!(legacy.models[0].id, "z-audio");
        assert_eq!(legacy.problems[0].status, "legacy");
        result["catalog_format"] = json!(CANDIDATES);
        let native = ModelCatalog::from_response(&result)?;
        assert_eq!(
            native
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "z-audio", "audio"]
        );
        assert_eq!(native.problems[0].status, "rate_limited");
        assert_eq!(error_status(&json!("HTTP 401")), "permission_denied");
        assert_eq!(error_status(&json!("timeout")), "timeout");
        assert_eq!(error_status(&json!("HTTP 503")), "transport_error");
        Ok(())
    }

    fn response() -> Value {
        json!({
            "status": "ok",
            "models": [
                {"provider": "openai", "id": "gpt-5.6-luna", "label": "gpt-5.6-luna", "availability": "available", "image_input": null},
                {"provider": "openai", "id": "old", "label": "old", "availability": "retired"},
                {"provider": "xai", "id": "grok-4.7", "label": "Grok 4.7\n", "availability": "available",
                 "image_input": true, "reasoning_efforts": ["low", "high"]},
                {"provider": "", "id": "orphan"}
            ],
            "errors": [{"provider": "gemini", "status": "permission_denied", "message": "HTTP 403"}],
            "providers_queried": ["openai", "gemini", "xai"],
            "providers_without_key": ["anthropic"]
        })
    }

    #[test]
    fn models_are_listed_per_setting_value_without_retired_or_incomplete_entries() {
        let catalog = ModelCatalog::from_response(&response()).unwrap();
        assert_eq!(catalog.models.len(), 3, "provider の無い項目は捨てる");
        let openai: Vec<&str> = catalog
            .models_for("api:openai")
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(openai, ["gpt-5.6-luna"], "提供終了のモデルは候補にしない");
        let grok = catalog.models_for("api:xai");
        assert_eq!(grok[0].label, "Grok 4.7", "制御文字は落とす");
        assert_eq!(grok[0].image_input, Some(true));
        assert_eq!(grok[0].efforts, ["low", "high"]);
        assert!(catalog.models_for("cli:codex").is_empty());
        assert!(catalog.models_for("api:gemini").is_empty());
    }

    #[test]
    fn the_summary_reports_counts_failures_and_missing_keys() {
        let catalog = ModelCatalog::from_response(&response()).unwrap();
        assert_eq!(
            catalog.summary(),
            "OpenAI: 1 件 / Gemini: キーが無効か権限がありません / xAI: 1 件 / キー未設定（Anthropic）"
        );
        let none = ModelCatalog::from_response(&json!({"models": []})).unwrap();
        assert_eq!(none.summary(), "取得できる provider がありません");
    }

    #[test]
    fn a_response_without_a_models_array_is_an_error() {
        assert!(ModelCatalog::from_response(&json!({"status": "ok"})).is_err());
        assert!(ModelCatalog::from_response(&json!({"models": "x"})).is_err());
    }

    #[test]
    fn provider_names_map_between_settings_and_catalog() {
        assert_eq!(catalog_provider("api:gemini"), Some("gemini"));
        assert_eq!(catalog_provider("cli:grok"), None);
        assert_eq!(provider_label("anthropic"), "Anthropic");
        assert_eq!(provider_label("zzz"), "zzz");
    }
}
