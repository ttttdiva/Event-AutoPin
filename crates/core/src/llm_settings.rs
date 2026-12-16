//! LLM の role 選択（provider・model・reasoning effort・予備候補）と Grok 検索方式の編集モデル。
//!
//! 画面は `RoleDraft` を編集し、`apply` が `config.yaml` の現行と同じキーへ書く。保存の規則は
//! `docs/provider-roles.md`。読み取り側は `config::ConfigView::role` が正本で、この編集モデルで
//! 書いた値は同じ読み取り結果になる（往復テストで固定）。未知のキー・他 role の値は触らない。

use serde_json::{Map, Value};

use crate::config::{
    Candidate, ConfigView, DEFAULT_IMAGE_FALLBACK_EFFORT, DEFAULT_IMAGE_FALLBACK_MODEL,
    DEFAULT_IMAGE_FALLBACK_PROVIDER, DEFAULT_IMAGE_PRIMARY_EFFORT, DEFAULT_IMAGE_PRIMARY_MODEL,
    DEFAULT_IMAGE_PRIMARY_PROVIDER, DEFAULT_TEXT_FALLBACK_EFFORT, DEFAULT_TEXT_FALLBACK_MODEL,
    DEFAULT_TEXT_FALLBACK_PROVIDER, DEFAULT_TEXT_PRIMARY_EFFORT, DEFAULT_TEXT_PRIMARY_MODEL,
    DEFAULT_TEXT_PRIMARY_PROVIDER, Role,
};

/// 選べる provider。値は `config.yaml` へ保存する形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderChoice {
    pub value: &'static str,
    pub label: &'static str,
}

pub const PROVIDERS: [ProviderChoice; 8] = [
    ProviderChoice {
        value: "api:openai",
        label: "OpenAI API",
    },
    ProviderChoice {
        value: "api:gemini",
        label: "Gemini API",
    },
    ProviderChoice {
        value: "api:anthropic",
        label: "Anthropic API",
    },
    ProviderChoice {
        value: "api:xai",
        label: "xAI API",
    },
    ProviderChoice {
        value: "cli:codex",
        label: "Codex CLI",
    },
    ProviderChoice {
        value: "cli:antigravity",
        label: "Antigravity CLI",
    },
    ProviderChoice {
        value: "cli:claude",
        label: "Claude Code",
    },
    ProviderChoice {
        value: "cli:grok",
        label: "Grok Build",
    },
];

/// Grok 検索の方式。
pub const GROK_SEARCH_MODES: [&str; 3] = ["api", "build", "bot"];
pub const DEFAULT_GROK_SEARCH_MODE: &str = "api";

/// 保存値の `api` / `build` / `bot`（別名も受ける）を正規の方式へ。未知の値は `None`。
pub fn normalize_grok_search_mode(raw: &str) -> Option<&'static str> {
    match raw
        .trim()
        .to_ascii_lowercase()
        .replace(['_', ' '], "-")
        .as_str()
    {
        "api" | "xai" | "xai-api" | "grok-api" => Some("api"),
        "build" | "cli" | "grok-build" => Some("build"),
        "bot" | "grok-bot" | "chat" => Some("bot"),
        _ => None,
    }
}

const CODEX_EFFORTS: [&str; 5] = ["none", "low", "medium", "high", "xhigh"];
const CLAUDE_EFFORTS: [&str; 6] = ["auto", "low", "medium", "high", "xhigh", "max"];
const GEMINI3_EFFORTS: [&str; 4] = ["minimal", "low", "medium", "high"];
const GEMINI25_FLASH_BUDGETS: [&str; 5] = ["none", "dynamic", "1024", "8192", "24576"];
const GEMINI25_PRO_BUDGETS: [&str; 4] = ["dynamic", "1024", "8192", "32768"];
const GPT56_EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
const NO_EFFORT: [&str; 1] = ["none"];

fn is_gpt56_general(model: &str) -> bool {
    model == "gpt-5.6"
        || ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"]
            .iter()
            .any(|id| model == *id || model.starts_with(&format!("{id}-")))
}

/// OpenAI API のモデルごとの推論強度（現行の `openai-model-capabilities` と同じ規則）。
/// 能力を確認できない未知の ID は「指定なし」（`none`）だけを返し、`medium` 等を推測で足さない。
fn openai_efforts(model: &str) -> &'static [&'static str] {
    let model = model.trim().to_ascii_lowercase();
    if is_gpt56_general(&model) {
        return &GPT56_EFFORTS;
    }
    match model.as_str() {
        "gpt-6.1-sol" => &["low", "medium", "high", "xhigh", "max"],
        "gpt-5-pro" | "gpt-5.2-pro" => &["high"],
        "gpt-5.2" => &["none", "low", "medium", "high", "xhigh"],
        "gpt-5.1" => &["none", "low", "medium", "high"],
        "gpt-5" => &["minimal", "low", "medium", "high"],
        _ => &NO_EFFORT,
    }
}

