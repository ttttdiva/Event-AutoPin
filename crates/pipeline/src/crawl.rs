//! 収集・解析（巡回）ジョブの入力契約。
//!
//! GPUI の入力欄から作る送信内容を、Python 側の正本と同じ形・同じ検証規則にそろえる。
//! 正本は `src/commands/desktop_bridge.py` と `src/utils/crawl_execution.py`
//! （`validate_crawl` は `require_event_date=True`、`run_main_pipeline` は
//! `url`/`urls` または `reprocess: true` と `output_dir` が必須、`extract_twitter_catalogs` は
//! `event_file` と `event_date` が必須）。ここで先に検査するのは画面で理由を出すためで、
//! 通常の GUI 入力は実行時にも `validate_crawl` で検証する。旧形式・明示 Cookie などは
//! Python の検証に委ねる。検証で外部サービスへは何も送らない。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use chrono::{Duration, NaiveDate, NaiveTime, Utc};
use eap_core::config::{ConfigView, EventSource};
use serde_json::{Map, Value, json};

use crate::queue::Kind;

/// X 検索期間の日数の上限（`crawl_execution.normalize_crawl_days` と同じ）。
pub const MAX_DAYS: u32 = 3650;
pub const DEFAULT_DAYS_BEFORE: u32 = 30;
pub const DEFAULT_DAYS_AFTER: u32 = 7;
pub const GROK_MODES: [&str; 3] = ["api", "build", "bot"];

/// 設定ファイル `config.yaml` から、そのまま実行設定へ引き継ぐ解析系のキー。
/// モデル・provider・推論強度・予備経路・OCR など、画面の入力欄にはない値。
/// 認証情報（API キー・Cookie の中身）は含めない。
const CONFIG_PASSTHROUGH_KEYS: [&str; 33] = [
    "text_llm_provider",
    "text_llm_cli_models",
    "text_llm_cli_efforts",
    "text_llm_cli_timeout",
    "api_reasoning_effort",
    "api_reasoning_effort_map",
    "text_fallback_llm_provider",
    "text_fallback_llm_model",
    "text_fallback_llm_effort",
    "text_fallback_llm_enabled",
    "image_llm_provider",
    "image_llm_model",
    "image_llm_effort",
    "image_fallback_llm_provider",
    "image_fallback_llm_model",
    "image_fallback_llm_effort",
    "image_fallback_llm_enabled",
    "image_api_reasoning_effort_map",
    "tweet_llm_cli_providers",
    "tweet_llm_cli_models",
    "tweet_llm_cli_efforts",
    "tweet_llm_cli_timeout",
    "site_parsing",
    "oshinagaki_post",
    "catalog_additional_prompt",
    "grok_bot_chat",
    "grok_bot_root",
    "grok_bot_python",
    "grok_bot_owner_id",
    "grok_bot_chat_id",
    "grok_bot_timeout",
    "ocr_config",
    "pagination",
];

/// 保存済みの設定（role・候補順・推論強度・Grok Bot など）を、ブリッジの送信内容へ入れる。
/// 実行系のジョブは、モデル設定を `config.yaml` からではなく送信内容から読む。
fn insert_model_settings(payload: &mut Map<String, Value>, config: Option<&Value>) {
    let Some(view) = config.and_then(ConfigView::new) else {
        return;
    };
    for key in CONFIG_PASSTHROUGH_KEYS {
        if let Some(value) = view.get(key).filter(|value| !value.is_null()) {
            payload.insert(key.into(), value.clone());
        }
    }
    // bridge の `model` はカンマ区切りの文字列（配列を渡すと二重に包まれる）。
    let models = view.models();
    if !models.is_empty() {
        payload.insert("model".into(), Value::String(models.join(",")));
    }
}

/// 再処理ジョブの対象（イベントとサークル）。
#[derive(Debug, Clone)]
pub struct ReprocessTarget<'a> {
    pub project_root: &'a Path,
    /// `event.json`（`project_root` からの相対、または絶対）。
    pub event_json: &'a str,
    pub output_dir: &'a str,
    pub circle_index: usize,
    /// `name` / `penname` / `space` / `hall`。ブリッジは一覧の並びが変わっていないかを確かめる。
    pub circle_identity: Value,
    pub event_date: &'a str,
}

/// 再処理ジョブ（`reprocess_circle_from_post` / `reprocess_circle_from_image`）の共通の送信内容。
/// ブリッジは再処理でも、モデル設定を送信内容からしか読まない。保存済みの設定を渡さないと、
/// 選んだ role・モデル・推論強度ではなく既定値で解析してしまう。
pub fn reprocess_payload(
    config: Option<&Value>,
    target: &ReprocessTarget<'_>,
) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert(
        "project_root".into(),
        Value::String(normalize_path(target.project_root)),
    );
    payload.insert("event_json".into(), Value::String(target.event_json.into()));
    payload.insert("output_dir".into(), Value::String(target.output_dir.into()));
    payload.insert("circle_index".into(), json!(target.circle_index));
    payload.insert("circle_identity".into(), target.circle_identity.clone());
    insert_model_settings(&mut payload, config);
    if !target.event_date.trim().is_empty() {
        payload.insert(
            "event_date".into(),
            Value::String(target.event_date.trim().into()),
        );
    }
    payload
}

/// サイト解析のプレビュー（`parse_site_preview`）の送信内容。HTML 取得と抽出だけを行い、画像は保存しない。
/// 外部サイトと設定済みの AI へ送るため、画面の明示操作 1 回につき 1 件だけ予約する。
pub fn site_preview_payload(
    project_root: &Path,
    url: &str,
    event_name: &str,
    config: Option<&Value>,
) -> Result<Value> {
    let url = url.trim();
    if !is_http_url(url) {
        bail!("解析する URL は http:// または https:// で始まる 1 件を入力してください");
    }
    let mut payload = Map::new();
    payload.insert(
        "project_root".into(),
        Value::String(normalize_path(project_root)),
    );
    payload.insert("url".into(), Value::String(url.into()));
    if !event_name.trim().is_empty() {
        payload.insert("event_name".into(), Value::String(event_name.trim().into()));
    }
    insert_model_settings(&mut payload, config);
    Ok(Value::Object(payload))
}

