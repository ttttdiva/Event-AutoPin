//! 投稿・画像再処理の対象確定と差分作成。推論の前後で同じスナップショットを使い、
//! 最新 event.json との競合検査と保存は queue::apply_patch に任せる。
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use eap_core::{circle_master::CUT_KIND_SUBSTITUTE, reprocess_history::safe_post_url};
use eap_store::{
    DataRoot,
    circle_master_store::{CircleMasterStore, CutRegistration},
    file_info::fingerprint_of,
};
use serde_json::{Value, json};

use crate::queue::Kind;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// Python の str(value or "")。旧イベントには数値のホールや商品名もある。
fn field_text(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Bool(true) => "True".into(),
        Value::Number(n) if n.as_f64() == Some(0.0) => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) if a.is_empty() => String::new(),
        Value::Object(o) if o.is_empty() => String::new(),
        _ => value.to_string(),
    }
}

fn required<'a>(payload: &'a Value, key: &str) -> Result<&'a str> {
    payload[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing required payload field: {key}"))
}

pub(crate) fn prepare(kind: Kind, payload: &mut Value, root: &Path) -> Result<()> {
    if !matches!(
        kind,
        Kind::ReprocessCircleFromImage | Kind::ReprocessCircleFromPost
    ) {
        return Ok(());
    }
    let path = root.join(required(payload, "event_json")?);
    let tweet_id = if kind == Kind::ReprocessCircleFromPost {
        required(payload, "output_dir")?;
        let url = safe_post_url(required(payload, "post_url")?)
            .context("Invalid post URL (tweet_id not found)")?;
        url.rsplit('/').next().map(str::to_owned)
    } else {
        let image = root.join(required(payload, "image_path")?);
        ensure!(image.is_file(), "image file not found: {}", image.display());
        if text(&payload["image_filename"]).is_empty() {
            payload["image_filename"] = image
                .file_name()
                .context("画像名がありません")?
                .to_string_lossy()
                .into_owned()
                .into();
        }
        None
    };
    let index = payload["circle_index"]
        .as_i64()
        .or_else(|| text(&payload["circle_index"]).trim().parse().ok())
        .context("Missing required payload field: circle_index")?;
    let mut file = fs::File::open(&path)
        .with_context(|| format!("event.json not found: {}", path.display()))?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    let fingerprint = fingerprint_of(&file.metadata()?, &bytes);
    let event: Value = serde_json::from_slice(&bytes)?;
    ensure!(event.is_object(), "event.json root must be an object");
    let circles = event["circles"].as_array().map_or(&[][..], Vec::as_slice);
    let circle = usize::try_from(index)
        .ok()
        .and_then(|i| circles.get(i))
        .with_context(|| {
            format!(
                "circle_index out of range: {index} (circles={})",
                circles.len()
            )
        })?;
    ensure!(circle.is_object(), "対象サークルの形式が不正です");
    let identity = &payload["circle_identity"];
    ensure!(
        identity.is_null() || identity.is_object(),
        "circle_identity の形式が不正です"
    );
    let mut matched = false;
    for key in ["name", "penname", "space", "hall"] {
        let expected = field_text(&identity[key]);
        if expected.trim().is_empty() {
            continue;
        }
        ensure!(
            expected.trim() == field_text(&circle[key]).trim(),
            "circle_identity does not match requested circle_index: index={index}"
        );
        matched = true;
    }
    let target = json!({
        "circle": circle, "fingerprint": fingerprint,
        "identity": if matched {identity.clone()} else {json!({})},
        "event_name": event["event"].get("name").cloned().unwrap_or(json!("")),
        "tweet_id": tweet_id
    });
    payload["circle_index"] = index.into();
    payload["_native_reprocess"] = target;
    Ok(())
}

/// 画像解析は対象行を必要としない。投稿処理は Circle の構築に使う列だけ受け取る。
pub(crate) fn bridge_request(payload: &Value, post: bool) -> Value {
    let mut request = payload.clone();
    let target = &mut request["_native_reprocess"];
    if post {
        if let Some(circle) = target["circle"].as_object_mut() {
            circle.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "name"
                        | "penname"
                        | "space"
                        | "hall"
                        | "twitter_url"
                        | "items"
                        | "memo"
                        | "existing_only_status"
                        | "absence_status"
                        | "catalog_status"
                        | "item_images"
                )
            });
        }
        if let Some(fields) = target.as_object_mut() {
            fields.retain(|key, _| matches!(key.as_str(), "circle" | "event_name"));
        }
    } else {
        *target = json!({});
    }
    request
}