fn gemini_efforts(model: &str) -> &'static [&'static str] {
    let model = model.trim().to_ascii_lowercase();
    if model == "gemini-4-neon" || model.starts_with("gemini-3") {
        &GEMINI3_EFFORTS
    } else if model.starts_with("gemini-2.5-pro") {
        &GEMINI25_PRO_BUDGETS
    } else if model.starts_with("gemini-2.5-flash") {
        &GEMINI25_FLASH_BUDGETS
    } else {
        &NO_EFFORT
    }
}

/// provider とモデルで選べる推論強度。API が能力を広告していない組み合わせは `none` だけ。
pub fn efforts_for(provider: &str, model: &str) -> Vec<&'static str> {
    let list: &[&str] = match provider.trim() {
        "api:openai" | "api" | "openai" => openai_efforts(model),
        "api:gemini" | "gemini" => gemini_efforts(model),
        "cli:codex" => &CODEX_EFFORTS,
        "cli:claude" => &CLAUDE_EFFORTS,
        _ => &NO_EFFORT,
    };
    list.to_vec()
}

fn default_effort(efforts: &[&'static str]) -> &'static str {
    ["medium", "dynamic", "auto"]
        .into_iter()
        .find(|name| efforts.contains(name))
        .or_else(|| efforts.first().copied())
        .unwrap_or("none")
}

/// 選べない値は、モデルと provider を変えずに対応する値へ寄せる。
pub fn normalize_effort(efforts: &[&'static str], value: &str, fallback: &str) -> String {
    let value = value.trim();
    if let Some(found) = efforts.iter().find(|name| **name == value) {
        return (*found).to_string();
    }
    if let Some(found) = efforts.iter().find(|name| **name == fallback.trim()) {
        return (*found).to_string();
    }
    default_effort(efforts).to_string()
}

/// 保存値の provider を `api:<name>` / `cli:<name>` へ揃える。裸の `api`・`openai` はモデル名から
/// API provider を推定し、それ以外の裸の名前は CLI として扱う（現行の `textProviderValueFromConfig`）。
pub fn canonical_provider(raw: &str, model: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.starts_with("api:") || raw.starts_with("cli:") {
        return raw.to_string();
    }
    if raw == "api" {
        let model = model.to_ascii_lowercase();
        let name = if model.starts_with("gemini") {
            "gemini"
        } else if model.starts_with("claude") {
            "anthropic"
        } else if model.starts_with("grok") {
            "xai"
        } else {
            "openai"
        };
        return format!("api:{name}");
    }
    if matches!(raw, "openai" | "gemini" | "anthropic" | "xai") {
        return format!("api:{raw}");
    }
    format!("cli:{raw}")
}

fn split_provider(provider: &str) -> (&str, &str) {
    provider.split_once(':').unwrap_or(("api", provider))
}

fn is_cli(provider: &str) -> bool {
    split_provider(provider).0 == "cli"
}

fn is_known_provider(provider: &str) -> bool {
    PROVIDERS.iter().any(|choice| choice.value == provider)
}

/// モデル候補（API が一覧を返せない時の目安。固定リストを正本にはしない）。
pub fn model_suggestions(provider: &str) -> &'static [&'static str] {
    match provider {
        "api:openai" => &["gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra"],
        "api:gemini" => &["gemini-4-neon"],
        "cli:codex" => &[
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-luna",
            "gpt-5.5",
            "gpt-5.4",
        ],
        "cli:antigravity" => &[
            "default",
            "Gemini 3.5 Flash (High)",
            "Gemini 3.5 Flash (Medium)",
            "Gemini 3.1 Pro (High)",
            "Claude Sonnet 4.6 (Thinking)",
        ],
        "cli:claude" => &[
            "default",
            "best",
            "sonnet",
            "opus",
            "haiku",
            "sonnet[1m]",
            "opus[1m]",
            "opusplan",
        ],
        "cli:grok" => &["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"],
        _ => &[],
    }
}

/// 候補 1 つ分（provider・model・effort）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Slot {
    pub provider: String,
    pub model: String,
    pub effort: String,
}

impl Slot {
    fn from_candidate(candidate: &Candidate) -> Self {
        let model = candidate.model.clone().unwrap_or_default();
        Self {
            provider: canonical_provider(candidate.provider.as_deref().unwrap_or(""), &model),
            model,
            effort: candidate.effort.clone().unwrap_or_default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.provider.is_empty() && self.model.is_empty()
    }

    /// 現在の provider・model で選べる effort。
    pub fn efforts(&self) -> Vec<&'static str> {
        efforts_for(&self.provider, &self.model)
    }

    /// effort を、選べる値へ寄せる（provider・model は変えない）。
    pub fn normalized_effort(&self, fallback: &str) -> String {
        normalize_effort(&self.efforts(), &self.effort, fallback)
    }
}

/// 主候補か予備候補か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Primary,
    Fallback,
}

