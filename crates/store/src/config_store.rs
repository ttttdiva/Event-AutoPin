//! `config.yaml`（クロール設定）と `desktop.config.json` の読み書き。
//!
//! `config.yaml` はデスクトップが保存のたびに現在の設定で書き直す稼働ファイルで、
//! 未知のキーを落とさず、キー順を保つ。保存は既存設定へ「入力に含まれるキーだけ」を
//! 深くマージする（現行 `save_crawl_project_config` と同じ規則）。

use std::fs;
use std::path::{Path, PathBuf};

use eap_core::desktop_config::DesktopConfig;
use serde_json::{Map, Value};

use crate::atomic::write_atomic;
use crate::error::{StoreError, StoreResult};

#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

/// YAML を JSON 値へ（マップのキーは文字列、順序は保持）。
pub fn yaml_to_value(text: &str) -> StoreResult<Value> {
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_norway::from_str::<Value>(text).map_err(|error| StoreError::Yaml(error.to_string()))
}

pub fn value_to_yaml(value: &Value) -> StoreResult<String> {
    serde_norway::to_string(value).map_err(|error| StoreError::Yaml(error.to_string()))
}

/// 既存設定へ提示されたキーだけを反映する。
///
/// マップ同士は再帰的にマージし、入力側の空マップ `{}` は「明示的なクリア」として置換する。
/// 配列とスカラーは常に置換する。既存の未知キーは残す。
pub fn deep_merge(
    existing: &Map<String, Value>,
    incoming: &Map<String, Value>,
) -> Map<String, Value> {
    let mut result = existing.clone();
    for (key, value) in incoming {
        match value {
            Value::Object(map) if map.is_empty() => {
                result.insert(key.clone(), Value::Object(Map::new()));
            }
            Value::Object(map) => {
                let merged = match result.get(key) {
                    Some(Value::Object(current)) => deep_merge(current, map),
                    _ => map.clone(),
                };
                result.insert(key.clone(), Value::Object(merged));
            }
            other => {
                result.insert(key.clone(), other.clone());
            }
        }
    }
    result
}

impl ConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// ファイルの生テキスト（画面の編集欄用）。無ければ `None`。
    pub fn load_raw(&self) -> StoreResult<Option<String>> {
        match fs::read(&self.path) {
            Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|error| {
                StoreError::Invalid(format!("config.yaml が UTF-8 ではありません: {error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(StoreError::io_at(
                "config.yaml の読み込み",
                &self.path,
                error,
            )),
        }
    }

    /// 解析済みの設定。ファイルが無ければ空のオブジェクト。ルートがマップでなければ失敗。
    pub fn load_value(&self) -> StoreResult<Value> {
        let value = match self.load_raw()? {
            Some(text) => yaml_to_value(&text)?,
            None => Value::Object(Map::new()),
        };
        if value.is_object() {
            Ok(value)
        } else {
            Err(StoreError::Invalid(
                "config.yaml のルートはオブジェクトである必要があります".into(),
            ))
        }
    }

    /// 入力 YAML のキーだけを既存設定へマージして保存する。入力か既存が不正なら、
    /// 既存のファイルを変更せずに失敗する。
    pub fn save_merged(&self, yaml_content: &str) -> StoreResult<()> {
        let existing = match self.load_value()? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let incoming = match yaml_to_value(yaml_content)? {
            Value::Object(map) => map,
            _ => {
                return Err(StoreError::Invalid(
                    "入力 YAML のルートはオブジェクトである必要があります".into(),
                ));
            }
        };
        let merged = deep_merge(&existing, &incoming);
        let text = value_to_yaml(&Value::Object(merged))?;
        write_atomic(&self.path, text.as_bytes())
    }

    /// 現在の設定へ `edit` で変更を足して保存する。未知のキーとキー順は残る。`edit` が失敗したら
    /// 何も書かない（既存のファイルは変わらない）。マップの置き換え（古い項目の削除）が必要な
    /// 画面の保存に使う。深いマージで足りる保存は `save_merged`。
    pub fn update(
        &self,
        edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
    ) -> StoreResult<()> {
        let mut config = match self.load_value()? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        edit(&mut config).map_err(StoreError::Invalid)?;
        let text = value_to_yaml(&Value::Object(config))?;
        write_atomic(&self.path, text.as_bytes())
    }
}

/// `desktop.config.json`。無ければ既定値（プロジェクトルートは `default_root`）。
pub fn load_desktop_config(path: &Path, default_root: &str) -> StoreResult<DesktopConfig> {
    match fs::read(path) {
        Ok(bytes) => {
            let config: DesktopConfig = serde_json::from_slice(&bytes).map_err(|error| {
                StoreError::Invalid(format!("desktop.config.json が不正です: {error}"))
            })?;
            Ok(config.normalized())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(DesktopConfig::new(default_root))
        }
        Err(error) => Err(StoreError::io_at(
            "desktop.config.json の読み込み",
            path,
            error,
        )),
    }
}