/// 修正指示つきの再解析（`reparse_with_feedback`）の送信内容。直前のプレビューの HTML と結果を使う。
pub fn reparse_payload(
    project_root: &Path,
    html_context: &str,
    feedback: &str,
    previous_result: &Value,
    config: Option<&Value>,
) -> Result<Value> {
    let feedback = feedback.trim();
    if feedback.is_empty() {
        bail!("修正指示を入力してください");
    }
    if feedback.chars().count() > 4000 {
        bail!("修正指示は 4000 文字以内にしてください");
    }
    if html_context.trim().is_empty() {
        bail!("再解析の元になる HTML がありません。先にサイト解析のプレビューを実行してください");
    }
    let mut payload = Map::new();
    payload.insert(
        "project_root".into(),
        Value::String(normalize_path(project_root)),
    );
    payload.insert("html_context".into(), Value::String(html_context.into()));
    payload.insert("feedback".into(), Value::String(feedback.into()));
    payload.insert("previous_result".into(), previous_result.clone());
    insert_model_settings(&mut payload, config);
    Ok(Value::Object(payload))
}

/// 自動ピン配置（`auto_place_map_pins`）の送信内容。`ocr_config` は設定画面の OCR 設定。
pub fn auto_place_payload(
    project_root: &Path,
    event_json: &str,
    map_number: i64,
    config: Option<&Value>,
    ocr_config: &Value,
) -> Value {
    let mut payload = Map::new();
    payload.insert(
        "project_root".into(),
        Value::String(normalize_path(project_root)),
    );
    payload.insert("event_json".into(), Value::String(event_json.into()));
    payload.insert("map_number".into(), json!(map_number.max(1)));
    insert_model_settings(&mut payload, config);
    payload.insert("ocr_config".into(), ocr_config.clone());
    Value::Object(payload)
}

/// Unlimited OCR 環境の診断（`unlimited_ocr_doctor`）の送信内容。
pub fn ocr_doctor_payload(project_root: &Path, ocr_config: &Value) -> Value {
    json!({
        "project_root": normalize_path(project_root),
        "ocr_config": ocr_config,
    })
}

/// 巡回・解析の収集オプション（現行 bridge が受け付けるもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrawlOptions {
    pub collect_catalogs: bool,
    pub enable_twitter_catalog: bool,
    pub use_grok_search: bool,
    pub grok_search_mode: String,
    pub backup: bool,
    pub reprocess: bool,
    pub regenerate_coordinates: bool,
    pub skip_circle_images: bool,
    pub verbose: bool,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self {
            collect_catalogs: true,
            enable_twitter_catalog: true,
            // 外部の有料 API へ意図せず送らないよう、明示されるまで無効にする。
            use_grok_search: false,
            grok_search_mode: "api".into(),
            backup: false,
            reprocess: false,
            regenerate_coordinates: false,
            skip_circle_images: false,
            verbose: true,
        }
    }
}

impl CrawlOptions {
    /// 既定値 → `config.yaml` の値 → イベントに保存された `crawl_settings` の順に重ねる。
    pub fn resolve(config: Option<&Value>, event_settings: Option<&Value>) -> Self {
        let mut options = Self::default();
        for layer in [config, event_settings].into_iter().flatten() {
            let Some(view) = ConfigView::new(layer) else {
                continue;
            };
            options.collect_catalogs = view.flag("collect_catalogs", options.collect_catalogs);
            options.enable_twitter_catalog =
                view.flag("enable_twitter_catalog", options.enable_twitter_catalog);
            options.use_grok_search = view.flag("use_grok_search", options.use_grok_search);
            options.backup = view.flag("backup", options.backup);
            options.regenerate_coordinates =
                view.flag("regenerate_coordinates", options.regenerate_coordinates);
            options.skip_circle_images =
                view.flag("skip_circle_images", options.skip_circle_images);
            options.verbose = view.flag("verbose", options.verbose);
            let mode = view.grok_search_mode();
            if GROK_MODES.contains(&mode.as_str()) {
                options.grok_search_mode = mode;
            }
        }
        // 再処理は一回ごとの明示操作で、保存済みの設定から自動では有効にしない。
        options.reprocess = false;
        options
    }

    /// `api` → `build` → `bot` → `api` と切り替える。
    pub fn cycle_grok_mode(&mut self) {
        let next = GROK_MODES
            .iter()
            .position(|mode| *mode == self.grok_search_mode)
            .map_or(0, |index| (index + 1) % GROK_MODES.len());
        self.grok_search_mode = GROK_MODES[next].to_string();
    }
}

/// 画面の入力欄と収集オプションをまとめた、送信前の入力。文字列は入力欄の生の値。
#[derive(Debug, Clone)]
pub struct CrawlForm {
    pub project_root: PathBuf,
    /// 書き込み先のイベントフォルダ。`<project_root>/events/` の下に限る。
    pub output_dir: String,
    pub event_name: String,
    /// `YYYY-MM-DD`。再処理では空でもよい。
    pub event_date: String,
    /// 巡回対象 URL。空白・改行・カンマ区切りで複数。
    pub urls: String,
    pub days_before: String,
    pub days_after: String,
    pub options: CrawlOptions,
    /// URL ごとの map URL・追加プロンプト。無い URL は URL だけの source にする。
    pub known_sources: Vec<EventSource>,
}

/// 入力の検査結果。`errors` が空でなければ投入できない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrawlCheck {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl CrawlCheck {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.is_ok() {
            if self.warnings.is_empty() {
                "実行可能".into()
            } else {
                format!("実行可能（{}）", self.warnings.join(" / "))
            }
        } else {
            self.errors.join(" / ")
        }
    }
}

/// 空白・改行・カンマ区切りの文字列から、`http(s)` の URL だけを重複なく取り出す。
/// 不正な語は返さず、`invalid` に入れる（Python 側は不正な語を黙って落とすため、画面で先に止める）。
pub fn parse_urls(raw: &str) -> (Vec<String>, Vec<String>) {
    let mut valid: Vec<String> = Vec::new();
    let mut invalid: Vec<String> = Vec::new();
    for token in raw.split(|c: char| c.is_whitespace() || c == ',') {
        let token = token.trim().trim_end_matches([']', ')', '}', ';']);
        if token.is_empty() {
            continue;
        }
        if is_http_url(token) {
            if !valid.iter().any(|existing| existing == token) {
                valid.push(token.to_string());
            }
        } else if !invalid.iter().any(|existing| existing == token) {
            invalid.push(token.to_string());
        }
    }
    (valid, invalid)
}

