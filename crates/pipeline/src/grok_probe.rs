//! Grok 検索（api / build / bot）の送信前の利用可否確認。
//!
//! 画面の明示操作 1 回につき Python ブリッジの `probe_grok_search` を 1 度だけ呼ぶ（自動実行・
//! 再試行・大量送信はしない）。ブリッジの確認は送信しない: API は `XAI_API_KEY` の有無、Build は
//! 既存の無送信 models probe、Bot はローカルの binding と desktop-status だけを見る。
//! 理由の文面は秘密抜きの短い固定語で、ここでも長さと制御文字を絞ってから画面へ渡す。

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::queue::call_bridge;

/// 応答を待つ上限（現行画面と同じ 15 秒）。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// 1 つの方式の確認結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeProbe {
    pub mode: &'static str,
    pub available: bool,
    /// `configured` / `authenticated` / `missing` など。値の中身は含まない。
    pub auth_status: String,
    pub reason: Option<String>,
}

/// 全方式の確認結果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GrokProbe {
    pub modes: Vec<ModeProbe>,
}

impl GrokProbe {
    pub fn mode(&self, mode: &str) -> Option<&ModeProbe> {
        self.modes.iter().find(|probe| probe.mode == mode)
    }

    /// 選択中の方式 1 行の表示。
    pub fn summary_for(&self, mode: &str) -> String {
        match self.mode(mode) {
            Some(probe) if probe.available => format!("{} 利用可能", mode.to_uppercase()),
            Some(probe) => format!(
                "{}：{}",
                mode.to_uppercase(),
                probe.reason.as_deref().unwrap_or("利用できません")
            ),
            None => format!("{} 利用可否不明", mode.to_uppercase()),
        }
    }
}

fn safe_text(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect()
}

/// ブリッジの戻り値から方式ごとの結果を取り出す。`modes` が無ければ失敗。
pub fn parse_probe(result: &Value) -> Result<GrokProbe> {
    let modes = result["modes"].as_object();
    ensure!(
        modes.is_some(),
        "Grok検索の利用可否を確認できませんでした（応答に方式の結果がありません）"
    );
    let mut probe = GrokProbe::default();
    for mode in ["api", "build", "bot"] {
        let Some(entry) = modes
            .and_then(|map| map.get(mode))
            .filter(|v| v.is_object())
        else {
            continue;
        };
        probe.modes.push(ModeProbe {
            mode: match mode {
                "api" => "api",
                "build" => "build",
                _ => "bot",
            },
            available: entry["available"].as_bool() == Some(true),
            auth_status: safe_text(entry["auth_status"].as_str().unwrap_or("unknown"), 40),
            reason: entry["reason"]
                .as_str()
                .map(|text| safe_text(text, 240))
                .filter(|text| !text.is_empty()),
        });
    }
    ensure!(
        !probe.modes.is_empty(),
        "Grok検索の利用可否を確認できませんでした（方式の結果が空です）"
    );
    Ok(probe)
}

/// 送信前の利用可否確認を 1 回だけ実行する。`mode` は選択中の方式（設定へ未保存でも反映する）。
/// `bridge_root` はブリッジ（`src/commands/desktop_bridge.py`）を実行する場所、`project_root` は
/// `.env` と `config.yaml` を読む場所（通常は同じ）。
pub fn probe_grok_search(
    bridge_root: &Path,
    project_root: &Path,
    python: &Path,
    mode: &str,
) -> Result<GrokProbe> {
    let payload = json!({
        "project_root": project_root.to_string_lossy().replace('\\', "/"),
        "grok_search_mode": mode,
    });
    let result = call_bridge(
        "probe_grok_search",
        &payload,
        bridge_root,
        python,
        Some(PROBE_TIMEOUT),
    )?;
    parse_probe(&result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_response_is_parsed_per_mode_without_secrets() {
        let response = json!({
            "status": "ok", "job": "probe_grok_search", "mode": null, "available": false,
            "settings": {"enabled": true},
            "modes": {
                "api": {"available": true, "authenticated": true, "auth_status": "configured", "reason": null},
                "build": {"available": false, "installed": false, "auth_status": "unavailable",
                          "reason": "Grok Buildを利用できません"},
                "bot": {"available": false, "auth_status": "unconfigured",
                        "reason": "grok_bot_chat設定が未設定です\nsecond line"}
            }
        });
        let probe = parse_probe(&response).unwrap();
        assert_eq!(probe.modes.len(), 3);
        assert!(probe.mode("api").unwrap().available);
        assert_eq!(probe.mode("api").unwrap().reason, None);
        assert_eq!(probe.summary_for("api"), "API 利用可能");
        assert_eq!(
            probe.summary_for("build"),
            "BUILD：Grok Buildを利用できません"
        );
        let bot = probe.mode("bot").unwrap();
        assert!(!bot.reason.as_deref().unwrap().contains('\n'));
        assert_eq!(probe.summary_for("zzz"), "ZZZ 利用可否不明");
    }

    #[test]
    fn missing_or_empty_modes_are_an_error_not_a_pass() {
        assert!(parse_probe(&json!({"status": "ok"})).is_err());
        assert!(parse_probe(&json!({"modes": {}})).is_err());
        assert!(parse_probe(&json!({"modes": {"api": "nope"}})).is_err());
    }

    #[test]
    fn overlong_reasons_are_bounded() {
        let response = json!({"modes": {"api": {"available": false, "reason": "あ".repeat(1000)}}});
        let probe = parse_probe(&response).unwrap();
        assert_eq!(
            probe.modes[0].reason.as_deref().unwrap().chars().count(),
            240
        );
        assert_eq!(probe.modes[0].auth_status, "unknown");
    }
}