/// 1 つの role の編集内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleDraft {
    pub role: Role,
    pub primary: Slot,
    pub fallback: Slot,
    pub fallback_enabled: bool,
    /// `oshinagaki_post` の予備を画像 role から継承している間は `true`。予備を触ると外れる。
    pub fallback_inherited: bool,
}

pub const ROLES: [Role; 4] = [
    Role::Text,
    Role::SiteStructure,
    Role::Vision,
    Role::OshinagakiPost,
];

pub fn role_label(role: Role) -> &'static str {
    match role {
        Role::Text => "テキスト解析",
        Role::SiteStructure => "サイト構造解析",
        Role::Vision => "画像解析",
        Role::OshinagakiPost => "おしながき投稿判定",
    }
}

/// 未設定の role を新しく選ぶ時の既定の組（現行 GUI の既定値）。
fn defaults_for(role: Role) -> (Slot, Slot) {
    let slot = |provider: &str, model: &str, effort: &str| Slot {
        provider: provider.into(),
        model: model.into(),
        effort: effort.into(),
    };
    match role {
        Role::Text => (
            slot(
                &canonical_provider(DEFAULT_TEXT_PRIMARY_PROVIDER, DEFAULT_TEXT_PRIMARY_MODEL),
                DEFAULT_TEXT_PRIMARY_MODEL,
                DEFAULT_TEXT_PRIMARY_EFFORT,
            ),
            slot(
                DEFAULT_TEXT_FALLBACK_PROVIDER,
                DEFAULT_TEXT_FALLBACK_MODEL,
                DEFAULT_TEXT_FALLBACK_EFFORT,
            ),
        ),
        Role::Vision => (
            slot(
                DEFAULT_IMAGE_PRIMARY_PROVIDER,
                DEFAULT_IMAGE_PRIMARY_MODEL,
                DEFAULT_IMAGE_PRIMARY_EFFORT,
            ),
            slot(
                DEFAULT_IMAGE_FALLBACK_PROVIDER,
                DEFAULT_IMAGE_FALLBACK_MODEL,
                DEFAULT_IMAGE_FALLBACK_EFFORT,
            ),
        ),
        Role::SiteStructure => (
            slot(
                DEFAULT_IMAGE_PRIMARY_PROVIDER,
                DEFAULT_TEXT_PRIMARY_MODEL,
                DEFAULT_TEXT_PRIMARY_EFFORT,
            ),
            slot(
                DEFAULT_TEXT_FALLBACK_PROVIDER,
                DEFAULT_TEXT_FALLBACK_MODEL,
                DEFAULT_TEXT_FALLBACK_EFFORT,
            ),
        ),
        Role::OshinagakiPost => (
            slot(
                DEFAULT_IMAGE_PRIMARY_PROVIDER,
                DEFAULT_IMAGE_PRIMARY_MODEL,
                DEFAULT_IMAGE_PRIMARY_EFFORT,
            ),
            slot(
                DEFAULT_IMAGE_FALLBACK_PROVIDER,
                DEFAULT_IMAGE_FALLBACK_MODEL,
                DEFAULT_IMAGE_FALLBACK_EFFORT,
            ),
        ),
    }
}

impl RoleDraft {
    /// 保存済みの設定から編集内容を作る。ブロック role が未設定なら空（既定値は注入しない）。
    pub fn load(config: &Value, role: Role) -> Self {
        let empty = Value::Object(Map::new());
        let source = if config.is_object() { config } else { &empty };
        let Some(view) = ConfigView::new(source) else {
            return Self::blank(role);
        };
        let selection = view.role(role);
        Self {
            role,
            primary: Slot::from_candidate(&selection.primary),
            fallback: Slot::from_candidate(&selection.fallback),
            fallback_enabled: selection.fallback_enabled,
            fallback_inherited: selection.fallback_inherited,
        }
    }

    fn blank(role: Role) -> Self {
        Self {
            role,
            primary: Slot::default(),
            fallback: Slot::default(),
            fallback_enabled: true,
            fallback_inherited: false,
        }
    }

    pub fn slot(&self, which: Which) -> &Slot {
        match which {
            Which::Primary => &self.primary,
            Which::Fallback => &self.fallback,
        }
    }

    fn slot_mut(&mut self, which: Which) -> &mut Slot {
        match which {
            Which::Primary => &mut self.primary,
            Which::Fallback => &mut self.fallback,
        }
    }