fn is_http_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty() && !text.chars().any(char::is_whitespace)
    })
}

/// 実在する `YYYY-MM-DD` だけを受け付ける（`crawl_execution._event_date` と同じ）。
pub fn parse_event_date(text: &str) -> Option<NaiveDate> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit());
    if shaped {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
    } else {
        None
    }
}

/// 0 以上 [`MAX_DAYS`] 以下の整数。空欄は既定値。
fn parse_days(text: &str, default: u32) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() {
        return Some(default);
    }
    let digits = text.strip_prefix('+').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|days| *days <= MAX_DAYS)
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `child` が `parent` の下にある（`parent` 自身は含まない）か。実体のパスで比べる。
fn contains_dir(parent: &Path, child: &Path) -> bool {
    match (parent.canonicalize(), child.canonicalize()) {
        (Ok(parent), Ok(child)) => child != parent && child.starts_with(&parent),
        _ => false,
    }
}

impl CrawlForm {
    fn events_dir(&self) -> PathBuf {
        self.project_root.join("events")
    }

    /// 入力された URL（重複なし・不正な語を除く）。
    pub fn urls(&self) -> Vec<String> {
        parse_urls(&self.urls).0
    }

    fn output_path(&self) -> PathBuf {
        PathBuf::from(self.output_dir.trim())
    }

    /// 実行前の入力検査。外部へは接続しない。出力先の確認のためだけにファイルシステムを見る。
    pub fn check(&self) -> CrawlCheck {
        let options = &self.options;
        let mut check = CrawlCheck::default();

        let (urls, invalid) = parse_urls(&self.urls);
        for token in &invalid {
            check.errors.push(format!(
                "巡回対象URLが不正です（http(s)のURLのみ）: {token}"
            ));
        }
        if !options.reprocess && urls.is_empty() && invalid.is_empty() {
            check
                .errors
                .push("巡回対象URLを1件以上指定してください".into());
        }
        if options.reprocess && !urls.is_empty() {
            check
                .warnings
                .push("再処理ではURLを使わず、選択イベントの保存済みデータを対象にします".into());
        }

        let date_text = self.event_date.trim();
        let event_date = parse_event_date(date_text);
        if !date_text.is_empty() && event_date.is_none() {
            check
                .errors
                .push("開催日はYYYY-MM-DD形式の実在日で指定してください".into());
        } else if date_text.is_empty() && !options.reprocess {
            check
                .errors
                .push("開催日をYYYY-MM-DD形式で指定してください".into());
        }

        let before = parse_days(&self.days_before, DEFAULT_DAYS_BEFORE);
        let after = parse_days(&self.days_after, DEFAULT_DAYS_AFTER);
        if before.is_none() {
            check.errors.push(format!(
                "開催日前の日数は0以上{MAX_DAYS}以下の整数で指定してください"
            ));
        }
        if after.is_none() {
            check.errors.push(format!(
                "開催日後の日数は0以上{MAX_DAYS}以下の整数で指定してください"
            ));
        }

        if options.reprocess && !options.collect_catalogs && !options.regenerate_coordinates {
            check
                .errors
                .push("再処理で実行する収集・座標処理がありません".into());
        }
        if !GROK_MODES.contains(&options.grok_search_mode.as_str()) {
            check
                .errors
                .push("Grok検索方式はapi/build/botのいずれかで指定してください".into());
        }

        self.check_output_dir(&mut check);

        if !options.enable_twitter_catalog && options.use_grok_search {
            check
                .warnings
                .push("X収集が無効のため、Grok検索は今回使用されません".into());
        }
        if options.collect_catalogs
            && options.enable_twitter_catalog
            && let (Some(date), Some(before)) = (event_date, before)
            && search_window_is_future(date, before)
        {
            check
                .warnings
                .push("X検索期間がまだ始まっていないため、期間指定の取得は行われません".into());
        }
        check
    }

    fn check_output_dir(&self, check: &mut CrawlCheck) {
        let text = self.output_dir.trim();
        if text.is_empty() {
            check
                .errors
                .push("出力先（イベントフォルダ）を指定してください".into());
            return;
        }
        let path = self.output_path();
        if !path.is_dir() {
            check
                .errors
                .push(format!("出力先のフォルダがありません: {text}"));
            return;
        }
        if !contains_dir(&self.events_dir(), &path) {
            check.errors.push(format!(
                "出力先は events フォルダの中のイベントフォルダを指定してください: {text}"
            ));
            return;
        }
        if self.options.reprocess && !path.join("event.json").is_file() {
            check
                .errors
                .push("再処理には既存の event.json があるイベントフォルダが必要です".into());
        }
    }

    fn days(&self) -> (u32, u32) {
        (
            parse_days(&self.days_before, DEFAULT_DAYS_BEFORE).unwrap_or(DEFAULT_DAYS_BEFORE),
            parse_days(&self.days_after, DEFAULT_DAYS_AFTER).unwrap_or(DEFAULT_DAYS_AFTER),
        )
    }

    fn checked(&self) -> Result<()> {
        let check = self.check();
        if !check.is_ok() {
            bail!("{}", check.errors.join(" / "));
        }
        Ok(())
    }

    fn sources(&self, urls: &[String]) -> Vec<Value> {
        urls.iter()
            .enumerate()
            .map(|(index, url)| {
                let known = self
                    .known_sources
                    .iter()
                    .find(|source| source.url.trim_end_matches('/') == url.trim_end_matches('/'));
                let mut source = Map::new();
                let name = known
                    .map(|known| known.name.trim())
                    .filter(|name| !name.is_empty())
                    .map_or_else(|| format!("ソース{}", index + 1), str::to_string);
                source.insert("name".into(), Value::String(name));
                source.insert("url".into(), Value::String(url.clone()));
                if let Some(known) = known {
                    if !known.map_urls.is_empty() {
                        source.insert("map_urls".into(), json!(known.map_urls));
                    }
                    if !known.catalog_additional_prompt.trim().is_empty() {
                        source.insert(
                            "catalog_additional_prompt".into(),
                            Value::String(known.catalog_additional_prompt.clone()),
                        );
                    }
                }
                Value::Object(source)
            })
            .collect()
    }

