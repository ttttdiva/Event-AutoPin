//! プレビューの要求と結果。旧ブリッジの完成済み応答はそのまま通す。
use crate::queue::Kind;
use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};

const CONTRACT: &str = "_preview_v1";

fn required<'a>(payload: &'a Value, key: &str) -> Result<&'a str> {
    payload[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing required field: {key}"))
}

// Python 単体版の _standalone_reparse_prompt と同じ順序・件数・改行。
fn reparse_prompt(payload: &Value) -> Result<String> {
    let html_context = required(payload, "html_context")?;
    let feedback = required(payload, "feedback")?;
    let prev_sample = match payload["previous_result"].as_array() {
        Some(rows) if !rows.is_empty() => {
            let sample = serde_json::to_string_pretty(&rows[..rows.len().min(5)])?;
            format!("\n\n前回の抽出結果（最初の5件）:\n```json\n{sample}\n```\n")
        }
        _ => String::new(),
    };
    Ok(format!(
        r#"以下のHTMLからサークルリストの情報を抽出してください。

前回の抽出結果にユーザーから以下の修正指示がありました:
{feedback}
{prev_sample}
このフィードバックを反映して、正しく抽出し直してください。

HTML:
{html_context}

以下のJSON形式で返してください:
{{
    "circles": [
        {{
            "name": "サークル名",
            "penname": "ペンネーム（作者名）",
            "space": "スペース番号",
            "hall": "ホール名",
            "twitter_url": "Twitter/X URL",
            "website_url": "WebサイトURL"
        }}
    ]
}}

可能な限り多くのサークル情報を抽出してください。
JSONのみを返してください。
"#
    ))
}

fn site_settings(payload: &Value) -> Value {
    let Some(site) = payload["site_parsing"]
        .as_object()
        .filter(|s| !s.is_empty())
    else {
        return Value::Null;
    };
    let effort = site
        .get("reasoning_effort")
        .or_else(|| site.get("api_reasoning_effort"))
        .cloned()
        .unwrap_or_else(|| json!("medium"));
    let mut config = json!({
        "codex_model": "gpt-5.4",
        "api_model": "gpt-5.6-sol",
        "prefer_cli": true,
        "cli_timeout": payload.get("text_llm_cli_timeout").cloned().unwrap_or(json!(900)),
        "fallback_enabled": payload.get("text_fallback_llm_enabled").cloned().unwrap_or(json!(true)),
        "reasoning_effort": effort,
        "api_reasoning_effort": effort,
    });
    // SiteParsingConfig の引数だけを引き継ぐ。未知の設定は渡さない。
    for key in [
        "codex_model",
        "api_model",
        "prefer_cli",
        "cli_timeout",
        "provider",
        "model",
        "effort",
        "cli_model_map",
        "cli_effort_map",
        "fallback_provider",
        "fallback_model",
        "fallback_effort",
        "fallback_enabled",
    ] {
        if let Some(value) = site.get(key) {
            config[key] = value.clone();
        }
    }
    config
}

pub(crate) fn prepare(kind: Kind, payload: &mut Value) -> Result<()> {
    let (default, prompt) = match kind {
        Kind::ParseSitePreview => {
            required(payload, "url")?;
            ("gpt-5-mini", None)
        }
        Kind::ReparseWithFeedback => ("gpt-5.6-sol", Some(reparse_prompt(payload)?)),
        _ => return Ok(()),
    };
    let model = match payload.get("model") {
        Some(Value::String(models)) => {
            json!(models.split(',').map(str::trim).find(|s| !s.is_empty()))
        }
        Some(other) => other.clone(),
        None => json!(default),
    };
    let mut options = json!({"model": model, "site": site_settings(payload)});
    if let Some(prompt) = prompt {
        options["prompt"] = Value::String(prompt);
    }
    payload[CONTRACT] = options;
    Ok(())
}

