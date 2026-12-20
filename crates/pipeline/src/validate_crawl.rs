//! CrawlForm の型付き入力を、外部アクセスなしで検証する。
//! 旧 CLI の型変換・Cookie パスの検査は既存のブリッジに委ねる。

use crate::crawl::{self, DEFAULT_DAYS_AFTER, DEFAULT_DAYS_BEFORE, GROK_MODES, MAX_DAYS};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    collect_catalogs: bool,
    enable_twitter_catalog: bool,
    use_grok_search: bool,
    grok_search_mode: String,
    backup: bool,
    reprocess: bool,
    regenerate_coordinates: bool,
    skip_circle_images: bool,
    verbose: bool,
    days_before: i64,
    days_after: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            collect_catalogs: true,
            enable_twitter_catalog: true,
            use_grok_search: false,
            grok_search_mode: "api".into(),
            backup: false,
            reprocess: false,
            regenerate_coordinates: false,
            skip_circle_images: false,
            // UI の既定値と異なり、送信時に省略された場合は false。
            verbose: false,
            days_before: DEFAULT_DAYS_BEFORE.into(),
            days_after: DEFAULT_DAYS_AFTER.into(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Inputs {
    event_date: String,
    event_sources: Vec<Source>,
    urls: Vec<String>,
    event_urls: Vec<String>,
    url: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Source {
    name: String,
    url: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    map_urls: Vec<String>,
    #[serde(alias = "additional_prompt", skip_serializing_if = "String::is_empty")]
    catalog_additional_prompt: String,
}

enum Failure {
    Legacy,
    Invalid(String),
}
type Checked<T> = Result<T, Failure>;

fn whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn check_url(url: &str, field: &str) -> Checked<()> {
    let (scheme, rest) = url.split_once("://").unwrap_or_default();
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // urlsplit の IPv6 検査・Unicode 正規化エラーまで独自実装しない。
    if host.contains(['[', ']']) || !host.is_ascii() {
        return Err(Failure::Legacy);
    }
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || host.is_empty()
        || url.chars().any(whitespace)
    {
        return Err(Failure::Invalid(format!(
            "{field} は http(s) URL で指定してください"
        )));
    }
    Ok(())
}

fn clean_url(text: &str) -> &str {
    text.trim_matches(whitespace)
        .trim_end_matches([',', ']', ')', '}', ';'])
        .trim_end_matches(whitespace)
}

// _url_values は単一の文字列から URL を抽出し、配列では各要素を丸ごと扱う。
fn extract_urls(text: &str) -> Vec<&str> {
    let mut urls = Vec::new();
    for part in text.split(|c| whitespace(c) || c == ',') {
        let lower = part.to_ascii_lowercase();
        if let Some((i, _)) = lower.match_indices("http").find(|(i, _)| {
            let suffix = &lower[*i..];
            suffix
                .strip_prefix("https://")
                .or_else(|| suffix.strip_prefix("http://"))
                .is_some_and(|tail| !tail.is_empty())
        }) {
            urls.push(&part[i..]);
        }
    }
    if urls.is_empty() {
        urls.push(text);
    }
    urls
}

fn normalize_sources(input: Inputs, reprocess: bool) -> Checked<Vec<Source>> {
    let mut sources = Vec::<Source>::new();
    for (index, mut source) in input.event_sources.into_iter().enumerate() {
        let field = format!("event_sources[{}]", index + 1);
        source.url = source.url.trim_matches(whitespace).to_owned();
        check_url(&source.url, &format!("{field}.url"))?;
        source.name = source.name.trim_matches(whitespace).to_owned();
        if source.name.is_empty() {
            source.name.clone_from(&source.url);
        }
        let mut maps = Vec::new();
        for raw in source.map_urls {
            let url = clean_url(&raw);
            if !url.is_empty() && !maps.iter().any(|v| v == url) {
                check_url(url, &format!("{field}.map_urls"))?;
                maps.push(url.to_owned());
            }
        }
        source.map_urls = maps;
        if sources.iter().any(|s| s.url == source.url) {
            return Err(Failure::Invalid(format!("{field}.url が重複しています")));
        }
        sources.push(source);
    }
    for (key, urls) in [
        (
            "urls",
            input.urls.iter().map(String::as_str).collect::<Vec<_>>(),
        ),
        (
            "event_urls",
            input.event_urls.iter().map(String::as_str).collect(),
        ),
        ("url", extract_urls(&input.url)),
    ] {
        for raw in urls {
            let url = clean_url(raw);
            if url.is_empty() {
                continue;
            }
            check_url(url, key)?;
            if !reprocess && !sources.iter().any(|s| s.url == url) {
                sources.push(Source {
                    name: url.into(),
                    url: url.into(),
                    ..Source::default()
                });
            }
        }
    }
    if !reprocess && sources.is_empty() {
        return Err(Failure::Invalid(
            "url または event_sources を1件以上指定してください".into(),
        ));
    }
    Ok(sources)
}

fn has_catalog_urls(payload: &Value) -> Checked<bool> {
    'keys: for key in [
        "catalog_urls",
        "catalog_url",
        "post_urls",
        "post_url",
        "oshinagaki_post",
    ] {
        let values = match &payload[key] {
            Value::Null => continue,
            Value::String(s) => extract_urls(s),
            Value::Array(items) => items
                .iter()
                .map(|v| v.as_str().ok_or(Failure::Legacy))
                .collect::<Checked<_>>()?,
            Value::Object(map) => map
                .values()
                .flat_map(|v| v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice))
                .map(|v| v.as_str().ok_or(Failure::Legacy))
                .collect::<Checked<_>>()?,
            _ => continue,
        };
        let mut found = false;
        for url in values.into_iter().map(clean_url).filter(|s| !s.is_empty()) {
            match check_url(url, key) {
                Ok(()) => found = true,
                // 任意のヒントは一つでも不正ならキー全体を無視する。
                Err(Failure::Invalid(_)) => continue 'keys,
                Err(e) => return Err(e),
            }
        }
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

fn build(payload: &Value) -> Checked<Value> {
    let mut normalized = payload.as_object().ok_or(Failure::Legacy)?.clone();
    if !payload["crawl_settings"].is_null()
        || (!payload["cookie_file"].is_null() && payload["cookie_file"] != "")
        || payload["event_sources"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|s| !s.is_object() || s.get("map_url").is_some())
        })
    {
        return Err(Failure::Legacy);
    }
    let mut settings = Settings::deserialize(payload).map_err(|_| Failure::Legacy)?;
    let input = Inputs::deserialize(payload).map_err(|_| Failure::Legacy)?;
    let mode = &mut settings.grok_search_mode;
    *mode = if mode.is_empty() {
        "api".into()
    } else {
        mode.trim_matches(whitespace).to_ascii_lowercase()
    };
    if !GROK_MODES.contains(&mode.as_str()) {
        return Err(Failure::Invalid(
            "grok_search_mode は api/build/bot のいずれかで指定してください".into(),
        ));
    }
    for (key, days) in [
        ("days_before", settings.days_before),
        ("days_after", settings.days_after),
    ] {
        if !(0..=i64::from(MAX_DAYS)).contains(&days) {
            return Err(Failure::Invalid(format!(
                "{key} は0以上{MAX_DAYS}以下の整数で指定してください"
            )));
        }
    }
    let date = input.event_date.trim_matches(whitespace);
    if input.event_date.is_empty() {
        if !settings.reprocess {
            return Err(Failure::Invalid(
                "event_date はYYYY-MM-DD形式の実在日を指定してください".into(),
            ));
        }
    } else if !date.is_ascii() || date.len() != 10 || date.contains(' ') {
        // strptime はゼロ埋めしない旧入力にも対応する。
        return Err(Failure::Legacy);
    } else if date.starts_with("0000") || crawl::parse_event_date(date).is_none() {
        return Err(Failure::Invalid(
            "event_dateが不正です（YYYY-MM-DD形式の実在日が必要です）".into(),
        ));
    } else {
        normalized.insert("event_date".into(), json!(date));
    }
    normalized.entry("event_date").or_insert(Value::Null);
    let sources = normalize_sources(input, settings.reprocess)?;
    let urls: Vec<_> = sources.iter().map(|s| s.url.as_str()).collect();
    let mut warnings = vec![];
    if settings.reprocess {
        if !sources.is_empty() {
            warnings.push("reprocess=trueではcrawl URLを使用せず、event_sourcesは保存済みsource設定として利用します");
        }
        warnings.push("再処理では保存済みのサークル画像を保持します（skip_circle_imagesは新規サイト収集時のみ適用）");
    }
    if !settings.use_grok_search && payload.get("use_grok_search").is_some() {
        warnings.push("use_grok_search=falseのため全Grok方式を無効化します");
    }
    let (catalog, twitter) = if !settings.collect_catalogs {
        warnings.push("collect_catalogs=falseのため、おしながき本文・画像解析/取得を行いません");
        ("disabled", "disabled")
    } else if !settings.enable_twitter_catalog {
        if !has_catalog_urls(payload)? {
            warnings.push("enable_twitter_catalog=falseのためX検索は行わず、明示された保存済みURLだけを処理します");
        }
        ("explicit_urls_only", "explicit_urls_only")
    } else {
        ("full", "search_and_collect")
    };
    let mut stages = Vec::new();
    if settings.reprocess {
        if settings.collect_catalogs {
            stages.push(if settings.enable_twitter_catalog {
                "stored_catalogs_and_x"
            } else {
                "stored_catalog_urls"
            });
        } else if !settings.regenerate_coordinates {
            return Err(Failure::Invalid("再処理する対象がありません（collect_catalogs=false、regenerate_coordinates=false）".into()));
        }
        normalized.insert("event_urls".into(), json!([]));
    } else {
        stages.push("site_catalog");
        if settings.collect_catalogs && settings.enable_twitter_catalog {
            stages.push("x_catalogs");
        }
        if !settings.skip_circle_images {
            stages.push("circle_images");
        }
        normalized.insert("event_urls".into(), json!(urls));
        normalized.insert("crawl_data_source_urls".into(), json!(urls));
    }
    if settings.regenerate_coordinates {
        stages.push("coordinates");
    }
    let mut plan = json!(settings);
    normalized.extend(plan.as_object().ok_or(Failure::Legacy)?.clone());
    normalized.insert("crawl_settings".into(), plan.clone());
    plan["event_sources"] = json!(sources);
    plan["twitter_strategy"] = json!(twitter);
    plan["catalog_strategy"] = json!(catalog);
    plan["effective_stages"] = json!(stages);
    plan["warnings"] = json!(warnings);
    plan["urls"] = json!(urls);
    normalized.insert("event_sources".into(), plan["event_sources"].clone());
    normalized.insert("execution_plan".into(), plan.clone());
    normalized.insert("validation_warnings".into(), json!(warnings));
    let now = Utc::now();
    let precision = if now.timestamp_subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    };
    Ok(json!({
        "status": "ok", "job": "validate_crawl", "timestamp": now.to_rfc3339_opts(precision, false),
        "valid": true, "errors": [], "warnings": warnings, "normalized": normalized, "plan": plan,
    }))
}