    /// 巡回・解析（`run_main_pipeline`）の送信内容。
    /// 入力検査に通らなければ失敗する。`config` は `config.yaml` の解析結果。
    pub fn run_payload(&self, config: Option<&Value>) -> Result<Value> {
        self.checked()?;
        Ok(self.build_run_payload(config, true))
    }

    /// 設定検証（`validate_crawl`）の送信内容。実行と同じ入力から、出力先だけを除く。
    /// 出力先を含めないのは、検証が実行中の巡回の完了待ちにならないようにするため。
    pub fn validate_payload(&self, config: Option<&Value>) -> Result<Value> {
        self.checked()?;
        Ok(self.build_run_payload(config, false))
    }

    fn build_run_payload(&self, config: Option<&Value>, with_output_dir: bool) -> Value {
        let options = &self.options;
        let (before, after) = self.days();
        let urls = self.urls();
        let mut payload = Map::new();
        payload.insert(
            "project_root".into(),
            Value::String(normalize_path(&self.project_root)),
        );
        if with_output_dir {
            payload.insert(
                "output_dir".into(),
                Value::String(normalize_path(&self.output_path())),
            );
        }

        insert_model_settings(&mut payload, config);

        if !options.reprocess {
            let sources = self.sources(&urls);
            let map_urls: Vec<String> = self.known_sources.iter().fold(Vec::new(), |mut all, s| {
                if urls
                    .iter()
                    .any(|url| url.trim_end_matches('/') == s.url.trim_end_matches('/'))
                {
                    for map in &s.map_urls {
                        if !all.contains(map) {
                            all.push(map.clone());
                        }
                    }
                }
                all
            });
            if let Some(first) = urls.first() {
                payload.insert("url".into(), Value::String(first.clone()));
            }
            payload.insert("urls".into(), json!(urls));
            payload.insert("event_sources".into(), Value::Array(sources));
            if let Some(first) = map_urls.first() {
                payload.insert("map_url".into(), Value::String(first.clone()));
                payload.insert("map_urls".into(), json!(map_urls));
            }
        }

        let date = self.event_date.trim();
        if !date.is_empty() {
            payload.insert("event_date".into(), Value::String(date.to_string()));
        }
        let name = self.event_name.trim();
        if !name.is_empty() {
            payload.insert("event_name".into(), Value::String(name.to_string()));
        }
        for (key, value) in [
            ("collect_catalogs", options.collect_catalogs),
            ("enable_twitter_catalog", options.enable_twitter_catalog),
            ("use_grok_search", options.use_grok_search),
            ("backup", options.backup),
            ("reprocess", options.reprocess),
            ("regenerate_coordinates", options.regenerate_coordinates),
            ("skip_circle_images", options.skip_circle_images),
            ("verbose", options.verbose),
        ] {
            payload.insert(key.into(), Value::Bool(value));
        }
        payload.insert(
            "grok_search_mode".into(),
            Value::String(options.grok_search_mode.clone()),
        );
        payload.insert("days_before".into(), json!(before));
        payload.insert("days_after".into(), json!(after));
        Value::Object(payload)
    }

    /// X おしながき収集（`extract_twitter_catalogs`）の送信内容。
    /// `event_file`（`event.json`）と `event_date` が必須。結果の画像・一覧は
    /// イベントフォルダの `twitter_catalogs/` に出す。
    pub fn extract_payload(&self) -> Result<Value> {
        let mut check = CrawlCheck::default();
        let event_date = parse_event_date(&self.event_date);
        if event_date.is_none() {
            check
                .errors
                .push("開催日をYYYY-MM-DD形式の実在日で指定してください".into());
        }
        let before = parse_days(&self.days_before, DEFAULT_DAYS_BEFORE);
        let after = parse_days(&self.days_after, DEFAULT_DAYS_AFTER);
        if before.is_none() || after.is_none() {
            check.errors.push(format!(
                "開催日前後の日数は0以上{MAX_DAYS}以下の整数で指定してください"
            ));
        }
        self.check_output_dir(&mut check);
        let event_file = self.output_path().join("event.json");
        if check.is_ok() && !event_file.is_file() {
            check.errors.push("出力先に event.json がありません".into());
        }
        if !check.is_ok() {
            bail!("{}", check.errors.join(" / "));
        }
        let (before, after) = self.days();
        Ok(json!({
            "project_root": normalize_path(&self.project_root),
            "event_file": normalize_path(&event_file),
            "event_date": self.event_date.trim(),
            "output_dir": normalize_path(&self.output_path().join("twitter_catalogs")),
            "days_before": before,
            "days_after": after,
            "backup": self.options.backup,
        }))
    }
}

/// 検索期間（開催日の `days_before` 日前の UTC 0 時から）が、まだ始まっていないか。
pub fn search_window_is_future(event_date: NaiveDate, days_before: u32) -> bool {
    let from = event_date - Duration::days(i64::from(days_before));
    from.and_time(NaiveTime::MIN).and_utc() > Utc::now()
}

/// 保存済みのイベントのメタデータ（`event` オブジェクト）から、巡回対象 URL の候補を集める。
/// `event_sources[].url` → `event_urls` → `source_urls` → `event_url` → `url` の順。重複は除く。
pub fn event_source_urls(event: &Value) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let mut push = |url: &str| {
        let url = url.trim();
        if is_http_url(url) && !urls.iter().any(|existing| existing == url) {
            urls.push(url.to_string());
        }
    };
    if let Some(sources) = event.get("event_sources").and_then(Value::as_array) {
        for source in sources {
            if let Some(url) = source.get("url").and_then(Value::as_str) {
                push(url);
            }
        }
    }
    for key in ["event_urls", "source_urls"] {
        if let Some(list) = event.get(key).and_then(Value::as_array) {
            for url in list.iter().filter_map(Value::as_str) {
                push(url);
            }
        }
    }
    for key in ["event_url", "url"] {
        if let Some(text) = event.get(key).and_then(Value::as_str) {
            for token in text.split(|c: char| c.is_whitespace() || c == ',') {
                push(token);
            }
        }
    }
    urls
}