    /// provider を選ぶ。モデルは変えず、effort だけを新しい provider が対応する値へ寄せる。
    /// 予備を選ぶと、画像 role からの継承は外れ、予備は有効になる。
    pub fn choose_provider(&mut self, which: Which, provider: &str) {
        if which == Which::Fallback {
            self.fallback_inherited = false;
            self.fallback_enabled = true;
        }
        let slot = self.slot_mut(which);
        slot.provider = provider.to_string();
        slot.effort = slot.normalized_effort(&slot.effort.clone());
    }

    /// effort を選ぶ。選べない値は、現在の provider・model が対応する値へ寄せる。
    pub fn choose_effort(&mut self, which: Which, effort: &str) {
        if which == Which::Fallback {
            self.fallback_inherited = false;
        }
        let slot = self.slot_mut(which);
        slot.effort = normalize_effort(&slot.efforts(), effort, &slot.effort.clone());
    }

    /// 入力欄のモデルを反映する。effort は新しいモデルが対応する値へ寄せる。
    pub fn set_model(&mut self, which: Which, model: &str) {
        let changed = self.slot(which).model.trim() != model.trim();
        if changed && which == Which::Fallback {
            self.fallback_inherited = false;
        }
        let slot = self.slot_mut(which);
        slot.model = model.trim().to_string();
        slot.effort = slot.normalized_effort(&slot.effort.clone());
    }

    pub fn set_fallback_enabled(&mut self, enabled: bool) {
        self.fallback_enabled = enabled;
    }

    /// 未設定の role に、現行 GUI の既定の主・予備を入れる（保存するまでは設定を変えない）。
    pub fn fill_defaults(&mut self) {
        let (primary, fallback) = defaults_for(self.role);
        if self.primary.is_empty() {
            self.primary = primary;
        }
        if self.fallback.is_empty() {
            self.fallback = fallback;
            self.fallback_inherited = false;
        }
    }

    /// 保存前の検査。メッセージは画面へそのまま出す。
    pub fn validate(&self) -> Result<(), String> {
        let label = role_label(self.role);
        if !is_known_provider(&self.primary.provider) {
            return Err(format!("{label}: 主候補のプロバイダーを選んでください"));
        }
        if self.primary.model.trim().is_empty() {
            return Err(format!("{label}: 主候補のモデルを入力してください"));
        }
        if self.fallback_enabled && !self.fallback_inherited && !self.fallback.is_empty() {
            if !is_known_provider(&self.fallback.provider) {
                return Err(format!("{label}: 予備候補のプロバイダーを選んでください"));
            }
            if self.fallback.model.trim().is_empty() {
                return Err(format!("{label}: 予備候補のモデルを入力してください"));
            }
        }
        Ok(())
    }

    fn primary_effort(&self) -> String {
        self.primary.normalized_effort(match self.role {
            Role::Text | Role::Vision => DEFAULT_TEXT_PRIMARY_EFFORT,
            _ => DEFAULT_IMAGE_PRIMARY_EFFORT,
        })
    }

    fn fallback_effort(&self) -> String {
        self.fallback.normalized_effort("medium")
    }

    /// `config.yaml` の値へ書く。未知のキーと他 role のキーは残す。
    pub fn apply(&self, config: &mut Map<String, Value>) -> Result<(), String> {
        self.validate()?;
        match self.role {
            Role::Text => self.apply_text(config),
            Role::Vision => self.apply_vision(config),
            Role::SiteStructure => self.apply_block(config, "site_parsing"),
            Role::OshinagakiPost => self.apply_block(config, "oshinagaki_post"),
        }
        Ok(())
    }

    fn fallback_used(&self) -> bool {
        self.fallback_enabled && !self.fallback.is_empty()
    }