fn item_key(item: &Value) -> Option<(String, String)> {
    let name = field_text(&item["name"]).trim().to_lowercase();
    let kind = field_text(&item["type"]);
    let kind = if kind.is_empty() {
        field_text(&item["genre"])
    } else {
        kind
    }
    .trim()
    .to_lowercase();
    (!name.is_empty() || !kind.is_empty()).then_some((name, kind))
}

fn merge_items(existing: &Value, detected: &[Value], filename: &Value) -> Vec<Value> {
    let mut items: Vec<_> = existing
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_object())
        .cloned()
        .collect();
    let mut indexes: HashMap<_, _> = items
        .iter()
        .enumerate()
        .filter_map(|(i, v)| item_key(v).map(|k| (k, i)))
        .collect();
    for mut item in detected.iter().filter(|v| v.is_object()).cloned() {
        if text(&item["image"]).is_empty() {
            item["image"] = filename.clone();
        }
        if let Some(key) = item_key(&item) {
            if let Some(&i) = indexes.get(&key) {
                if let Value::Object(fields) = item {
                    for (key, value) in fields {
                        if !value.is_null() && value != "" {
                            items[i][key] = value;
                        }
                    }
                }
                continue;
            }
            indexes.insert(key, items.len());
        }
        items.push(item);
    }
    items
}