/// ジョブが成功したときの要約をログ行にする。結果本文（標準出力・設定の値）は載せない。
pub fn result_log_lines(kind: Kind, result: &Value) -> Vec<(&'static str, String)> {
    let mut lines: Vec<(&'static str, String)> = Vec::new();
    let strings = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    match kind {
        Kind::ValidateCrawl => {
            let stages = strings(result["plan"].get("effective_stages"));
            lines.push((
                "info",
                format!(
                    "入力検証OK: 実行段階 {}",
                    if stages.is_empty() {
                        "-".to_string()
                    } else {
                        stages.join(" → ")
                    }
                ),
            ));
            for warning in strings(result.get("warnings")) {
                lines.push(("warn", warning));
            }
        }
        Kind::RunMainPipeline => {
            if let Some(code) = result["returncode"].as_i64() {
                lines.push((
                    "info",
                    format!("巡回・解析が終了しました（終了コード {code}）"),
                ));
            }
            for warning in strings(result.get("validation_warnings")) {
                lines.push(("warn", warning));
            }
            if let Some(path) = result["backup"]["path"].as_str() {
                lines.push(("info", format!("実行前バックアップ: {path}")));
            }
        }
        Kind::ExtractTwitterCatalogs => {
            if let Some(code) = result["returncode"].as_i64() {
                lines.push((
                    "info",
                    format!("Xおしながき収集が終了しました（終了コード {code}）"),
                ));
            }
        }
        Kind::ParseSitePreview | Kind::ReparseWithFeedback => {
            let count = result["circle_count"]
                .as_u64()
                .or_else(|| result["circles"].as_array().map(|c| c.len() as u64))
                .unwrap_or(0);
            let adapter = result["adapter_type"].as_str().unwrap_or("再解析");
            lines.push((
                "info",
                format!("サイト解析プレビュー: {count} 件のサークルを抽出（{adapter}）。キューの画面で結果を確認できます"),
            ));
        }
        Kind::AutoPlaceMapPins => {
            let number = |key: &str| result[key].as_u64().unwrap_or(0);
            lines.push((
                "info",
                format!(
                    "自動ピン配置: {} 件を配置、{} 件は位置を特定できませんでした",
                    number("applied_count"),
                    number("unresolved_count")
                ),
            ));
            if number("skipped_changed_count") > 0 {
                lines.push((
                    "warn",
                    format!(
                        "解析中に編集された {} 件には書き込んでいません",
                        number("skipped_changed_count")
                    ),
                ));
            }
            for warning in strings(result.get("warnings")) {
                lines.push(("warn", warning));
            }
        }
        Kind::UnlimitedOcrDoctor => {
            let ready = result["ready"].as_bool() == Some(true);
            lines.push((
                if ready { "info" } else { "warn" },
                if ready {
                    "Unlimited OCR の環境は準備できています".to_string()
                } else {
                    "Unlimited OCR の環境に確認事項があります".to_string()
                },
            ));
            for issue in strings(result.get("issues")) {
                lines.push(("warn", issue));
            }
        }
        _ => {}
    }
    lines
}

/// Python ブリッジが失敗を返したときの、画面・ログ向けの短い理由。
/// 標準出力・標準エラーの本文や設定値は含めず、構造化された誤り情報だけを使う。
pub fn failure_reason(result: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(code) = result["error_code"].as_str().filter(|c| !c.is_empty()) {
        parts.push(code.to_string());
    }
    let errors: Vec<&str> = result["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !errors.is_empty() {
        parts.push(errors.join(" / "));
    } else if let Some(error) = result["error"].as_str().filter(|e| !e.is_empty()) {
        parts.push(error.to_string());
    }
    // 診断系（Unlimited OCR の環境確認）は、確認事項を `issues` で返す。
    let issues: Vec<&str> = result["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !issues.is_empty() {
        parts.push(issues.join(" / "));
    }
    if let Some(code) = result["returncode"].as_i64().filter(|code| *code != 0) {
        parts.push(format!("終了コード {code}"));
    }
    let reason: String = parts.join(": ");
    if reason.is_empty() {
        "Pythonジョブ失敗".to_string()
    } else {
        format!(
            "Pythonジョブ失敗: {}",
            reason.chars().take(300).collect::<String>()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// `<root>/events/ev1/event.json` を持つ作業場所。
    fn workspace() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let event = root.path().join("events").join("ev1");
        fs::create_dir_all(&event).unwrap();
        fs::write(event.join("event.json"), "{}").unwrap();
        (root, event)
    }

    fn form(root: &Path, event: &Path) -> CrawlForm {
        CrawlForm {
            project_root: root.to_path_buf(),
            output_dir: event.to_string_lossy().into_owned(),
            event_name: "テスト即売会".into(),
            event_date: "2024-05-01".into(),
            urls: "https://example.com/a".into(),
            days_before: "30".into(),
            days_after: "7".into(),
            options: CrawlOptions::default(),
            known_sources: Vec::new(),
        }
    }

    #[test]
    fn parse_urls_splits_on_space_comma_and_flags_invalid_words() {
        let (valid, invalid) = parse_urls(
            "https://example.com/a, https://example.com/b\nhttps://example.com/a ftp://x.test/y 文字列",
        );
        assert_eq!(valid, ["https://example.com/a", "https://example.com/b"]);
        assert_eq!(invalid, ["ftp://x.test/y", "文字列"]);
        assert_eq!(parse_urls("  ").0.len(), 0);
        assert_eq!(parse_urls("https://").1, ["https://"]);
    }

    #[test]
    fn event_date_must_be_a_real_zero_padded_date() {
        assert!(parse_event_date("2026-12-01").is_some());
        assert!(parse_event_date(" 2026-12-01 ").is_some());
        for bad in [
            "2026-02-30",
            "2026-2-3",
            "20261201",
            "2026/12/01",
            "",
            "２０２６-12-01",
        ] {
            assert!(parse_event_date(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn valid_form_passes_and_empty_days_use_defaults() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        assert_eq!(f.check(), CrawlCheck::default());
        f.days_before = String::new();
        f.days_after = " ".into();
        assert!(f.check().is_ok());
        assert_eq!(f.days(), (DEFAULT_DAYS_BEFORE, DEFAULT_DAYS_AFTER));
    }

    #[test]
    fn check_reports_each_input_problem_with_a_reason() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        f.urls = "  ".into();
        f.event_date = "2026-13-01".into();
        f.days_before = "-1".into();
        f.days_after = "3651".into();
        let errors = f.check().errors.join("\n");
        for needle in [
            "URLを1件以上",
            "開催日はYYYY-MM-DD",
            "開催日前の日数",
            "開催日後の日数",
        ] {
            assert!(errors.contains(needle), "{needle} が無い: {errors}");
        }

        f.urls = "https://example.com/a ほげ".into();
        f.event_date = String::new();
        let errors = f.check().errors.join("\n");
        assert!(errors.contains("巡回対象URLが不正です"), "{errors}");
        assert!(errors.contains("開催日をYYYY-MM-DD形式で指定"), "{errors}");

        f.days_before = "30".into();
        f.days_after = "abc".into();
        assert!(
            f.check()
                .errors
                .iter()
                .any(|e| e.contains("開催日後の日数"))
        );
    }

    #[test]
    fn output_dir_must_be_an_event_folder_under_events() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        f.output_dir = String::new();
        assert!(f.check().errors[0].contains("出力先"));
        f.output_dir = root.path().join("nothing").to_string_lossy().into_owned();
        assert!(f.check().errors[0].contains("フォルダがありません"));
        // events 自体・events の外は書き込み先にしない。
        f.output_dir = root.path().join("events").to_string_lossy().into_owned();
        assert!(f.check().errors[0].contains("events フォルダの中"));
        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        f.output_dir = outside.to_string_lossy().into_owned();
        assert!(f.check().errors[0].contains("events フォルダの中"));
        assert!(f.run_payload(None).is_err());
        assert!(f.validate_payload(None).is_err());
        assert!(f.extract_payload().is_err());
    }

    #[test]
    fn reprocess_needs_no_urls_or_date_but_needs_event_json_and_a_stage() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        f.options.reprocess = true;
        f.urls = String::new();
        f.event_date = String::new();
        assert!(f.check().is_ok(), "{:?}", f.check());

        f.options.collect_catalogs = false;
        assert!(f.check().errors[0].contains("再処理で実行する収集・座標処理がありません"));
        f.options.regenerate_coordinates = true;
        assert!(f.check().is_ok());

        fs::remove_file(event.join("event.json")).unwrap();
        assert!(f.check().errors[0].contains("event.json"));

        // URL を指定したままなら、使われないことを注意で示す。
        fs::write(event.join("event.json"), "{}").unwrap();
        f.urls = "https://example.com/a".into();
        assert!(f.check().warnings[0].contains("URLを使わず"));
    }

    #[test]
    fn warnings_do_not_block_but_are_shown() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        assert!(f.check().warnings.is_empty(), "過去の開催日では注意なし");
        // 未来の開催日では X 検索期間がまだ始まっていない。
        f.event_date = "2099-05-01".into();
        assert!(f.check().is_ok());
        assert!(f.check().warnings.iter().any(|w| w.contains("X検索期間")));
        f.options.enable_twitter_catalog = false;
        f.options.use_grok_search = true;
        let check = f.check();
        assert!(check.is_ok());
        assert!(
            check
                .warnings
                .iter()
                .any(|w| w.contains("Grok検索は今回使用されません"))
        );
        assert!(check.summary().starts_with("実行可能（"));
    }

    #[test]
    fn run_payload_follows_the_bridge_contract() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        f.urls = "https://example.com/a https://example.com/b".into();
        f.known_sources = vec![EventSource {
            url: "https://example.com/a/".into(),
            name: "公式".into(),
            map_urls: vec!["https://example.com/map".into()],
            catalog_additional_prompt: "追加指示".into(),
        }];
        f.options.backup = true;
        let config = json!({
            "models": ["gpt-test", "gpt-sub"],
            "text_llm_provider": "api:openai",
            "api_reasoning_effort": "high",
            "image_llm_model": "vision-test",
            "ocr_config": {"mode": "auto"},
            "output_dir": concat!("//?/D:", "/fixture/events/other"),
            "url": "https://stale.example.com",
            "openai_api_key": "must-not-pass",
        });
        let payload = f.run_payload(Some(&config)).unwrap();

        // 必須項目（`_build_main_config` / `normalize_crawl_payload`）
        assert_eq!(
            payload["urls"],
            json!(["https://example.com/a", "https://example.com/b"])
        );
        assert_eq!(payload["url"], "https://example.com/a");
        assert_eq!(payload["event_date"], "2024-05-01");
        assert_eq!(payload["event_name"], "テスト即売会");
        let output = payload["output_dir"].as_str().unwrap();
        assert!(
            !output.contains('\\') && output.ends_with("events/ev1"),
            "{output}"
        );
        assert_eq!(payload["project_root"], normalize_path(root.path()));
        // source ごとの設定（末尾スラッシュ差は同じ URL として照合）
        assert_eq!(payload["event_sources"][0]["name"], "公式");
        assert_eq!(
            payload["event_sources"][0]["map_urls"],
            json!(["https://example.com/map"])
        );
        assert_eq!(
            payload["event_sources"][0]["catalog_additional_prompt"],
            "追加指示"
        );
        assert_eq!(payload["event_sources"][1]["name"], "ソース2");
        assert!(payload["event_sources"][1].get("map_urls").is_none());
        assert_eq!(payload["map_url"], "https://example.com/map");
        // 収集オプション
        assert_eq!(payload["backup"], true);
        assert_eq!(payload["reprocess"], false);
        assert_eq!(payload["collect_catalogs"], true);
        assert_eq!(payload["use_grok_search"], false);
        assert_eq!(payload["grok_search_mode"], "api");
        assert_eq!(payload["days_before"], 30);
        assert_eq!(payload["days_after"], 7);
        // 設定ファイルのモデル系は引き継ぎ、`model` はカンマ区切りの文字列
        assert_eq!(payload["model"], "gpt-test,gpt-sub");
        assert_eq!(payload["text_llm_provider"], "api:openai");
        assert_eq!(payload["image_llm_model"], "vision-test");
        assert_eq!(payload["ocr_config"]["mode"], "auto");
        // 引き継がないもの
        for key in ["openai_api_key", "models"] {
            assert!(payload.get(key).is_none(), "{key} を送ってはいけない");
        }
        assert_ne!(payload["url"], "https://stale.example.com");
        assert_ne!(
            payload["output_dir"],
            concat!("//?/D:", "/fixture/events/other")
        );
        // 認証情報を含むキーがないこと（キューは含む payload を拒否する）。
        let job = crate::queue::Job {
            kind: Kind::RunMainPipeline,
            payload,
        };
        let queue = crate::queue::Queue::open(&root.path().join("q.sqlite")).unwrap();
        queue.enqueue(&job, 1).unwrap();
    }

    #[test]
    fn validate_payload_is_the_run_payload_without_the_output_dir() {
        let (root, event) = workspace();
        let f = form(root.path(), &event);
        let run = f.run_payload(None).unwrap();
        let mut validate = f.validate_payload(None).unwrap();
        assert!(validate.get("output_dir").is_none());
        validate["output_dir"] = run["output_dir"].clone();
        assert_eq!(validate, run);
    }

    #[test]
    fn reprocess_payload_omits_urls_and_sources_so_saved_ones_are_used() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        f.options.reprocess = true;
        f.event_date = String::new();
        let payload = f.run_payload(None).unwrap();
        for key in ["url", "urls", "event_sources", "map_urls", "event_date"] {
            assert!(payload.get(key).is_none(), "{key}");
        }
        assert_eq!(payload["reprocess"], true);
        assert!(
            payload["output_dir"]
                .as_str()
                .unwrap()
                .ends_with("events/ev1")
        );
    }

    #[test]
    fn extract_payload_has_event_file_and_event_date() {
        let (root, event) = workspace();
        let mut f = form(root.path(), &event);
        f.options.backup = true;
        let payload = f.extract_payload().unwrap();
        assert!(
            payload["event_file"]
                .as_str()
                .unwrap()
                .ends_with("events/ev1/event.json")
        );
        assert_eq!(payload["event_date"], "2024-05-01");
        assert!(
            payload["output_dir"]
                .as_str()
                .unwrap()
                .ends_with("events/ev1/twitter_catalogs")
        );
        assert_eq!(payload["days_before"], 30);
        assert_eq!(payload["days_after"], 7);
        assert_eq!(payload["backup"], true);

        f.event_date = String::new();
        let error = f.extract_payload().unwrap_err().to_string();
        assert!(error.contains("開催日"), "{error}");
        f.event_date = "2024-05-01".into();
        fs::remove_file(event.join("event.json")).unwrap();
        assert!(
            f.extract_payload()
                .unwrap_err()
                .to_string()
                .contains("event.json")
        );
    }

    #[test]
    fn options_resolve_from_defaults_config_and_event_settings_without_reprocess() {
        let defaults = CrawlOptions::resolve(None, None);
        assert_eq!(defaults, CrawlOptions::default());
        assert!(!defaults.use_grok_search, "有料 API は既定で無効");

        let config = json!({"use_grok_search": true, "grok_search_mode": "build", "backup": "true", "reprocess": true});
        let event =
            json!({"grok_search_mode": "invalid", "verbose": false, "skip_circle_images": 1});
        let options = CrawlOptions::resolve(Some(&config), Some(&event));
        assert!(options.use_grok_search && options.backup && options.skip_circle_images);
        assert!(!options.verbose);
        assert_eq!(
            options.grok_search_mode, "build",
            "不正な方式は無視して前の値を保つ"
        );
        assert!(!options.reprocess, "再処理は保存値から自動で有効にしない");
    }

    #[test]
    fn grok_mode_cycles_through_the_three_modes() {
        let mut options = CrawlOptions::default();
        let seen: Vec<String> = (0..4)
            .map(|_| {
                options.cycle_grok_mode();
                options.grok_search_mode.clone()
            })
            .collect();
        assert_eq!(seen, ["build", "bot", "api", "build"]);
    }

    #[test]
    fn event_source_urls_collects_saved_candidates_once() {
        let event = json!({
            "event_sources": [{"url": "https://example.com/a"}, {"url": ""}, {"name": "x"}],
            "event_urls": ["https://example.com/a", "https://example.com/b"],
            "source_urls": ["not a url"],
            "event_url": "https://example.com/b https://example.com/c",
            "url": "https://example.com/d",
        });
        assert_eq!(
            event_source_urls(&event),
            [
                "https://example.com/a",
                "https://example.com/b",
                "https://example.com/c",
                "https://example.com/d"
            ]
        );
        assert!(event_source_urls(&json!({})).is_empty());
    }

    #[test]
    fn failure_reason_uses_only_structured_error_fields() {
        let validation = json!({"status": "error", "errors": ["event_date が不正", "url が必要"], "stderr": "secret-token"});
        assert_eq!(
            failure_reason(&validation),
            "Pythonジョブ失敗: event_date が不正 / url が必要"
        );
        let crash = json!({"status": "error", "error_code": "ValueError", "error": "output_dir is required", "returncode": 1, "stdout": "x"});
        assert_eq!(
            failure_reason(&crash),
            "Pythonジョブ失敗: ValueError: output_dir is required: 終了コード 1"
        );
        assert_eq!(failure_reason(&json!({})), "Pythonジョブ失敗");
        assert!(!failure_reason(&validation).contains("secret-token"));
        let long = json!({"error": "あ".repeat(1000)});
        assert!(failure_reason(&long).chars().count() <= 320);
    }

    #[test]
    fn site_preview_and_reparse_payloads_validate_input_and_carry_model_settings() {
        let config = json!({"models": ["gpt-6.1-sol"], "text_llm_provider": "api:openai", "secret_like": "x"});
        let root = Path::new(concat!("D:", r"\data\app"));
        let preview =
            site_preview_payload(root, " https://example.com/e ", "即売会", Some(&config)).unwrap();
        assert_eq!(preview["url"], "https://example.com/e");
        assert_eq!(preview["project_root"], concat!("D:", "/data/app"));
        assert_eq!(preview["model"], "gpt-6.1-sol");
        assert_eq!(preview["event_name"], "即売会");
        assert!(preview.get("secret_like").is_none());
        for bad in ["", "ftp://x", "example.com", "javascript:alert(1)"] {
            assert!(site_preview_payload(root, bad, "", None).is_err(), "{bad}");
        }

        let previous = json!([{"name": "A"}]);
        let reparse =
            reparse_payload(root, "<html/>", " 日付を直して ", &previous, Some(&config)).unwrap();
        assert_eq!(reparse["feedback"], "日付を直して");
        assert_eq!(reparse["previous_result"], previous);
        assert_eq!(reparse["html_context"], "<html/>");
        assert!(reparse_payload(root, "", "x", &previous, None).is_err());
        assert!(reparse_payload(root, "<html/>", "   ", &previous, None).is_err());
        assert!(reparse_payload(root, "<html/>", &"あ".repeat(4001), &previous, None).is_err());
    }

    #[test]
    fn auto_place_and_doctor_payloads_use_the_bridge_keys() {
        let ocr = json!({"model": "baidu/Unlimited-OCR", "device": "auto"});
        let place = auto_place_payload(
            Path::new(concat!("D:", r"\data\app")),
            "events/ev1/event.json",
            0,
            Some(&json!({"image_llm_model": "gpt-5.6-luna"})),
            &ocr,
        );
        assert_eq!(place["event_json"], "events/ev1/event.json");
        assert_eq!(place["map_number"], 1, "地図番号は 1 以上");
        assert_eq!(place["ocr_config"], ocr);
        assert_eq!(place["image_llm_model"], "gpt-5.6-luna");
        let doctor = ocr_doctor_payload(Path::new(concat!("D:", r"\data\app")), &ocr);
        assert_eq!(doctor["ocr_config"]["device"], "auto");
        assert_eq!(doctor["project_root"], concat!("D:", "/data/app"));
    }

    #[test]
    fn diagnostics_and_new_job_results_are_summarized_for_the_queue_log() {
        let doctor = json!({"status": "error", "ready": false, "issues": ["専用venvが見つかりません", "CUDA を検出できません"]});
        let lines = result_log_lines(Kind::UnlimitedOcrDoctor, &doctor);
        assert_eq!(lines[0].0, "warn");
        assert_eq!(lines.len(), 3);
        // 診断が「準備できていない」と返したときの失敗理由に、確認事項が出る。
        assert!(failure_reason(&doctor).contains("専用venvが見つかりません / CUDA"));
        let ready = result_log_lines(Kind::UnlimitedOcrDoctor, &json!({"ready": true}));
        assert_eq!(
            ready,
            vec![("info", "Unlimited OCR の環境は準備できています".to_string())]
        );

        let preview = json!({"circle_count": 12, "adapter_type": "GenericAdapter", "html_context": "<secret/>"});
        let lines = result_log_lines(Kind::ParseSitePreview, &preview);
        assert!(lines[0].1.contains("12 件") && lines[0].1.contains("GenericAdapter"));
        assert!(lines.iter().all(|(_, text)| !text.contains("secret")));

        let placed = json!({"applied_count": 5, "unresolved_count": 2, "skipped_changed_count": 1, "warnings": ["校正点が少ない"]});
        let lines = result_log_lines(Kind::AutoPlaceMapPins, &placed);
        assert!(lines[0].1.contains("5 件を配置") && lines[0].1.contains("2 件"));
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn result_log_lines_summarize_without_dumping_the_response() {
        let validate = json!({"plan": {"effective_stages": ["site_catalog", "x_catalogs"]}, "warnings": ["注意A"], "normalized": {"cookie_file": "secret"}});
        let lines = result_log_lines(Kind::ValidateCrawl, &validate);
        assert_eq!(
            lines[0],
            (
                "info",
                "入力検証OK: 実行段階 site_catalog → x_catalogs".into()
            )
        );
        assert_eq!(lines[1], ("warn", "注意A".into()));

        let run = json!({"returncode": 0, "validation_warnings": ["注意B"], "backup": {"path": "fixture/backup"}, "stdout": "secret"});
        let lines = result_log_lines(Kind::RunMainPipeline, &run);
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|(_, text)| !text.contains("secret")));
        assert!(result_log_lines(Kind::Ping, &json!({})).is_empty());
    }
    #[test]
    fn reprocess_payload_carries_saved_model_settings_and_the_circle_identity() {
        let config = json!({
            "models": ["gpt-6.1-sol", "gpt-5.5"], "text_llm_provider": "api:openai",
            "image_llm_model": "gpt-5.6-luna", "image_llm_effort": "max",
            "oshinagaki_post": {"provider": "api:openai", "model": "gpt-6.1-sol"},
            "grok_search_mode": "bot", "unrelated": {"keep": 1}
        });
        let target = ReprocessTarget {
            project_root: Path::new(concat!("D:", r"\data\app")),
            event_json: "events/e/event.json",
            output_dir: concat!("D:", "/data/app/events/e"),
            circle_index: 3,
            circle_identity: json!({"name": "サークル", "space": "A-01"}),
            event_date: " 2099-05-01 ",
        };
        let payload = reprocess_payload(Some(&config), &target);
        assert_eq!(payload["project_root"], concat!("D:", "/data/app"));
        assert_eq!(payload["circle_index"], 3);
        assert_eq!(payload["circle_identity"]["name"], "サークル");
        assert_eq!(payload["event_date"], "2099-05-01");
        assert_eq!(payload["model"], "gpt-6.1-sol,gpt-5.5");
        assert_eq!(payload["image_llm_model"], "gpt-5.6-luna");
        assert_eq!(payload["oshinagaki_post"]["model"], "gpt-6.1-sol");
        assert!(
            !payload.contains_key("unrelated"),
            "ブリッジが読まないキーは送らない"
        );
        assert!(!payload.contains_key("config_path"));
        // 設定が無ければモデル系のキーは入れない（ブリッジの既定値に任せる）。
        let bare = reprocess_payload(None, &target);
        assert!(!bare.contains_key("model") && !bare.contains_key("oshinagaki_post"));
    }
}