pub(crate) fn validate(payload: &Value) -> anyhow::Result<Option<Value>> {
    match build(payload) {
        Ok(result) => Ok(Some(result)),
        Err(Failure::Legacy) => Ok(None),
        Err(Failure::Invalid(error)) => {
            anyhow::bail!("{}", crawl::failure_reason(&json!({"errors": [error]})))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};
    use std::path::{Path, PathBuf};

    fn compare(payload: Value) -> Result<()> {
        let python = std::env::var_os("EAP_TEST_PYTHON")
            .or_else(|| std::env::var_os("LOCAL_CHECK_PYTHON"))
            .map_or_else(|| PathBuf::from("python"), PathBuf::from);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let legacy = crate::queue::call_bridge("validate_crawl", &payload, &root, &python, None);
        match (validate(&payload), legacy) {
            (Ok(Some(mut actual)), Ok(mut expected)) => {
                for data in [&mut actual, &mut expected] {
                    let timestamp = data["timestamp"]
                        .as_str()
                        .context("timestamp がありません")?;
                    chrono::DateTime::parse_from_rfc3339(timestamp)?;
                    assert!(timestamp.ends_with("+00:00"));
                    data["timestamp"] = Value::Null;
                }
                assert_eq!(actual, expected);
            }
            (Err(actual), Err(expected)) => assert_eq!(actual.to_string(), expected.to_string()),
            pair => anyhow::bail!("検証結果が異なります {pair:?}"),
        }
        Ok(())
    }

    #[test]
    fn native_validate_crawl_matches_bridge() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let output = tmp.path().join("events/sample");
        std::fs::create_dir_all(&output)?;
        std::fs::write(output.join("event.json"), "{}")?;
        let mut form = crawl::CrawlForm {
            project_root: tmp.path().into(),
            output_dir: output.to_string_lossy().into_owned(),
            event_name: "合成イベント".into(),
            event_date: "2028-02-29".into(),
            urls: "https://example.invalid/a https://example.invalid/b".into(),
            days_before: "+14".into(),
            days_after: "0".into(),
            options: crawl::CrawlOptions::default(),
            known_sources: vec![eap_core::config::EventSource {
                name: "主催".into(),
                url: "https://example.invalid/a".into(),
                map_urls: vec!["https://example.invalid/map".into(); 2],
                catalog_additional_prompt: " 改行\n維持 ".into(),
            }],
        };
        compare(form.validate_payload(None)?)?;
        form.options.enable_twitter_catalog = false;
        form.options.skip_circle_images = true;
        form.options.regenerate_coordinates = true;
        compare(form.validate_payload(Some(&json!({
            "oshinagaki_post": {"sample": ["https://example.invalid/post"]},
            "models": ["sample"]
        })))?)?;
        form.options.reprocess = true;
        form.event_date.clear();
        compare(form.validate_payload(None)?)?;
        form.options.collect_catalogs = false;
        compare(form.validate_payload(None)?)?;
        Ok(())
    }

    #[test]
    fn native_validate_crawl_failures_match_bridge() -> Result<()> {
        for payload in [
            json!({"event_date": "2027-02-29"}),
            json!({"reprocess": true, "collect_catalogs": false}),
            json!({"days_before": 3651}),
            json!({"event_date": "2028-02-29", "event_sources": [{"url":"https://example.invalid", "map_urls":["bad"]}]}),
        ] {
            compare(payload)?;
        }
        Ok(())
    }

    #[test]
    fn native_validate_crawl_keeps_legacy_inputs_on_bridge() -> Result<()> {
        for payload in [
            json!({"cookie_file": "synthetic.txt", "reprocess": true}),
            json!({"crawl_settings": {"reprocess": true}}),
            json!({"reprocess":"on"}),
            json!({"event_date":"2028-02-29","event_sources":[["name","https://example.invalid"]]}),
            json!({"event_date":"2028-2-9","url":"https://example.invalid"}),
        ] {
            assert!(validate(&payload)?.is_none());
        }
        Ok(())
    }
}