    fn apply_text(&self, config: &mut Map<String, Value>) {
        let primary = &self.primary;
        let primary_effort = self.primary_effort();
        let fallback_effort = self.fallback_effort();
        config.insert("text_llm_provider".into(), primary.provider.clone().into());

        // `models` と効果量の写像は API 候補（主・予備）だけを持つ。CLI 候補は専用の写像へ。
        let mut models: Vec<String> = Vec::new();
        let mut api_efforts = Map::new();
        if !is_cli(&primary.provider) {
            models.push(primary.model.trim().to_string());
            api_efforts.insert(
                primary.model.trim().to_string(),
                primary_effort.clone().into(),
            );
        }
        if self.fallback_used() && !is_cli(&self.fallback.provider) {
            let model = self.fallback.model.trim().to_string();
            if !models.contains(&model) {
                models.push(model.clone());
            }
            api_efforts
                .entry(model)
                .or_insert_with(|| fallback_effort.clone().into());
        }
        config.insert(
            "models".into(),
            Value::Array(models.into_iter().map(Value::from).collect()),
        );
        config.insert("api_reasoning_effort".into(), primary_effort.clone().into());
        config.insert(
            "api_reasoning_effort_map".into(),
            Value::Object(api_efforts),
        );

        let mut cli_models = Map::new();
        let mut cli_efforts = Map::new();
        if is_cli(&primary.provider) {
            let name = split_provider(&primary.provider).1.to_string();
            if primary.model.trim() != "default" {
                cli_models.insert(name.clone(), primary.model.trim().into());
            }
            cli_efforts.insert(name, primary_effort.into());
        }
        config.insert("text_llm_cli_models".into(), Value::Object(cli_models));
        config.insert("text_llm_cli_efforts".into(), Value::Object(cli_efforts));

        config.insert(
            "text_fallback_llm_provider".into(),
            self.fallback.provider.clone().into(),
        );
        config.insert(
            "text_fallback_llm_model".into(),
            self.fallback.model.trim().into(),
        );
        config.insert("text_fallback_llm_effort".into(), fallback_effort.into());
        config.insert(
            "text_fallback_llm_enabled".into(),
            self.fallback_enabled.into(),
        );
    }

    fn apply_vision(&self, config: &mut Map<String, Value>) {
        let primary = &self.primary;
        let primary_effort = self.primary_effort();
        let fallback_effort = self.fallback_effort();
        config.insert("image_llm_provider".into(), primary.provider.clone().into());
        config.insert("image_llm_model".into(), primary.model.trim().into());
        config.insert("image_llm_effort".into(), primary_effort.clone().into());
        config.insert(
            "image_fallback_llm_provider".into(),
            self.fallback.provider.clone().into(),
        );
        config.insert(
            "image_fallback_llm_model".into(),
            self.fallback.model.trim().into(),
        );
        config.insert(
            "image_fallback_llm_effort".into(),
            fallback_effort.clone().into(),
        );
        config.insert(
            "image_fallback_llm_enabled".into(),
            self.fallback_enabled.into(),
        );
        let mut api_efforts = Map::new();
        if !is_cli(&primary.provider) {
            api_efforts.insert(primary.model.trim().to_string(), primary_effort.into());
        }
        if self.fallback_used() && !is_cli(&self.fallback.provider) {
            api_efforts
                .entry(self.fallback.model.trim().to_string())
                .or_insert_with(|| fallback_effort.into());
        }
        config.insert(
            "image_api_reasoning_effort_map".into(),
            Value::Object(api_efforts),
        );
    }

    /// `site_parsing` / `oshinagaki_post` のブロック。ブロック内の未知キーは残す。
    fn apply_block(&self, config: &mut Map<String, Value>, key: &str) {
        let mut block = match config.get(key) {
            Some(Value::Object(existing)) => existing.clone(),
            _ => Map::new(),
        };
        let primary_effort = self.primary_effort();
        let fallback_effort = self.fallback_effort();
        block.insert("provider".into(), self.primary.provider.clone().into());
        block.insert("model".into(), self.primary.model.trim().into());
        block.insert("effort".into(), primary_effort.clone().into());
        // 旧形式の model / effort キーが残っていても、新形式の値が優先される。
        if key == "site_parsing" && !block.contains_key("cli_timeout") {
            block.insert("cli_timeout".into(), 900.into());
        }
        let (cli_model, cli_effort) = if is_cli(&self.primary.provider) {
            let name = split_provider(&self.primary.provider).1.to_string();
            let mut models = Map::new();
            if self.primary.model.trim() != "default" {
                models.insert(name.clone(), self.primary.model.trim().into());
            }
            let mut efforts = Map::new();
            efforts.insert(name, primary_effort.into());
            (models, efforts)
        } else {
            (Map::new(), Map::new())
        };
        block.insert("cli_model_map".into(), Value::Object(cli_model));
        block.insert("cli_effort_map".into(), Value::Object(cli_effort));

        if self.fallback_inherited {
            // 画像 role の予備を継承している間は、予備のキーを書かない。無効にした時だけ明示する。
            if !self.fallback_enabled {
                block.insert("fallback_enabled".into(), false.into());
            } else if block.contains_key("fallback_enabled") {
                block.insert("fallback_enabled".into(), true.into());
            }
        } else if self.fallback.provider.is_empty() {
            for name in [
                "fallback_provider",
                "fallback_model",
                "fallback_effort",
                "fallback_enabled",
            ] {
                block.shift_remove(name);
            }
            if !self.fallback_enabled {
                block.insert("fallback_enabled".into(), false.into());
            }
        } else {
            block.insert("fallback_enabled".into(), self.fallback_enabled.into());
            block.insert(
                "fallback_provider".into(),
                self.fallback.provider.clone().into(),
            );
            block.insert("fallback_model".into(), self.fallback.model.trim().into());
            block.insert("fallback_effort".into(), fallback_effort.into());
        }
        config.insert(key.to_string(), Value::Object(block));
    }
}

