//! デスクトップの巡回をサイト別に分解する。出力先と一時ディレクトリは
//! ロック取得後に bridge が割り当てるため、実行計画には含めない。
use anyhow::{Context, Result};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

const PLAN: &str = "_native_source_runs";

fn url_list(value: &Value) -> Option<IndexSet<&str>> {
    let mut urls = IndexSet::new();
    let items = match value {
        Value::Null => return Some(urls),
        Value::Array(values) => values.as_slice(),
        Value::String(_) => std::slice::from_ref(value),
        _ => return None,
    };
    for item in items {
        let url = item
            .as_str()?
            .trim()
            .trim_end_matches([',', ']', ')', '}', ';']);
        if url.is_empty() {
            continue;
        }
        // 自由入力中の URL 抽出は旧 CLI と共通の Python バリデータに任せる。
        if !(url.starts_with("https://") || url.starts_with("http://"))
            || url.contains(char::is_whitespace)
            || url.contains(',')
        {
            return None;
        }
        urls.insert(url);
    }
    Some(urls)
}

fn source_runs(payload: &Value) -> Option<Value> {
    let setting = |key: &str| {
        payload
            .get(key)
            .filter(|v| !v.is_null())
            .unwrap_or(&payload["crawl_settings"][key])
    };
    if !matches!(setting("reprocess"), Value::Null | Value::Bool(false)) {
        return None;
    }
    // _payload_url_list は明示された urls を優先し、足りないサイトを
    // event_sources の記載順で補う。map_url などの全体設定は継承しない。
    let mut urls = url_list(&payload["urls"])?;
    let mut overrides = IndexMap::new();
    if let Some(sources) = setting("event_sources").as_array() {
        for source in sources {
            let url = source["url"].as_str()?.trim();
            urls.insert(url);
            let mut run = json!({"url":url});
            let maps = url_list(source.get("map_urls").unwrap_or(&source["map_url"]))?;
            if let Some(first) = maps.first() {
                run["map_url"] = json!(first);
                run["map_urls"] = json!(maps.iter().collect::<Vec<_>>());
            }
            if let Some(prompt) = source
                .get("catalog_additional_prompt")
                .unwrap_or(&source["additional_prompt"])
                .as_str()
                .filter(|s| !s.is_empty())
            {
                run["catalog_additional_prompt"] = json!(prompt);
            }
            if overrides.insert(url, run).is_some() {
                return None; // 重複指定の正式なエラーは bridge の検証が返す。
            }
        }
    }
    for key in ["urls", "event_urls", "url"] {
        urls.extend(url_list(setting(key))?);
    }
    (urls.len() > 1).then(|| {
        Value::Array(
            urls.into_iter()
                .map(|url| {
                    overrides
                        .swap_remove(url)
                        .unwrap_or_else(|| json!({"url":url}))
                })
                .collect(),
        )
    })
}

