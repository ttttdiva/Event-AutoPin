//! 設定画面の状態（GUI 非依存）。LLM role の下書き、Grok 検索、X Cookie の簡易確認、
//! EventMonitor の場所。保存は `config.yaml` / `.env` の現行と同じキーへ、他の項目を残して書く。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eap_core::config::Role;
use eap_core::llm_settings::{ROLES, RoleDraft};
use eap_pipeline::grok_probe::GrokProbe;
use eap_store::cookie::CookieDirectoryStatus;
use eap_store::event_monitor::EventMonitorCheck;
use serde_json::Value;

/// Grok 疎通確認の状態。結果は画面の明示操作 1 回につき 1 回だけ作る。
#[derive(Debug, Clone, Default)]
pub enum ProbeState {
    #[default]
    Idle,
    Running {
        mode: String,
    },
    Done {
        mode: String,
        probe: GrokProbe,
    },
    Failed {
        mode: String,
        reason: String,
    },
}

/// バックグラウンドの確認と画面の間の受け渡し。
#[derive(Debug, Clone, Default)]
pub struct ProbeSlot {
    running: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<GrokProbe, String>>>>,
}

impl ProbeSlot {
    /// 実行中でなければ `true` を返して実行中にする（二重起動の防止）。
    pub fn begin(&self) -> bool {
        !self.running.swap(true, Ordering::SeqCst)
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn finish(&self, outcome: Result<GrokProbe, String>) {
        if let Ok(mut guard) = self.result.lock() {
            *guard = Some(outcome);
        }
        self.running.store(false, Ordering::SeqCst);
    }

    /// 完了した結果を 1 度だけ取り出す。
    pub fn take(&self) -> Option<Result<GrokProbe, String>> {
        if self.is_running() {
            return None;
        }
        self.result.lock().ok().and_then(|mut guard| guard.take())
    }
}

/// 設定画面が持つ状態。
#[derive(Debug, Clone)]
pub struct SettingsModel {
    /// `ROLES` の順（テキスト・サイト構造・画像・おしながき投稿）。編集中の下書き。
    pub roles: Vec<RoleDraft>,
    /// `config.yaml` から読んだ保存済みの値（未保存の変更の判定用）。
    pub saved_roles: Vec<RoleDraft>,
    pub grok_enabled: bool,
    /// `api` / `build` / `bot`。
    pub grok_mode: String,
    pub probe: ProbeState,
    pub cookie: Option<Result<CookieDirectoryStatus, String>>,
    /// `.env` に保存されている EventMonitor の場所（空なら未設定）。
    pub event_monitor_saved: String,
    pub event_monitor: EventMonitorCheck,
}

impl Default for SettingsModel {
    fn default() -> Self {
        Self {
            roles: Vec::new(),
            saved_roles: Vec::new(),
            grok_enabled: false,
            grok_mode: eap_core::llm_settings::DEFAULT_GROK_SEARCH_MODE.to_string(),
            probe: ProbeState::Idle,
            cookie: None,
            event_monitor_saved: String::new(),
            event_monitor: EventMonitorCheck::NotConfigured,
        }
    }
}

impl SettingsModel {
    /// 保存済みの `config.yaml` から role の下書きと Grok 検索の設定を読み直す。
    /// 編集中だった未保存の下書きは破棄する（「再読込」と同じ）。
    pub fn load_from_config(&mut self, config: &Value) {
        self.roles = ROLES
            .iter()
            .map(|role| {
                let mut draft = RoleDraft::load(config, *role);
                if draft.primary.is_empty() || draft.fallback.is_empty() {
                    draft.fill_defaults();
                }
                draft
            })
            .collect();
        self.saved_roles = self.roles.clone();
        self.reload_grok(config);
        self.probe = ProbeState::Idle;
    }

