//! `config.yaml`（クロール設定）の型付きの読み取りビュー。
//!
//! ファイル自体は `eap-store` が未知キー・順序ごと保持して読み書きする。ここは画面と
//! ジョブ投入が使う既知のキーを、現行の Python／GUI と同じ既定値・同じ解決規則で読む。
//! 解析（LLM 呼び出し）の実行時の解決は Python 側が正本で、ここでは書き換えない。
//! 規則は `docs/provider-roles.md`。

use serde_json::{Map, Value};

// 現行 `src/utils/llm_attempts.py` の既定値。
pub const DEFAULT_TEXT_PRIMARY_PROVIDER: &str = "api";
pub const DEFAULT_TEXT_PRIMARY_MODEL: &str = "gpt-5.6-luna";
pub const DEFAULT_TEXT_PRIMARY_EFFORT: &str = "max";
pub const DEFAULT_TEXT_FALLBACK_PROVIDER: &str = "cli:codex";
pub const DEFAULT_TEXT_FALLBACK_MODEL: &str = "gpt-5.5";
pub const DEFAULT_TEXT_FALLBACK_EFFORT: &str = "medium";
pub const DEFAULT_IMAGE_PRIMARY_PROVIDER: &str = "api:openai";
pub const DEFAULT_IMAGE_PRIMARY_MODEL: &str = "gpt-5.6-luna";
pub const DEFAULT_IMAGE_PRIMARY_EFFORT: &str = "max";
pub const DEFAULT_IMAGE_FALLBACK_PROVIDER: &str = "cli:grok";
pub const DEFAULT_IMAGE_FALLBACK_MODEL: &str = "grok-4.7";
pub const DEFAULT_IMAGE_FALLBACK_EFFORT: &str = "medium";

/// 設定の role。`docs/provider-roles.md` の 4 つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// イベント情報・通常の HTML 抽出。
    Text,
    /// 初見サイトの構造解析、学習済みサイトの再解析。
    SiteStructure,
    /// おしながき画像などの画像解析。
    Vision,
    /// X 投稿 1 件の本文と全添付画像を投稿単位で解析。
    OshinagakiPost,
}

/// 1 つの候補（経路・provider・モデル・推論強度）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Candidate {
    /// `api:openai`、`cli:codex` など。旧設定の裸の `api` も読む。
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Candidate {
    /// `api` / `cli`。`:` が無い旧表記は `api`（現行の `image_provider_kind` と同じ）。
    pub fn kind(&self) -> &str {
        match self.provider.as_deref() {
            Some(provider) => provider.split_once(':').map_or("api", |(kind, _)| kind),
            None => "api",
        }
    }

    fn same_route(&self, other: &Candidate) -> bool {
        self.provider == other.provider && self.model == other.model
    }
}

/// role の候補順。保存された順序がそのまま実行順。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleSelection {
    pub primary: Candidate,
    pub fallback: Candidate,
    /// 明示的な `false` は予備なし。
    pub fallback_enabled: bool,
    /// `oshinagaki_post` の予備を画像 role から継承したか。
    pub fallback_inherited: bool,
}