pub(crate) fn prepare(payload: &mut Value) -> Result<()> {
    let input = payload
        .as_object_mut()
        .context("巡回設定はオブジェクトが必要です")?;
    input.remove(PLAN);
    input.remove("_native_normalized");
    // 再処理は保存済みの event_sources を読み込んでから検証する必要がある。
    // 旧形式・不正入力のエラー構造は従来の run_main_pipeline に任せる。
    if matches!(payload["reprocess"], Value::Null | Value::Bool(false))
        && payload["output_dir"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && payload["event_date"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && let Ok(Some(mut validated)) = crate::validate_crawl::validate(payload)
        && validated["normalized"].is_object()
    {
        *payload = validated["normalized"].take();
        payload["_native_normalized"] = Value::Bool(true);
    }
    if let Some(runs) = source_runs(payload) {
        payload[PLAN] = runs;
    }
    Ok(())
}

/// 合流後の診断は各子のマスク済み出力から復元し、bridge での二重転送を避ける。
pub(crate) fn finish(mut result: Value) -> Result<Value> {
    if result
        .as_object_mut()
        .and_then(|obj| obj.remove("_native_join_logs"))
        == Some(Value::Bool(true))
    {
        for key in ["stdout", "stderr"] {
            let joined = result["source_results"]
                .as_array()
                .context("巡回結果にサイト別の診断がありません")?
                .iter()
                .map(|run| run[key].as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n");
            result[key] = Value::String(joined);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn fixture() -> Result<(PathBuf, PathBuf, tempfile::TempDir)> {
        let python = std::env::var_os("EAP_TEST_PYTHON")
            .or_else(|| std::env::var_os("LOCAL_CHECK_PYTHON"))
            .map_or_else(|| PathBuf::from("python"), PathBuf::from);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let tmp = tempfile::tempdir()?;
        // bridge は実物を通し、サイトへのアクセスだけを設定の記録に置き換える。
        std::fs::write(
            tmp.path().join("main.py"),
            r#"
from pathlib import Path
import json, sys, yaml
cfg = yaml.safe_load(Path("config.yaml").read_text(encoding="utf-8"))
out = Path(cfg["output_dir"])
out.mkdir(parents=True, exist_ok=True)
name = cfg["url"].rsplit("/", 1)[1]
circle = {"name": name, "maps": cfg.get("map_urls"), "map": cfg.get("map_url"),
          "prompt": cfg.get("catalog_additional_prompt")}
data = {"event": {"name": name}, "circles": [circle]}
(out / "event.json").write_text(json.dumps(data), encoding="utf-8")
print("processed " + name)
print("diagnostic " + name, file=sys.stderr)
"#,
        )?;
        Ok((root, python, tmp))
    }

    #[test]
    fn native_single_pipeline_matches_real_bridge() -> Result<()> {
        let (root, python, tmp) = fixture()?;
        let timeout = Some(Duration::from_secs(45));
        // use_grok_search は省略する。正規化済みの false を Python で再検証すると
        // 明示的な無効化の警告が増えるので、経路の取り違えも検出できる。
        let mut payload = json!({
            "project_root":tmp.path(), "output_dir":tmp.path().join("legacy"),
            "url":"https://example.invalid/a", "event_date":" 2028-02-29 ",
            "collect_catalogs":false, "enable_twitter_catalog":false,
            "event_sources":[{"url":"https://example.invalid/a","map_urls":["https://example.invalid/map"],"additional_prompt":"個別"}]
        });
        let legacy =
            crate::queue::call_bridge("run_main_pipeline", &payload, &root, &python, timeout)?;
        payload["output_dir"] = json!(tmp.path().join("native"));
        let mut prepared = payload.clone();
        prepare(&mut prepared)?;
        assert_eq!(prepared["_native_normalized"], true);
        assert_eq!(prepared["event_date"], "2028-02-29");
        assert!(prepared.get(PLAN).is_none());
        let actual = crate::queue::execute(
            crate::queue::Job {
                kind: crate::queue::Kind::RunMainPipeline,
                payload,
            },
            &root,
            &python,
            timeout,
        )?;
        for key in [
            "status",
            "stdout",
            "stderr",
            "execution_plan",
            "validation_warnings",
            "coordinate_generation",
        ] {
            assert_eq!(actual[key], legacy[key], "{key}");
        }
        assert_eq!(actual["stdout"], "processed a");
        assert_eq!(
            std::fs::read(tmp.path().join("legacy/event.json"))?,
            std::fs::read(tmp.path().join("native/event.json"))?
        );
        Ok(())
    }

    #[test]
    fn native_invalid_or_legacy_input_cannot_claim_normalization() -> Result<()> {
        for changes in [
            json!({"event_date":"2027-02-29"}),
            json!({"output_dir":"  "}),
            json!({"reprocess":true}),
            json!({"backup":"yes"}),
            json!({"crawl_settings":{}}),
        ] {
            let mut payload = json!({"url":"https://example.invalid/a","event_date":"2028-02-29",
                                     "output_dir":"example","_native_normalized":true});
            for (key, value) in changes.as_object().context("テスト入力が不正です")? {
                payload[key] = value.clone();
            }
            prepare(&mut payload)?;
            assert!(payload.get("_native_normalized").is_none());
        }
        Ok(())
    }

    #[test]
    fn native_multi_pipeline_matches_real_bridge() -> Result<()> {
        let (root, python, tmp) = fixture()?;
        let urls = ["https://example.invalid/b", "https://example.invalid/a"];
        let mut payload = json!({
            "project_root": tmp.path(), "output_dir": tmp.path().join("legacy"),
            "collect_catalogs":false, "enable_twitter_catalog":false,
            "regenerate_coordinates":false, "use_grok_search":false,
            "urls":urls, "event_name":"合同", "event_date":"2028-02-29", "map_url":"https://example.invalid/common",
            "catalog_additional_prompt":"全体",
            "event_sources":[
                {"url":urls[1],"map_urls":["https://example.invalid/map"],"catalog_additional_prompt":"個別"},
                {"url":urls[0]}
            ]
        });
        let run = |input: &Value| {
            crate::queue::call_bridge(
                "run_main_pipeline",
                input,
                &root,
                &python,
                Some(Duration::from_secs(45)),
            )
        };
        let legacy = run(&payload)?;
        payload["output_dir"] = json!(tmp.path().join("native"));
        prepare(&mut payload)?;
        assert_eq!(payload["_native_normalized"], true);
        let raw = run(&payload)?;
        assert_eq!(
            raw["_native_join_logs"], true,
            "互換経路へのフォールバックを検出"
        );
        let actual = finish(raw)?;
        for key in [
            "status",
            "mode",
            "merged_circle_count",
            "merged_source_count",
            "stdout",
            "stderr",
            "execution_plan",
            "validation_warnings",
            "coordinate_generation",
        ] {
            assert_eq!(actual[key], legacy[key], "{key}");
        }
        assert_eq!(actual["stdout"], "processed b\nprocessed a");
        let read = |dir: &str| -> Result<Value> {
            Ok(serde_json::from_slice(&std::fs::read(
                tmp.path().join(dir).join("event.json"),
            )?)?)
        };
        let merged = read("native")?;
        assert_eq!(merged["circles"], read("legacy")?["circles"]);
        assert_eq!(merged["event"]["source_urls"], json!(urls));
        assert!(merged["circles"][0]["map"].is_null());
        assert!(merged["circles"][0]["prompt"].is_null());
        assert_eq!(merged["circles"][1]["map"], "https://example.invalid/map");
        assert_eq!(merged["circles"][1]["prompt"], "個別");
        Ok(())
    }

    #[test]
    fn native_source_settings_follow_url_order_without_global_leaks() -> Result<()> {
        let mut request = json!({
            "urls":["https://b.test","https://a.test","https://b.test"],
            "map_url":"https://global.test","catalog_additional_prompt":"全体",
            "event_sources":[
                {"url":" https://a.test ","map_urls":["https://m.test","https://m.test","https://n.test"],"additional_prompt":"個別"},
                {"url":"https://c.test","map_url":"https://c.test/map","output_dir":"ignored"}
            ]
        });
        prepare(&mut request)?;
        assert_eq!(
            request[PLAN],
            json!([
                {"url":"https://b.test"},
                {"url":"https://a.test","map_urls":["https://m.test","https://n.test"],"map_url":"https://m.test","catalog_additional_prompt":"個別"},
                {"url":"https://c.test","map_urls":["https://c.test/map"],"map_url":"https://c.test/map"}
            ])
        );
        Ok(())
    }

    #[test]
    fn native_reprocess_never_fans_out() -> Result<()> {
        let mut request = json!({"crawl_settings":{"reprocess":true},"urls":["https://a.test","https://b.test"],"_native_source_runs":[{}]});
        prepare(&mut request)?;
        assert!(request.get(PLAN).is_none());
        request["reprocess"] = json!(false);
        prepare(&mut request)?;
        assert_eq!(request[PLAN][1]["url"], "https://b.test");
        Ok(())
    }

    #[test]
    fn native_join_keeps_source_order_and_empty_lines() -> Result<()> {
        let response = finish(
            json!({"_native_join_logs":true,"source_results":[{"stdout":"一"},{"stderr":"二"}]}),
        )?;
        assert_eq!(response["stdout"], "一\n");
        assert_eq!(response["stderr"], "\n二");
        assert!(response.get("_native_join_logs").is_none());
        Ok(())
    }
}
