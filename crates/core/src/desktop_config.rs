//! `desktop.config.json`（実行ファイルと同じ場所）。Python の場所・プロジェクトルート・
//! 実行時間の上限・Unlimited OCR の設定を持つ。キー名は旧デスクトップと同じ camelCase。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 全サークル再処理が途中で打ち切られないよう、旧版が保存した短いタイムアウトを
/// この値（10 時間）まで引き上げる。
pub const DEFAULT_TIMEOUT_MS: u64 = 36_000_000;

fn default_ocr_model() -> String {
    "baidu/Unlimited-OCR".into()
}
fn default_ocr_revision() -> String {
    "ee63731b6461c8afcdcc7b15352e7d2ffecc2ead".into()
}
fn default_ocr_device() -> String {
    "auto".into()
}
fn default_ocr_mode() -> String {
    "gundam".into()
}
fn default_ocr_strategy() -> String {
    "small_digits".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConfig {
    pub python_exe: String,
    pub project_root: String,
    pub timeout_ms: u64,
    #[serde(default)]
    pub foam_dir: String,
    #[serde(default = "default_ocr_model")]
    pub unlimited_ocr_model: String,
    #[serde(default)]
    pub unlimited_ocr_model_path: String,
    #[serde(default)]
    pub unlimited_ocr_venv: String,
    #[serde(default)]
    pub unlimited_ocr_hf_home: String,
    #[serde(default = "default_ocr_revision")]
    pub unlimited_ocr_revision: String,
    #[serde(default = "default_ocr_device")]
    pub unlimited_ocr_device: String,
    #[serde(default = "default_ocr_mode")]
    pub unlimited_ocr_mode: String,
    #[serde(default = "default_ocr_strategy")]
    pub unlimited_ocr_strategy: String,
    /// 未知のキー。旧デスクトップは保存時に捨てていたが、新旧どちらの版で保存しても残す。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl DesktopConfig {
    /// ファイルが無いときの既定値。`project_root` は実行ファイルのあるディレクトリ。
    pub fn new(project_root: impl Into<String>) -> Self {
        Self {
            python_exe: "python".into(),
            project_root: project_root.into(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            foam_dir: String::new(),
            unlimited_ocr_model: default_ocr_model(),
            unlimited_ocr_model_path: String::new(),
            unlimited_ocr_venv: String::new(),
            unlimited_ocr_hf_home: String::new(),
            unlimited_ocr_revision: default_ocr_revision(),
            unlimited_ocr_device: default_ocr_device(),
            unlimited_ocr_mode: default_ocr_mode(),
            unlimited_ocr_strategy: default_ocr_strategy(),
            extra: Map::new(),
        }
    }

    /// Unlimited OCR の設定をブリッジの `ocr_config` の形（snake_case のキー）にする。
    /// 空欄は空のまま渡す（ブリッジは空欄を「親環境の値を解除」として扱い、既定の場所を使う）。
    pub fn ocr_payload(&self) -> Value {
        serde_json::json!({
            "model": self.unlimited_ocr_model.trim(),
            "model_path": self.unlimited_ocr_model_path.trim(),
            "venv_path": self.unlimited_ocr_venv.trim(),
            "hf_home": self.unlimited_ocr_hf_home.trim(),
            "revision": self.unlimited_ocr_revision.trim(),
            "device": self.unlimited_ocr_device.trim(),
            "mode": self.unlimited_ocr_mode.trim(),
            "strategy": self.unlimited_ocr_strategy.trim(),
        })
    }

    /// 読み込み後の補正（短いタイムアウトの引き上げ）。
    pub fn normalized(mut self) -> Self {
        if self.timeout_ms < DEFAULT_TIMEOUT_MS {
            self.timeout_ms = DEFAULT_TIMEOUT_MS;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_payload_uses_the_bridge_keys_and_trims_blanks() {
        let mut config = DesktopConfig::new("fixture/app");
        config.unlimited_ocr_venv = "  fixture/venv  ".into();
        let payload = config.ocr_payload();
        assert_eq!(payload["venv_path"], "fixture/venv");
        assert_eq!(payload["model_path"], "", "空欄は空のまま渡す");
        assert_eq!(payload["mode"], "gundam");
        assert_eq!(payload["device"], "auto");
        assert_eq!(payload["model"], "baidu/Unlimited-OCR");
        assert_eq!(payload.as_object().map(|o| o.len()), Some(8));
    }

    #[test]
    fn legacy_file_loads_with_defaults_and_raises_short_timeout() {
        let text = r#"{"pythonExe": "fixture/python.exe", "projectRoot": "fixture/app", "timeoutMs": 600000}"#;
        let config: DesktopConfig = serde_json::from_str(text).unwrap();
        let config = config.normalized();
        assert_eq!(config.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(config.unlimited_ocr_mode, "gundam");
        assert_eq!(config.unlimited_ocr_device, "auto");
    }

    #[test]
    fn unknown_keys_survive_a_round_trip_and_known_key_order_is_stable() {
        let text =
            r#"{"pythonExe":"p","projectRoot":"r","timeoutMs":36000000,"futureSetting":{"a":1}}"#;
        let config: DesktopConfig = serde_json::from_str(text).unwrap();
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"futureSetting\":{\"a\":1}"));
        assert!(
            saved.starts_with("{\"pythonExe\":\"p\",\"projectRoot\":\"r\",\"timeoutMs\":36000000")
        );
        let again: DesktopConfig = serde_json::from_str(&saved).unwrap();
        assert_eq!(again, config);
    }

    #[test]
    fn longer_timeout_is_kept() {
        let mut config = DesktopConfig::new("fixture/app");
        config.timeout_ms = DEFAULT_TIMEOUT_MS * 2;
        assert_eq!(config.normalized().timeout_ms, DEFAULT_TIMEOUT_MS * 2);
    }
}