pub(crate) fn finish(kind: Kind, mut result: Value) -> Result<Value> {
    if !matches!(kind, Kind::ParseSitePreview | Kind::ReparseWithFeedback)
        || result[CONTRACT] != true
        || result["status"] != "ok"
    {
        return Ok(result);
    }
    let object = result.as_object_mut().context("サイト解析応答が不正です")?;
    object.remove(CONTRACT);
    if let Some(response) = object.remove("response") {
        let raw = response
            .as_str()
            .context("再解析の応答が文字列ではありません")?;
        let mut parsed: Value =
            serde_json::from_str(raw).context("再解析の応答がJSONではありません")?;
        object.insert(
            "circles".into(),
            parsed
                .get_mut("circles")
                .context("再解析の応答に circles がありません")?
                .take(),
        );
    }
    let circles = result["circles"]
        .as_array()
        .context("サイト解析の circles が配列ではありません")?;
    ensure!(
        circles.iter().all(Value::is_object),
        "サイト解析のサークル情報が不正です"
    );
    let count = circles.len();
    ensure!(
        kind != Kind::ReparseWithFeedback || count > 0,
        "再解析でサークルを抽出できませんでした"
    );
    result["job"] = serde_json::to_value(kind)?;
    result["timestamp"] = json!(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false));
    result["circle_count"] = json!(count);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_preview_matches_python_bridge() -> Result<()> {
        use crate::queue::{Job, call_bridge, execute};
        use std::{fs, path::Path, time::Duration};

        let python = std::env::var_os("EAP_TEST_PYTHON")
            .or_else(|| std::env::var_os("LOCAL_CHECK_PYTHON"))
            .unwrap_or_else(|| "python".into());
        let python = Path::new(&python);
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../src")
            .canonicalize()?;
        // 実際の desktop_bridge とモデル設定を import し、外部 I/O と推論はこのプロセス内だけ差し替える。
        fs::create_dir(root.join("src"))?;
        let init = format!("__path__.append({})\n", serde_json::to_string(&source)?);
        fs::write(
            root.join("src/__init__.py"),
            init + r#"
import json, sys
from types import SimpleNamespace as Obj
from src.models import SiteType

class Adapter:
    def __init__(self, config, *_args, session):
        assert session == "synthetic"
        self.config = config
    def extract_event_info(self, soup):
        return Obj(to_dict=lambda: dict(name=self.config.event_name, model=self.config.llm_model,
                                        settings=vars(self.config.site_parsing_config)))
    def extract_circles(self, soup):
        return [Obj(name="春", penname="", space="A01", hall=None, twitter_url=None, website_url=None)]
    def _get_circle_context(self, soup):
        return soup

class Client:
    def __init__(self, **kwargs):
        self.attempts = kwargs["attempts"]
    def extract_data(self, prompt):
        return json.dumps({"circles": [{"name":"通常", "prompt": prompt, "attempts": self.attempts}]})

def high_end(prompt, config):
    if config.model == "fallback":
        return '{"circles":[]}'
    return json.dumps({"circles": [{"name":"専用", "prompt": prompt, "settings": vars(config)}]})

sys.modules.update({
    "dotenv": Obj(load_dotenv=lambda path: None),
    "bs4": Obj(BeautifulSoup=lambda content, parser: content),
    "src.adapters": Obj(AdapterFactory=Obj(detect_site_type=lambda url: SiteType.CUSTOM, create_adapter=Adapter)),
    "src.utils.cookie_loader": Obj(load_cookies_for_url=lambda *a, **kw: None),
    "src.utils.downloader": Obj(Downloader=lambda **kw: Obj(session="synthetic", fetch_content=lambda url: "<p>春</p>")),
    "src.utils.pattern_manager": Obj(PatternManager=object),
    "src.utils.llm_client": Obj(LLMClient=Client),
    "src.utils.site_parsing_llm": Obj(parse_with_high_end_model=high_end),
})
"#,
        )?;
        let compare = |kind: Kind, payload: Value, name: &str| -> Result<()> {
            let limit = Some(Duration::from_secs(30));
            let job = serde_json::to_value(kind)?;
            let mut expected = call_bridge(
                job.as_str().context("ジョブ名")?,
                &payload,
                root,
                python,
                limit,
            )?;
            let mut actual = execute(Job { kind, payload }, root, python, limit)?;
            for data in [&mut actual, &mut expected] {
                chrono::DateTime::parse_from_rfc3339(required(data, "timestamp")?)?;
                data["timestamp"] = Value::Null;
                assert_eq!(data["circles"][0]["name"], name);
            }
            assert_eq!(actual, expected);
            Ok(())
        };
        let mut payload = json!({
            "project_root": root, "url": "https://fixture.invalid/", "event_name": "合成",
            "model": " , first, second", "text_llm_cli_timeout": 123,
            "site_parsing": {"api_reasoning_effort": "low", "model": "primary"},
            "text_fallback_llm_enabled": false,
        });
        compare(Kind::ParseSitePreview, payload.clone(), "春")?;
        payload["html_context"] = json!("<p>春</p>");
        payload["feedback"] = json!("修正\nしてください");
        payload["previous_result"] =
            json!([{"name":"春","space":"A01"}, {}, {}, {}, {}, {"name":"除外"}]);
        compare(Kind::ReparseWithFeedback, payload.clone(), "専用")?;
        payload["site_parsing"]["model"] = json!("fallback");
        compare(Kind::ReparseWithFeedback, payload, "通常")
    }

    #[test]
    fn native_preview_settings_and_empty_preview() -> Result<()> {
        let mut payload = json!({"url":"https://fixture.invalid", "model": " , abc , def",
            "site_parsing":{"api_reasoning_effort":"low","reasoning_effort":"high","unknown":1},
            "text_llm_cli_timeout":123, "text_fallback_llm_enabled":false});
        prepare(Kind::ParseSitePreview, &mut payload)?;
        let options = &payload[CONTRACT];
        assert_eq!(options["model"], "abc");
        assert_eq!(options["site"]["api_reasoning_effort"], "high");
        assert_eq!(options["site"]["cli_timeout"], 123);
        assert_eq!(options["site"]["fallback_enabled"], false);
        assert!(options["site"].get("unknown").is_none());
        let result = finish(
            Kind::ParseSitePreview,
            json!({"_preview_v1":true, "status":"ok", "circles":[], "event":{"name":"春"}}),
        )?;
        assert_eq!(result["status"], "ok");
        assert_eq!(result["job"], "parse_site_preview");
        assert_eq!(result["event"]["name"], "春");
        assert_eq!(result["circle_count"], 0);
        assert!(result.get(CONTRACT).is_none());
        Ok(())
    }

    #[test]
    fn native_reparse_prompt_and_model_response() -> Result<()> {
        let kind = Kind::ReparseWithFeedback;
        let mut payload = json!({"html_context":"<p>春</p>", "feedback":"更新", "previous_result":[1,2,3,4,"第五","除外"]});
        prepare(kind, &mut payload)?;
        let prompt = required(&payload[CONTRACT], "prompt")?;
        assert!(prompt.contains("更新\n\n\n前回の抽出結果"));
        assert!(prompt.contains("第五") && !prompt.contains("除外"));
        assert!(prompt.contains("HTML:\n<p>春</p>"));
        let result = finish(
            kind,
            json!({"status":"ok","_preview_v1":true,"html_context":"春","response":r#"{"circles":[{"name":"例","extra":1}]}"#}),
        )?;
        assert_eq!(result["circles"][0]["extra"], 1);
        assert_eq!(result["circle_count"], 1);
        assert_eq!(result["html_context"], "春");
        assert!(result.get("response").is_none());
        let empty = finish(kind, json!({"status":"ok","_preview_v1":true,"circles":[]}));
        assert!(empty.is_err());
        assert!(
            finish(
                kind,
                json!({"status":"ok","_preview_v1":true,"response":"{"})
            )
            .is_err()
        );
        assert!(prepare(kind, &mut json!({"html_context":"x"})).is_err());
        let legacy = json!({"status":"ok", "circles":[]});
        assert_eq!(finish(kind, legacy.clone())?, legacy);
        Ok(())
    }
}