impl RoleSelection {
    /// 実行順の候補。主と予備が同じ経路・モデルなら重複だけ除く。
    pub fn candidates(&self) -> Vec<&Candidate> {
        let mut list = vec![&self.primary];
        if self.fallback_enabled && !self.primary.same_route(&self.fallback) {
            list.push(&self.fallback);
        }
        list
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EventSource {
    pub url: String,
    pub name: String,
    pub map_urls: Vec<String>,
    pub catalog_additional_prompt: String,
}

/// 解析済みの YAML（JSON 値へ変換済み）への読み取りビュー。
#[derive(Debug, Clone, Copy)]
pub struct ConfigView<'a> {
    map: &'a Map<String, Value>,
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 主候補の provider が CLI ならその名前。`cli:codex` → `codex`、`api` / `api:*` は `None`、
/// コロンの無い `api` 以外の裸の名前は CLI（現行 `split_primary_provider`）。
fn primary_cli_name(provider: &str) -> Option<&str> {
    let value = provider.trim();
    if let Some(name) = value.strip_prefix("cli:") {
        return Some(name).filter(|name| !name.is_empty());
    }
    if value.is_empty() || value == "api" || value.starts_with("api:") {
        return None;
    }
    Some(value)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => vec![text.trim().to_string()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

impl<'a> ConfigView<'a> {
    pub fn new(value: &'a Value) -> Option<Self> {
        value.as_object().map(|map| Self { map })
    }

    pub fn get(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key)
    }

    /// `urls`（複数）を優先し、無ければ `url`。
    pub fn urls(&self) -> Vec<String> {
        let mut urls = string_list(self.get("urls"));
        if urls.is_empty() {
            urls = string_list(self.get("url"));
        }
        urls
    }

    /// `map_urls` に `map_url` を足した一覧（重複は除く）。
    pub fn map_urls(&self) -> Vec<String> {
        let mut urls = string_list(self.get("map_urls"));
        for url in string_list(self.get("map_url")) {
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        urls
    }

    pub fn event_sources(&self) -> Vec<EventSource> {
        self.get("event_sources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .map(|source| EventSource {
                url: non_empty(source.get("url")).unwrap_or_default(),
                name: non_empty(source.get("name")).unwrap_or_default(),
                map_urls: string_list(source.get("map_urls")),
                catalog_additional_prompt: source
                    .get("catalog_additional_prompt")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect()
    }

    pub fn output_dir(&self) -> Option<String> {
        non_empty(self.get("output_dir"))
    }

    pub fn models(&self) -> Vec<String> {
        match self.get("models") {
            // 旧設定のカンマ区切り文字列も受け付ける。
            Some(Value::String(text)) => text
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
            other => string_list(other),
        }
    }

    /// 真偽値の設定。未指定は `default`。文字列の `true`/`false`/`1`/`0` 等も読む。
    pub fn flag(&self, key: &str, default: bool) -> bool {
        match self.get(key) {
            Some(Value::Bool(flag)) => *flag,
            Some(Value::Number(number)) => number.as_f64().is_some_and(|float| float != 0.0),
            Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" | "enabled" => true,
                "0" | "false" | "no" | "off" | "disabled" => false,
                _ => default,
            },
            _ => default,
        }
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Value::as_i64)
    }

    pub fn grok_search_mode(&self) -> String {
        non_empty(self.get("grok_search_mode")).unwrap_or_else(|| "api".to_string())
    }

    /// role の候補順を、保存値と既定値から解決する。
    pub fn role(&self, role: Role) -> RoleSelection {
        match role {
            Role::Text => self.text_role(),
            Role::Vision => self.flat_role(
                ("image_llm_provider", DEFAULT_IMAGE_PRIMARY_PROVIDER),
                Some("image_llm_model"),
                ("image_llm_effort", DEFAULT_IMAGE_PRIMARY_EFFORT),
                "image_api_reasoning_effort_map",
                (
                    "image_fallback_llm_provider",
                    DEFAULT_IMAGE_FALLBACK_PROVIDER,
                    "image_fallback_llm_model",
                    DEFAULT_IMAGE_FALLBACK_MODEL,
                    "image_fallback_llm_effort",
                    DEFAULT_IMAGE_FALLBACK_EFFORT,
                    "image_fallback_llm_enabled",
                ),
                DEFAULT_IMAGE_PRIMARY_MODEL,
            ),
            Role::SiteStructure => self.block_role("site_parsing", None),
            Role::OshinagakiPost => {
                let inherited = self.role(Role::Vision);
                self.block_role("oshinagaki_post", Some(inherited))
            }
        }
    }

    /// テキスト role。主候補が CLI なら、現行 `build_text_llm_attempts` と同じく
    /// `text_llm_cli_models` / `text_llm_cli_efforts` を `models` / 推論強度より優先する。
    fn text_role(&self) -> RoleSelection {
        let mut selection = self.flat_role(
            ("text_llm_provider", DEFAULT_TEXT_PRIMARY_PROVIDER),
            None,
            ("api_reasoning_effort", DEFAULT_TEXT_PRIMARY_EFFORT),
            "api_reasoning_effort_map",
            (
                "text_fallback_llm_provider",
                DEFAULT_TEXT_FALLBACK_PROVIDER,
                "text_fallback_llm_model",
                DEFAULT_TEXT_FALLBACK_MODEL,
                "text_fallback_llm_effort",
                DEFAULT_TEXT_FALLBACK_EFFORT,
                "text_fallback_llm_enabled",
            ),
            DEFAULT_TEXT_PRIMARY_MODEL,
        );
        let cli_name = selection
            .primary
            .provider
            .as_deref()
            .and_then(primary_cli_name)
            .map(str::to_string);
        if let Some(name) = cli_name {
            let lookup = |key: &str| {
                self.get(key)
                    .and_then(Value::as_object)
                    .and_then(|map| non_empty(map.get(&name)))
            };
            if let Some(model) = lookup("text_llm_cli_models") {
                selection.primary.model = Some(model);
            }
            if let Some(effort) = lookup("text_llm_cli_efforts") {
                selection.primary.effort = Some(effort);
            }
        }
        selection
    }

    fn flat_role(
        &self,
        provider: (&str, &str),
        model_key: Option<&str>,
        effort: (&str, &str),
        effort_map_key: &str,
        fallback: (&str, &str, &str, &str, &str, &str, &str),
        default_model: &str,
    ) -> RoleSelection {
        let model = match model_key {
            Some(key) => non_empty(self.get(key)),
            None => self.models().into_iter().next(),
        }
        .unwrap_or_else(|| default_model.to_string());
        let mapped_effort = self
            .get(effort_map_key)
            .and_then(Value::as_object)
            .and_then(|map| non_empty(map.get(&model)));
        let effort_value = mapped_effort
            .or_else(|| non_empty(self.get(effort.0)))
            .unwrap_or_else(|| effort.1.to_string());
        let (
            fb_provider,
            fb_provider_default,
            fb_model,
            fb_model_default,
            fb_effort,
            fb_effort_default,
            fb_enabled,
        ) = fallback;
        RoleSelection {
            primary: Candidate {
                provider: Some(
                    non_empty(self.get(provider.0)).unwrap_or_else(|| provider.1.to_string()),
                ),
                model: Some(model),
                effort: Some(effort_value),
            },
            fallback: Candidate {
                provider: Some(
                    non_empty(self.get(fb_provider))
                        .unwrap_or_else(|| fb_provider_default.to_string()),
                ),
                model: Some(
                    non_empty(self.get(fb_model)).unwrap_or_else(|| fb_model_default.to_string()),
                ),
                effort: Some(
                    non_empty(self.get(fb_effort)).unwrap_or_else(|| fb_effort_default.to_string()),
                ),
            },
            fallback_enabled: self.flag(fb_enabled, true),
            fallback_inherited: false,
        }
    }

    /// `site_parsing` / `oshinagaki_post` のブロック。保存値が無い項目を既定値で埋めない
    /// （選ばれていない provider・モデルへ暗黙に置き換えない）。
    fn block_role(&self, key: &str, inherit_fallback: Option<RoleSelection>) -> RoleSelection {
        let block = self.get(key).and_then(Value::as_object);
        let read = |name: &str| block.and_then(|map| non_empty(map.get(name)));
        let primary = Candidate {
            provider: read("provider"),
            // 旧形式の `api_model` / `codex_model` も読む（新しい既定値には使わない）。
            model: read("model").or_else(|| read("api_model")),
            effort: read("effort").or_else(|| read("api_reasoning_effort")),
        };
        let own_fallback = Candidate {
            provider: read("fallback_provider"),
            model: read("fallback_model"),
            effort: read("fallback_effort"),
        };
        let explicit_enabled = block.and_then(|map| map.get("fallback_enabled"));
        let has_own_fallback = own_fallback != Candidate::default();
        let (fallback, enabled, inherited) = match (has_own_fallback, inherit_fallback) {
            (false, Some(inherited)) => (inherited.fallback, inherited.fallback_enabled, true),
            _ => (own_fallback, true, false),
        };
        RoleSelection {
            primary,
            fallback,
            fallback_enabled: match explicit_enabled {
                Some(Value::Bool(flag)) => *flag,
                _ => enabled,
            },
            fallback_inherited: inherited,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view(value: &Value) -> ConfigView<'_> {
        ConfigView::new(value).unwrap()
    }

    #[test]
    fn urls_prefer_list_and_map_urls_merge_without_duplicates() {
        let config = json!({"url": "https://a", "urls": ["https://b", " https://c "],
            "map_urls": ["https://m1"], "map_url": "https://m1"});
        assert_eq!(view(&config).urls(), ["https://b", "https://c"]);
        assert_eq!(view(&config).map_urls(), ["https://m1"]);
        let single = json!({"url": "https://a", "map_url": "https://m2"});
        assert_eq!(view(&single).urls(), ["https://a"]);
        assert_eq!(view(&single).map_urls(), ["https://m2"]);
    }

    #[test]
    fn text_role_resolves_saved_values_then_defaults() {
        let saved = json!({
            "models": ["gpt-6.1-sol"], "text_llm_provider": "api:openai",
            "api_reasoning_effort": "low", "api_reasoning_effort_map": {"gpt-6.1-sol": "high"},
            "text_fallback_llm_provider": "cli:codex", "text_fallback_llm_model": "gpt-5.6-luna",
            "text_fallback_llm_effort": "medium"
        });
        let role = view(&saved).role(Role::Text);
        assert_eq!(role.primary.model.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(role.primary.effort.as_deref(), Some("high"));
        assert_eq!(role.candidates().len(), 2);

        let empty = json!({});
        let defaults = view(&empty).role(Role::Text);
        assert_eq!(defaults.primary.provider.as_deref(), Some("api"));
        assert_eq!(
            defaults.primary.model.as_deref(),
            Some(DEFAULT_TEXT_PRIMARY_MODEL)
        );
        assert_eq!(defaults.primary.effort.as_deref(), Some("max"));
        assert_eq!(defaults.fallback.provider.as_deref(), Some("cli:codex"));
    }

    #[test]
    fn text_role_with_a_cli_primary_prefers_the_cli_maps() {
        let saved = json!({
            "models": ["gpt-5.6-luna"], "text_llm_provider": "cli:codex",
            "api_reasoning_effort": "max",
            "text_llm_cli_models": {"codex": "gpt-5.5"}, "text_llm_cli_efforts": {"codex": "high"}
        });
        let role = view(&saved).role(Role::Text);
        assert_eq!(role.primary.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(role.primary.effort.as_deref(), Some("high"));
        // 写像が無ければ `models` / 推論強度を使う（現行の `build_text_llm_attempts` と同じ）。
        let no_map = json!({"models": ["m"], "text_llm_provider": "cli:codex", "api_reasoning_effort": "low"});
        let role = view(&no_map).role(Role::Text);
        assert_eq!(role.primary.model.as_deref(), Some("m"));
        assert_eq!(role.primary.effort.as_deref(), Some("low"));
        // API の主候補は CLI の写像を見ない。
        let api = json!({"models": ["m"], "text_llm_provider": "api:openai",
            "text_llm_cli_models": {"openai": "x"}});
        assert_eq!(
            view(&api).role(Role::Text).primary.model.as_deref(),
            Some("m")
        );
        // コロンの無い裸の名前（`api` 以外）は CLI として扱う。
        assert_eq!(primary_cli_name("codex"), Some("codex"));
        assert_eq!(primary_cli_name("api"), None);
        assert_eq!(primary_cli_name("api:openai"), None);
        assert_eq!(primary_cli_name("cli:"), None);
    }

    #[test]
    fn explicit_false_disables_fallback_and_same_route_is_deduplicated() {
        let disabled = json!({"image_fallback_llm_enabled": false});
        assert_eq!(view(&disabled).role(Role::Vision).candidates().len(), 1);
        let same = json!({"text_llm_provider": "cli:codex", "models": ["m"],
            "text_fallback_llm_provider": "cli:codex", "text_fallback_llm_model": "m"});
        assert_eq!(view(&same).role(Role::Text).candidates().len(), 1);
        // 同じ provider の別モデルは残す。
        let other_model = json!({"text_llm_provider": "cli:codex", "models": ["m"],
            "text_fallback_llm_provider": "cli:codex", "text_fallback_llm_model": "n"});
        assert_eq!(view(&other_model).role(Role::Text).candidates().len(), 2);
    }

    #[test]
    fn block_roles_do_not_invent_defaults_and_post_role_inherits_image_fallback() {
        let config = json!({
            "image_fallback_llm_provider": "cli:grok", "image_fallback_llm_model": "grok-4.7",
            "site_parsing": {"provider": "api:openai", "model": "gpt-6.1-sol", "effort": "high"},
            "oshinagaki_post": {"provider": "api:openai", "model": "gpt-6.1-sol", "effort": "high"}
        });
        let site = view(&config).role(Role::SiteStructure);
        assert_eq!(site.primary.model.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(site.fallback, Candidate::default());
        let post = view(&config).role(Role::OshinagakiPost);
        assert!(post.fallback_inherited);
        assert_eq!(post.fallback.provider.as_deref(), Some("cli:grok"));

        let own = json!({"oshinagaki_post": {"provider": "api:openai", "model": "m",
            "fallback_provider": "cli:codex", "fallback_model": "n", "fallback_enabled": false}});
        let post = view(&own).role(Role::OshinagakiPost);
        assert!(!post.fallback_inherited);
        assert!(!post.fallback_enabled);
        assert_eq!(post.candidates().len(), 1);
        // ブロックが無い role は選択なし（既定値を注入しない）。
        let none = view(&json!({})).role(Role::SiteStructure);
        assert_eq!(none.primary, Candidate::default());
    }

    #[test]
    fn flags_accept_python_style_strings() {
        let config = json!({"a": "yes", "b": "off", "c": 1, "d": "maybe"});
        assert!(view(&config).flag("a", false));
        assert!(!view(&config).flag("b", true));
        assert!(view(&config).flag("c", false));
        assert!(view(&config).flag("d", true));
        assert!(view(&config).flag("missing", true));
    }

    #[test]
    fn event_sources_are_read_leniently() {
        let config = json!({"event_sources": [
            {"url": "https://a", "name": "ソース1", "map_urls": ["https://m"], "catalog_additional_prompt": "p"}, 3
        ]});
        let sources = view(&config).event_sources();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "ソース1");
        assert_eq!(sources[0].map_urls, ["https://m"]);
    }
}