fn post_patch(base: &Value, result: &Value, url: &str) -> Result<Value> {
    ensure!(
        result["items"].is_array() && result["item_images"].is_array(),
        "投稿解析結果が不正です"
    );
    let mut patch = json!({"items":result["items"]});
    if result["item_images"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        patch["item_images"] = result["item_images"].clone();
    }
    if !text(&result["catalog_status"]).is_empty() {
        patch["catalog_status"] = result["catalog_status"].clone();
    }
    for key in ["absence_status", "existing_only_status"] {
        if result[key] != base[key]
            || (key == "existing_only_status" && !text(&result[key]).is_empty())
        {
            patch[key] = result[key].clone();
        }
    }
    let previous = text(&base["memo"]);
    let mut memo = result["memo"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(previous)
        .to_owned();
    if !memo.contains(url) {
        if !memo.is_empty() {
            memo.push('\n');
        }
        memo.push_str(url);
    }
    if memo != previous {
        patch["memo"] = memo.into();
    }
    Ok(patch)
}

/// 解析結果に含まれる任意パスを標準カットとしてコピーしない。
fn cut_path(kind: Kind, payload: &Value, root: &Path, name: &str) -> Option<PathBuf> {
    let path = match kind {
        Kind::ReprocessCircleFromPost => {
            let dir = root.join(required(payload, "output_dir").ok()?);
            let path = dir.join(name).canonicalize().ok()?;
            if !path.starts_with(dir.canonicalize().ok()?) {
                return None;
            }
            path
        }
        Kind::ReprocessCircleFromImage => {
            let image = root.join(required(payload, "image_path").ok()?);
            let path = image.parent()?.join(name).canonicalize().ok()?;
            if path != image.canonicalize().ok()? {
                return None;
            }
            path
        }
        _ => return None,
    };
    path.is_file().then_some(path)
}

fn substitute_cut(
    kind: Kind,
    payload: &Value,
    base: &Value,
    patch: &mut Value,
    root: &Path,
) -> bool {
    if !text(&base["circle_cut_filename"]).is_empty()
        && base["circle_cut_origin"]["kind"] != CUT_KIND_SUBSTITUTE
    {
        return false;
    }
    let images = patch.get("item_images").unwrap_or(&base["item_images"]);
    let Some(name) = images
        .as_array()
        .into_iter()
        .flatten()
        .map(|img| text(img.get("path").unwrap_or(img)).trim())
        .filter(|s| !s.is_empty())
        .find(|s| cut_path(kind, payload, root, s).is_some())
    else {
        return false;
    };
    let name = name.to_owned();
    patch["circle_cut_filename"] = json!(name);
    patch["circle_cut_origin"] =
        json!({"kind":CUT_KIND_SUBSTITUTE,"reason":"no_site_cut_found","item_image":name});
    true
}

/// イベントの競合検査・保存に成功した場合だけ登録する。登録直前にも実体を照合する。
pub(crate) fn register_cut(kind: Kind, payload: &Value, response: &Value, root: &Path) {
    let patch = &response["circle_patch"];
    if patch["circle_cut_origin"]["kind"] != CUT_KIND_SUBSTITUTE {
        return;
    }
    let Some(path) = cut_path(kind, payload, root, text(&patch["circle_cut_filename"])) else {
        return;
    };
    let base = &response["base_circle"];
    let root = DataRoot::new(root.join(text(&payload["project_root"])));
    let store = CircleMasterStore::new(root.circle_master_json(), root.default_cuts_dir());
    if let Ok(mut loaded) = store.load() {
        let _ = store.register_default_cut(
            &mut loaded.master,
            loaded.style,
            &CutRegistration {
                circle_name: &field_text(&base["name"]),
                penname: &field_text(&base["penname"]),
                image_path: &path,
                kind: CUT_KIND_SUBSTITUTE,
            },
            None,
        );
    }
}

pub(crate) fn finish(
    kind: Kind,
    payload: &Value,
    response: &mut Value,
    root: &Path,
) -> Result<bool> {
    // 旧ブリッジの完成済み差分はそのまま保存側へ渡す。
    if !matches!(
        kind,
        Kind::ReprocessCircleFromImage | Kind::ReprocessCircleFromPost
    ) || response.get("_native_result").is_none()
    {
        return Ok(false);
    }
    let target = &payload["_native_reprocess"];
    let base = &target["circle"];
    ensure!(
        base.is_object() && response["status"] == "ok",
        "再処理の対象が不明です"
    );
    let result = response
        .as_object_mut()
        .and_then(|r| r.remove("_native_result"))
        .context("解析結果がありません")?;
    let mut patch = if kind == Kind::ReprocessCircleFromPost {
        let url = required(payload, "post_url")?;
        let patch = post_patch(base, &result, url)?;
        response["tweet_id"] = target["tweet_id"].clone();
        response["post_url"] = json!(url);
        response["image_updated"] = result["image_updated"].clone();
        if !payload["run_id"].is_null() {
            response["run_id"] = payload["run_id"].clone();
        }
        patch
    } else {
        let detected = result["detected_items"]
            .as_array()
            .context("画像解析結果が不正です")?;
        let name = &payload["image_filename"];
        let image = Path::new(required(payload, "image_path")?);
        let patch = json!({
            "items": merge_items(&base["items"], detected, name),
            "item_images":[{"path": name,"source":"local"}],
            "catalog_status": if detected.is_empty() {"no_extractable_items"} else {"confirmed"}
        });
        response["detected_items_count"] = json!(detected.len());
        response["image_filename"] = name.clone();
        response["image_path"] = json!(image.components().collect::<std::path::PathBuf>());
        response["image_updated"] = json!(base["item_images"] != patch["item_images"]);
        patch
    };
    let register = substitute_cut(kind, payload, base, &mut patch, root);
    let mut updated = base.clone();
    for (key, value) in patch.as_object().context("再処理差分がありません")? {
        updated[key] = value.clone();
    }
    response["event_json"] = json!(
        Path::new(required(payload, "event_json")?)
            .components()
            .collect::<std::path::PathBuf>()
    );
    response["circle_index"] = payload["circle_index"].clone();
    response["requested_circle_index"] = payload["circle_index"].clone();
    response["circle_identity"] = target["identity"].clone();
    response["base_circle"] = base.clone();
    response["base_fingerprint"] = target["fingerprint"].clone();
    response["circle_name"] = base.get("name").cloned().unwrap_or(json!(""));
    response["items_count"] = json!(updated["items"].as_array().map_or(0, Vec::len));
    response["circle_patch"] = patch;
    response["updated_circle"] = updated;
    Ok(register)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::{Job, call_bridge, execute, run_job};
    use std::time::Duration;

    #[test]
    fn native_reprocess_cut_checks_actual_file_and_legacy_response() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = root.join("out");
        fs::create_dir(&dir)?;
        fs::write(root.join("outside.png"), b"outside")?;
        fs::write(dir.join("selected.png"), b"selected")?;
        fs::write(dir.join("other.png"), b"other")?;
        let payload = json!({"output_dir":"out","image_path":"out/selected.png"});
        for kind in [
            Kind::ReprocessCircleFromPost,
            Kind::ReprocessCircleFromImage,
        ] {
            assert!(cut_path(kind, &payload, root, "selected.png").is_some());
            assert!(cut_path(kind, &payload, root, "../outside.png").is_none());
            assert!(
                cut_path(
                    kind,
                    &payload,
                    root,
                    &root.join("outside.png").to_string_lossy()
                )
                .is_none()
            );
            #[cfg(unix)]
            {
                let link = dir.join(format!("link-{kind:?}"));
                std::os::unix::fs::symlink(root.join("outside.png"), &link)?;
                assert!(cut_path(kind, &payload, root, &link.to_string_lossy()).is_none());
            }
            let mut legacy = json!({"status":"ok","circle_patch":{"circle_cut_filename":"selected.png","circle_cut_origin":{"kind":CUT_KIND_SUBSTITUTE}}});
            assert!(!finish(kind, &payload, &mut legacy, root)?);
        }
        assert!(cut_path(Kind::ReprocessCircleFromImage, &payload, root, "other.png").is_none());
        Ok(())
    }

    #[test]
    fn native_reprocess_rejects_wrong_target_before_launch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fs::write(
            tmp.path().join("event.json"),
            br#"{"circles":[{"name":"A","hall":1}]}"#,
        )?;
        fs::write(tmp.path().join("local.png"), b"image")?;
        for kind in [
            Kind::ReprocessCircleFromPost,
            Kind::ReprocessCircleFromImage,
        ] {
            let mut payload = json!({
                "event_json":"event.json","circle_index":0,"circle_identity":{"name":" A ","hall":"2"},
                "post_url":"https://x.com/a/status/1","output_dir":".","image_path":"local.png",
                "_native_reprocess":{"circle":{"name":"A","hall":"2"}}
            });
            let failed = prepare(kind, &mut payload, tmp.path())
                .err()
                .context("対象の不一致を検出できません")?;
            assert!(failed.to_string().contains("circle_identity"));
            payload["circle_identity"] = json!({"name":" A ","hall":" 1 ","space":0});
            payload["circle_index"] = json!(-1);
            assert!(prepare(kind, &mut payload, tmp.path()).is_err());
            payload["circle_index"] = json!(0);
            prepare(kind, &mut payload, tmp.path())?;
            assert_eq!(payload["_native_reprocess"]["circle"]["hall"], 1);
        }
        Ok(())
    }

    /// 一時ルートで実物の desktop_bridge を起動。投稿処理と画像推論のみローカルの代役にし、
    /// 旧 CLI と Rust キューが同じ差分を返し、実イベントに触れないことを確かめる。
    #[test]
    fn native_reprocess_real_bridge_matches_standalone() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        // 隣に作る .event.crawl.lock も同じ一時領域の寿命に含める。
        let event_dir = tmp.path().join("event");
        fs::create_dir(&event_dir)?;
        let root = event_dir.as_path();
        let python = std::env::var_os("EAP_TEST_PYTHON")
            .or_else(|| std::env::var_os("LOCAL_CHECK_PYTHON"))
            .map_or_else(|| PathBuf::from("python"), PathBuf::from);
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
        fs::create_dir(root.join("src"))?;
        fs::write(
            root.join("src/__init__.py"),
            format!("__path__.append({})\n", json!(source))
                + r#"
import sys, types
class Processor:
    def __init__(self, config): pass
    async def process_circle_from_post_url(self, circle, post_url, event_name, **kwargs):
        assert event_name == "即売会"
        if post_url.endswith("/404"): return False
        circle.items.append({"name":"新刊"})
        circle.absence_status = None
        circle.existing_only_status = None
        return True
class Analyzer:
    def __init__(self, **kwargs): pass
    def analyze_catalog_items(self, path):
        assert path.read_bytes() == b"image"
        if path.with_name("conflict").exists():
            path.with_name("event.json").write_text('{"circles":[{"name":"変更済み"}]}', encoding="utf-8")
        return [{"name":" 12 ","type":"3","price":0,"note":""},{"name":"新刊"}]
for key, fields in [
    ("src.processors.twitter_post_processor",dict(TwitterPostProcessor=Processor,TwitterConfig=dict)),
    ("src.utils.catalog_image_analyzer",dict(CatalogImageAnalyzer=Analyzer)),
]:
    sys.modules[key] = types.ModuleType(key)
    vars(sys.modules[key]).update(fields)
"#,
        )?;
        let event = json!({"event":{"name":"即売会"},"circles":[{
            "name":"甲","memo":"既存","existing_only_status":"既刊のみ","absence_status":"欠席",
            "hall":1,"items":[{"name":12,"genre":3,"price":800,"note":"保持","checked":1}],
            "拡張":42
        }]});
        let bytes = serde_json::to_vec(&event)?;
        fs::write(root.join("event.json"), &bytes)?;
        fs::write(root.join("local.png"), b"image")?;
        let timeout = Some(Duration::from_secs(30));
        for kind in [
            Kind::ReprocessCircleFromPost,
            Kind::ReprocessCircleFromImage,
        ] {
            let payload = json!({
                "event_json":"event.json","circle_index":0,"circle_identity":{"name":" 甲 ","hall":"1"},
                "project_root":root, "output_dir":".", "image_path":"local.png",
                "post_url":"https://x.com/test/status/123","run_id":"test"
            });
            let name = serde_json::to_value(kind)?;
            let mut actual = execute(
                Job {
                    kind,
                    payload: payload.clone(),
                },
                root,
                &python,
                timeout,
            )?;
            assert!(!root.join("circle_master.json").exists());
            assert!(!root.join("default_cuts").exists());
            let mut standalone = payload.clone();
            standalone["project_root"] = json!(root.join("legacy"));
            let mut legacy = call_bridge(text(&name), &standalone, root, &python, timeout)?;
            for response in [&mut actual, &mut legacy] {
                assert!(response["timestamp"].is_string());
                response["timestamp"] = Value::Null;
            }
            assert_eq!(actual, legacy);
            assert_eq!(actual["items_count"], 2);
            assert_eq!(fs::read(root.join("event.json"))?, bytes);
            if kind == Kind::ReprocessCircleFromImage {
                assert_eq!(actual["circle_patch"]["items"][0]["price"], 0);
                assert_eq!(actual["circle_patch"]["items"][0]["note"], "保持");
                assert_eq!(actual["circle_patch"]["circle_cut_filename"], "local.png");
                let job = || Job {
                    kind,
                    payload: payload.clone(),
                };
                fs::write(root.join("conflict"), b"")?;
                let conflict = run_job(job(), root, &python, timeout)
                    .err()
                    .context("競合を検出できません")?;
                assert!(
                    conflict
                        .to_string()
                        .contains("解析中に対象が変更されました"),
                    "{conflict}"
                );
                assert!(!root.join("circle_master.json").exists());
                assert!(!root.join("default_cuts").exists());
                fs::remove_file(root.join("conflict"))?;
                fs::write(root.join("event.json"), &bytes)?;
                run_job(job(), root, &python, timeout)?;
                let native_master: Value =
                    serde_json::from_slice(&fs::read(root.join("circle_master.json"))?)?;
                let legacy_master: Value =
                    serde_json::from_slice(&fs::read(root.join("legacy/circle_master.json"))?)?;
                assert_eq!(native_master, legacy_master);
                assert_eq!(fs::read(root.join("default_cuts/0000.jpg"))?, b"image");
            } else {
                assert_eq!(
                    actual["circle_patch"]["memo"],
                    "既存\nhttps://x.com/test/status/123"
                );
                let mut failure = payload;
                failure["post_url"] = json!("https://x.com/test/status/404");
                let error = execute(
                    Job {
                        kind,
                        payload: failure,
                    },
                    root,
                    &python,
                    timeout,
                )
                .err()
                .context("更新のない投稿を成功扱いしました")?;
                assert!(
                    error.to_string().contains("反映可能なサークル情報"),
                    "{error}"
                );
            }
        }
        Ok(())
    }
}