/// 旧デスクトップと同じ整形（2 スペース・末尾改行なし）で保存する。
pub fn save_desktop_config(path: &Path, config: &DesktopConfig) -> StoreResult<()> {
    let text = serde_json::to_string_pretty(config).map_err(|error| {
        StoreError::Invalid(format!("desktop.config.json を作成できません: {error}"))
    })?;
    write_atomic(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_follows_the_legacy_rules() {
        let existing = json!({
            "a": 1, "keep": "x", "nested": {"p": 1, "q": {"deep": 1, "other": 2}},
            "list": [1, 2], "cleared": {"x": 1}
        });
        let incoming = json!({
            "a": 2, "nested": {"q": {"deep": 9}, "r": 3}, "list": [3], "cleared": {}, "new": true
        });
        let merged = deep_merge(existing.as_object().unwrap(), incoming.as_object().unwrap());
        assert_eq!(
            Value::Object(merged.clone()),
            json!({
                "a": 2, "keep": "x",
                "nested": {"p": 1, "q": {"deep": 9, "other": 2}, "r": 3},
                "list": [3], "cleared": {}, "new": true
            })
        );
        let keys: Vec<_> = merged.keys().cloned().collect();
        assert_eq!(keys, ["a", "keep", "nested", "list", "cleared", "new"]);
    }

    #[test]
    fn save_merged_keeps_unknown_keys_and_order_and_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        fs::write(
            &path,
            "url: https://example.com/\nfuture_key:\n  a: [1, 2]\nmodels:\n- gpt-6.1-sol\ncatalog_additional_prompt: ''\n",
        )
        .unwrap();
        let store = ConfigStore::new(&path);
        store
            .save_merged("models:\n- gpt-7\nskip_circle_images: true\ndays_before: 30\n")
            .unwrap();
        let value = store.load_value().unwrap();
        assert_eq!(value["url"], "https://example.com/");
        assert_eq!(value["future_key"], json!({"a": [1, 2]}));
        assert_eq!(value["models"], json!(["gpt-7"]));
        assert_eq!(value["catalog_additional_prompt"], "");
        assert_eq!(value["skip_circle_images"], true);
        let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "url",
                "future_key",
                "models",
                "catalog_additional_prompt",
                "skip_circle_images",
                "days_before"
            ]
        );
        // 再度同じ内容を保存しても値は変わらない。
        store.save_merged("days_before: 30\n").unwrap();
        assert_eq!(store.load_value().unwrap(), value);
    }

    #[test]
    fn update_edits_in_place_keeps_unknown_keys_and_is_atomic_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        fs::write(
            &path,
            "url: https://example.com/\nfuture_key:\n  a: [1, 2]\nmap:\n  old: 1\n",
        )
        .unwrap();
        let store = ConfigStore::new(&path);
        store
            .update(|config| {
                config.insert("map".into(), json!({"new": 2}));
                config.insert("added".into(), json!(true));
                Ok(())
            })
            .unwrap();
        let value = store.load_value().unwrap();
        assert_eq!(value["map"], json!({"new": 2}), "マップは置き換わる");
        assert_eq!(value["future_key"], json!({"a": [1, 2]}));
        assert_eq!(value["added"], true);
        let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["url", "future_key", "map", "added"]);

        let before = fs::read_to_string(&path).unwrap();
        let error = store
            .update(|config| {
                config.insert("broken".into(), json!(1));
                Err("入力が不正です".into())
            })
            .unwrap_err();
        assert!(error.to_string().contains("入力が不正です"));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn invalid_input_leaves_the_existing_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        fs::write(&path, "url: x\n").unwrap();
        let store = ConfigStore::new(&path);
        assert!(store.save_merged("- not\n- a map\n").is_err());
        assert!(store.save_merged("a: [unclosed").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "url: x\n");
        // 既存が不正なら保存しない。
        fs::write(&path, "a: [unclosed").unwrap();
        assert!(store.save_merged("b: 1\n").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "a: [unclosed");
    }

    #[test]
    fn yaml_value_round_trip_is_semantically_stable_for_japanese_and_special_strings() {
        let value = json!({
            "output_dir": concat!("//?/D:", "/fixture/events/x"),
            "name": "ソース1", "empty": "", "flag": "true", "number_like": "0123", "colon": "a: b",
            "nested": {"list": [{"url": "https://e/c", "map_urls": []}], "none": null, "f": 0.5, "i": -3},
            "empty_map": {}
        });
        let text = value_to_yaml(&value).unwrap();
        assert_eq!(yaml_to_value(&text).unwrap(), value);
    }

    #[test]
    fn missing_config_is_empty_and_non_map_root_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path().join("config.yaml"));
        assert_eq!(store.load_value().unwrap(), json!({}));
        assert_eq!(store.load_raw().unwrap(), None);
        fs::write(store.path(), "- a\n").unwrap();
        assert!(store.load_value().is_err());
    }

    #[test]
    fn desktop_config_defaults_round_trip_and_keep_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.config.json");
        let defaults = load_desktop_config(&path, "fixture/app").unwrap();
        assert_eq!(defaults.project_root, "fixture/app");
        fs::write(
            &path,
            r#"{"pythonExe":"py.exe","projectRoot":"fixture/x","timeoutMs":1000,"extraSetting":true}"#,
        )
        .unwrap();
        let loaded = load_desktop_config(&path, "ignored").unwrap();
        assert_eq!(loaded.python_exe, "py.exe");
        assert_eq!(
            loaded.timeout_ms,
            eap_core::desktop_config::DEFAULT_TIMEOUT_MS
        );
        save_desktop_config(&path, &loaded).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("\"extraSetting\": true"));
        assert!(!saved.ends_with('\n'));
    }
}