/// 保存済みの `grok_search_mode`。未設定・未知の値は既定の `api`。
pub fn saved_grok_mode(config: &Value) -> &'static str {
    config
        .get("grok_search_mode")
        .and_then(Value::as_str)
        .and_then(normalize_grok_search_mode)
        .unwrap_or(DEFAULT_GROK_SEARCH_MODE)
}

/// Grok 検索の有効・方式を書く。他のキーは触らない。
pub fn apply_grok_search(
    config: &mut Map<String, Value>,
    enabled: bool,
    mode: &str,
) -> Result<(), String> {
    let mode = normalize_grok_search_mode(mode)
        .ok_or_else(|| "Grok検索の方式は api / build / bot から選んでください".to_string())?;
    config.insert("use_grok_search".into(), enabled.into());
    config.insert("grok_search_mode".into(), mode.into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn load(config: &Value, role: Role) -> RoleDraft {
        RoleDraft::load(config, role)
    }

    fn reread(map: Map<String, Value>, role: Role) -> RoleDraft {
        load(&Value::Object(map), role)
    }

    #[test]
    fn provider_effort_rules_match_the_legacy_ui() {
        assert_eq!(efforts_for("api:openai", "gpt-5.6-luna"), GPT56_EFFORTS);
        assert_eq!(
            efforts_for("api:openai", "gpt-6.1-sol"),
            ["low", "medium", "high", "xhigh", "max"]
        );
        // 能力を確認できない未知の ID は「指定なし」だけ。medium を推測で足さない。
        assert_eq!(efforts_for("api:openai", "gpt-future"), ["none"]);
        assert_eq!(efforts_for("api:gemini", "gemini-4-neon"), GEMINI3_EFFORTS);
        assert_eq!(
            efforts_for("api:gemini", "gemini-2.5-pro"),
            GEMINI25_PRO_BUDGETS
        );
        assert_eq!(efforts_for("api:xai", "grok-4.7"), ["none"]);
        assert_eq!(efforts_for("cli:codex", "gpt-5.5"), CODEX_EFFORTS);
        assert_eq!(efforts_for("cli:claude", "opus"), CLAUDE_EFFORTS);
        assert_eq!(efforts_for("cli:grok", "grok-4.7"), ["none"]);
    }

    #[test]
    fn unsupported_effort_is_normalized_without_changing_model_or_provider() {
        let efforts = efforts_for("cli:grok", "grok-4.7");
        assert_eq!(normalize_effort(&efforts, "medium", "medium"), "none");
        let efforts = efforts_for("api:openai", "gpt-5.6-luna");
        assert_eq!(normalize_effort(&efforts, "max", "medium"), "max");
        assert_eq!(normalize_effort(&efforts, "bogus", "high"), "high");
        assert_eq!(normalize_effort(&efforts, "bogus", "bogus"), "medium");
    }

    #[test]
    fn canonical_provider_infers_api_vendor_from_the_model() {
        assert_eq!(canonical_provider("api", "gemini-4-neon"), "api:gemini");
        assert_eq!(canonical_provider("api", "gpt-5.6-luna"), "api:openai");
        assert_eq!(canonical_provider("openai", ""), "api:openai");
        assert_eq!(canonical_provider("codex", ""), "cli:codex");
        assert_eq!(canonical_provider("cli:grok", ""), "cli:grok");
        assert_eq!(canonical_provider("", "x"), "");
    }

    #[test]
    fn text_role_round_trips_for_an_api_primary_and_cli_fallback() {
        let mut draft = load(&json!({}), Role::Text);
        draft.primary = Slot {
            provider: "api:openai".into(),
            model: "gpt-6.1-sol".into(),
            effort: "high".into(),
        };
        draft.fallback = Slot {
            provider: "cli:codex".into(),
            model: "gpt-5.5".into(),
            effort: "low".into(),
        };
        let mut config = Map::new();
        draft.apply(&mut config).unwrap();
        assert_eq!(config["models"], json!(["gpt-6.1-sol"]));
        assert_eq!(
            config["api_reasoning_effort_map"],
            json!({"gpt-6.1-sol": "high"})
        );
        assert_eq!(config["text_llm_cli_models"], json!({}));
        let again = reread(config, Role::Text);
        assert_eq!(again.primary, draft.primary);
        assert_eq!(again.fallback, draft.fallback);
        assert!(again.fallback_enabled);
    }

    #[test]
    fn text_role_with_a_cli_primary_uses_the_cli_maps_and_reads_back() {
        let mut draft = load(&json!({}), Role::Text);
        draft.primary = Slot {
            provider: "cli:codex".into(),
            model: "gpt-5.5".into(),
            effort: "xhigh".into(),
        };
        draft.fallback = Slot {
            provider: "api:openai".into(),
            model: "gpt-5.6-luna".into(),
            effort: "max".into(),
        };
        let mut config = Map::new();
        draft.apply(&mut config).unwrap();
        assert_eq!(config["text_llm_provider"], "cli:codex");
        assert_eq!(config["text_llm_cli_models"], json!({"codex": "gpt-5.5"}));
        assert_eq!(config["text_llm_cli_efforts"], json!({"codex": "xhigh"}));
        assert_eq!(config["models"], json!(["gpt-5.6-luna"]));
        let again = reread(config, Role::Text);
        assert_eq!(again.primary, draft.primary);
        assert_eq!(again.fallback, draft.fallback);
    }

    #[test]
    fn vision_role_round_trips_and_disabled_fallback_is_kept_off() {
        let mut draft = load(&json!({}), Role::Vision);
        assert_eq!(draft.primary.provider, "api:openai");
        draft.primary.model = "gpt-5.6-sol".into();
        draft.primary.effort = "high".into();
        draft.fallback_enabled = false;
        let mut config = Map::new();
        draft.apply(&mut config).unwrap();
        assert_eq!(config["image_llm_model"], "gpt-5.6-sol");
        assert_eq!(config["image_fallback_llm_enabled"], false);
        assert_eq!(
            config["image_api_reasoning_effort_map"],
            json!({"gpt-5.6-sol": "high"})
        );
        let again = reread(config, Role::Vision);
        assert!(!again.fallback_enabled);
        assert_eq!(again.primary.effort, "high");
    }

    #[test]
    fn block_roles_start_empty_and_write_only_their_own_block() {
        let existing = json!({
            "site_parsing": {"prefer_cli": "false", "cli_timeout": 600},
            "oshinagaki_post": {"future_key": 1},
            "unrelated": {"keep": true}
        });
        let site = load(&existing, Role::SiteStructure);
        assert!(
            site.primary.is_empty(),
            "未設定の role へ既定値を注入しない"
        );
        assert!(site.validate().is_err());

        let mut site = site;
        site.fill_defaults();
        site.primary.model = "gpt-6.1-sol".into();
        let mut config = existing.as_object().unwrap().clone();
        site.apply(&mut config).unwrap();
        let block = config["site_parsing"].as_object().unwrap();
        assert_eq!(block["prefer_cli"], "false", "ブロック内の未知キーは残る");
        assert_eq!(block["cli_timeout"], 600, "既存の timeout は上書きしない");
        assert_eq!(block["model"], "gpt-6.1-sol");
        assert_eq!(config["oshinagaki_post"], json!({"future_key": 1}));
        assert_eq!(config["unrelated"], json!({"keep": true}));
        let again = reread(config, Role::SiteStructure);
        assert_eq!(again.primary.model, "gpt-6.1-sol");
        assert_eq!(again.fallback.provider, "cli:codex");
    }

    #[test]
    fn legacy_site_parsing_model_keys_are_read_and_kept() {
        let existing = json!({"site_parsing": {"api_model": "old-model", "codex_model": "c"}});
        let draft = load(&existing, Role::SiteStructure);
        assert_eq!(draft.primary.model, "old-model");
        assert_eq!(draft.primary.provider, "", "旧値から provider を推測しない");
        let mut draft = draft;
        draft.primary.provider = "api:openai".into();
        let mut config = existing.as_object().unwrap().clone();
        draft.apply(&mut config).unwrap();
        let block = config["site_parsing"].as_object().unwrap();
        assert_eq!(block["api_model"], "old-model");
        assert_eq!(block["codex_model"], "c");
        assert_eq!(block["model"], "old-model");
    }

    #[test]
    fn post_role_keeps_inheriting_the_image_fallback_until_touched() {
        let existing = json!({
            "image_fallback_llm_provider": "cli:grok", "image_fallback_llm_model": "grok-4.7",
            "image_fallback_llm_effort": "none",
            "oshinagaki_post": {"provider": "api:openai", "model": "gpt-5.6-luna", "effort": "max"}
        });
        let mut draft = load(&existing, Role::OshinagakiPost);
        assert!(draft.fallback_inherited);
        assert_eq!(draft.fallback.provider, "cli:grok");
        draft.primary.effort = "high".into();
        let mut config = existing.as_object().unwrap().clone();
        draft.apply(&mut config).unwrap();
        let block = config["oshinagaki_post"].as_object().unwrap();
        assert!(!block.contains_key("fallback_provider"));
        assert_eq!(block["effort"], "high");
        assert!(reread(config.clone(), Role::OshinagakiPost).fallback_inherited);

        // 予備を選び直すと継承は外れ、明示の値になる。
        draft.fallback = Slot {
            provider: "cli:codex".into(),
            model: "gpt-5.5".into(),
            effort: "medium".into(),
        };
        draft.fallback_inherited = false;
        draft.apply(&mut config).unwrap();
        let again = reread(config, Role::OshinagakiPost);
        assert!(!again.fallback_inherited);
        assert_eq!(again.fallback.provider, "cli:codex");
    }

    #[test]
    fn choosing_provider_model_and_effort_keeps_the_selection_consistent() {
        let mut draft = load(&json!({}), Role::Vision);
        // 主候補を Grok Build に変えると、対応しない effort は none へ寄る。モデルは変わらない。
        draft.choose_provider(Which::Primary, "cli:grok");
        assert_eq!(draft.primary.model, "gpt-5.6-luna");
        assert_eq!(draft.primary.effort, "none");
        // モデルを変えると、そのモデルが対応する effort に寄る。
        draft.choose_provider(Which::Primary, "api:openai");
        draft.set_model(Which::Primary, " gpt-6.1-sol ");
        assert_eq!(draft.primary.model, "gpt-6.1-sol");
        draft.choose_effort(Which::Primary, "max");
        assert_eq!(draft.primary.effort, "max");
        // 選べない effort は、現在の選択のまま（medium を勝手に注入しない）。
        draft.set_model(Which::Primary, "gpt-future");
        assert_eq!(draft.primary.effort, "none");
        draft.choose_effort(Which::Primary, "xhigh");
        assert_eq!(draft.primary.effort, "none");
        // 予備を選ぶと有効になる。
        draft.set_fallback_enabled(false);
        draft.choose_provider(Which::Fallback, "cli:codex");
        assert!(draft.fallback_enabled);
        assert_eq!(draft.fallback.effort, "medium");
    }

    #[test]
    fn touching_the_inherited_fallback_makes_it_explicit() {
        let existing = json!({
            "image_fallback_llm_provider": "cli:grok", "image_fallback_llm_model": "grok-4.7",
            "oshinagaki_post": {"provider": "api:openai", "model": "gpt-5.6-luna", "effort": "max"}
        });
        let mut draft = load(&existing, Role::OshinagakiPost);
        assert!(draft.fallback_inherited);
        // 同じモデルを入れ直しても、継承は外れない。
        draft.set_model(Which::Fallback, "grok-4.7");
        assert!(draft.fallback_inherited);
        draft.set_model(Which::Fallback, "grok-4.6");
        assert!(!draft.fallback_inherited);
    }

    #[test]
    fn validation_rejects_missing_provider_model_and_unknown_provider() {
        let mut draft = load(&json!({}), Role::Text);
        assert!(draft.validate().is_ok());
        draft.primary.model = " ".into();
        assert!(draft.validate().unwrap_err().contains("モデル"));
        draft.primary.model = "m".into();
        draft.primary.provider = "api:nothing".into();
        assert!(draft.validate().unwrap_err().contains("プロバイダー"));
        let mut config = Map::new();
        assert!(draft.apply(&mut config).is_err());
        assert!(config.is_empty(), "不正な入力では何も書かない");
    }

    #[test]
    fn unsupported_saved_effort_is_normalized_on_write() {
        let mut draft = load(&json!({}), Role::Vision);
        draft.fallback = Slot {
            provider: "cli:grok".into(),
            model: "grok-4.7".into(),
            effort: "medium".into(),
        };
        let mut config = Map::new();
        draft.apply(&mut config).unwrap();
        assert_eq!(config["image_fallback_llm_effort"], "none");
        assert_eq!(config["image_fallback_llm_provider"], "cli:grok");
        assert_eq!(config["image_fallback_llm_model"], "grok-4.7");
    }

    #[test]
    fn grok_mode_is_validated_and_aliases_are_read() {
        assert_eq!(normalize_grok_search_mode("Grok_Build"), Some("build"));
        assert_eq!(normalize_grok_search_mode("chat"), Some("bot"));
        assert_eq!(normalize_grok_search_mode("zzz"), None);
        assert_eq!(
            saved_grok_mode(&json!({"grok_search_mode": "cli"})),
            "build"
        );
        assert_eq!(saved_grok_mode(&json!({"grok_search_mode": "zzz"})), "api");
        assert_eq!(saved_grok_mode(&json!({})), "api");
        let mut config = Map::new();
        config.insert("other".into(), 1.into());
        assert!(apply_grok_search(&mut config, true, "nope").is_err());
        apply_grok_search(&mut config, true, "bot").unwrap();
        assert_eq!(config["grok_search_mode"], "bot");
        assert_eq!(config["use_grok_search"], true);
        assert_eq!(config["other"], 1);
    }
}