    /// 1 つの role だけを保存済みの設定から読み直す（他の role の編集は残す）。
    pub fn reload_role(&mut self, index: usize, config: &Value) {
        let (Some(role), Some(draft), Some(saved)) = (
            ROLES.get(index),
            self.roles.get_mut(index),
            self.saved_roles.get_mut(index),
        ) else {
            return;
        };
        *draft = RoleDraft::load(config, *role);
        *saved = draft.clone();
    }

    /// 入力欄のモデルも含めて、保存済みの値と違うか（「未保存の変更」の表示用）。
    pub fn role_dirty(&self, index: usize, primary_model: &str, fallback_model: &str) -> bool {
        let (Some(draft), Some(saved)) = (self.roles.get(index), self.saved_roles.get(index))
        else {
            return false;
        };
        let mut current = draft.clone();
        current.primary.model = primary_model.trim().to_string();
        if current.fallback.model.trim() != fallback_model.trim() {
            current.fallback.model = fallback_model.trim().to_string();
            current.fallback_inherited = false;
        }
        current != *saved
    }

    /// Grok 検索の有効・方式だけを読み直す。
    pub fn reload_grok(&mut self, config: &Value) {
        self.grok_enabled = config
            .get("use_grok_search")
            .is_some_and(|value| match value {
                Value::Bool(flag) => *flag,
                Value::String(text) => matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                ),
                _ => false,
            });
        self.grok_mode = eap_core::llm_settings::saved_grok_mode(config).to_string();
    }

    pub fn role_index(role: Role) -> usize {
        ROLES
            .iter()
            .position(|candidate| *candidate == role)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn probe_slot_runs_once_and_hands_over_one_result() {
        let slot = ProbeSlot::default();
        assert!(slot.begin());
        assert!(!slot.begin(), "実行中は二重に始めない");
        assert!(slot.take().is_none(), "実行中は結果を取り出せない");
        slot.finish(Err("失敗".into()));
        assert!(!slot.is_running());
        assert!(matches!(slot.take(), Some(Err(reason)) if reason == "失敗"));
        assert!(slot.take().is_none(), "結果は 1 度だけ");
        assert!(slot.begin(), "完了後は次の明示操作で再び実行できる");
    }

    #[test]
    fn unsaved_changes_are_detected_including_typed_models_and_reload_is_per_role() {
        let config = json!({"text_llm_provider": "api:openai", "models": ["gpt-5.6-luna"]});
        let mut model = SettingsModel::default();
        model.load_from_config(&config);
        let text = SettingsModel::role_index(Role::Text);
        let draft_model = model.roles[text].primary.model.clone();
        let fallback_model = model.roles[text].fallback.model.clone();
        assert!(!model.role_dirty(text, &draft_model, &fallback_model));
        assert!(
            model.role_dirty(text, "other-model", &fallback_model),
            "入力欄の変更"
        );
        model.roles[text].choose_effort(eap_core::llm_settings::Which::Primary, "low");
        assert!(
            model.role_dirty(text, &draft_model, &fallback_model),
            "選択の変更"
        );
        // 別の role だけを読み直しても、編集中の role は残る。
        let vision = SettingsModel::role_index(Role::Vision);
        model.reload_role(vision, &config);
        assert!(model.role_dirty(text, &draft_model, &fallback_model));
        model.reload_role(text, &config);
        assert!(!model.role_dirty(text, &draft_model, &fallback_model));
    }

    #[test]
    fn loads_all_four_roles_and_grok_settings_from_config() {
        let config = json!({
            "use_grok_search": true, "grok_search_mode": "build",
            "text_llm_provider": "cli:codex", "models": ["m"]
        });
        let mut model = SettingsModel::default();
        model.load_from_config(&config);
        assert_eq!(model.roles.len(), 4);
        assert_eq!(
            model.roles[SettingsModel::role_index(Role::Text)]
                .primary
                .provider,
            "cli:codex"
        );
        assert!(model.grok_enabled);
        assert_eq!(model.grok_mode, "build");
        model.load_from_config(&json!({"grok_search_mode": "zzz"}));
        assert!(!model.grok_enabled);
        assert_eq!(model.grok_mode, "api", "未知の値は既定の api");
    }
}
