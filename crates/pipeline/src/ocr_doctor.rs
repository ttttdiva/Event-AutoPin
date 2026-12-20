//! GUI の Unlimited OCR 診断。専用環境でしか確かめられない torch のみ起動する。
use anyhow::{Result, ensure};
use eap_core::desktop_config::DesktopConfig;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const CPU_REASON: &str = "baidu/Unlimited-OCR の固定revisionはremote model codeがCUDAを直接要求するためCPU実行できません";

/// DesktopConfig::ocr_payload の全項目が揃う場合、空欄は親環境を引き継がない。
/// 旧キー・部分指定・GUI 外の推論設定は from_mapping に任せる。
fn gui_config(raw: &Value, defaults: &Value) -> Option<Value> {
    let fields = raw.as_object()?;
    if fields.len() != defaults.as_object()?.len() {
        return None;
    }
    let mut config = defaults.clone();
    for (key, field) in config.as_object_mut()? {
        let text = fields.get(key)?.as_str()?;
        if text.trim() != text {
            return None;
        }
        if !text.is_empty() {
            *field = json!(text);
        } else if matches!(key.as_str(), "model_path" | "venv_path" | "hf_home") {
            *field = Value::Null;
        }
    }
    if !matches!(config["device"].as_str()?, "auto" | "cuda" | "cpu")
        || !matches!(config["mode"].as_str()?, "base" | "gundam")
        || !matches!(
            config["strategy"].as_str()?,
            "small_digits" | "gundam_then_base" | "balanced" | "single"
        )
        || ["hf_home", "model_path"]
            .iter()
            .any(|key| config[*key].as_str().is_some_and(|s| s.starts_with('~')))
    {
        return None;
    }
    let extra = json!({
        "prompt": null, "timeout_sec": 900, "max_length": 4096,
        "no_repeat_ngram_size": 35, "ngram_window": 128, "temperature": 0.0,
        "tile_fallback": true, "tile_size": 320, "tile_overlap": 160, "tile_max_count": 160
    });
    for (key, value) in extra.as_object()? {
        if std::env::var_os(format!("UNLIMITED_OCR_{}", key.to_ascii_uppercase()))
            .is_some_and(|v| !v.is_empty())
        {
            return None;
        }
        config[key] = value.clone();
    }
    Some(config)
}

fn nonempty(file: &Path) -> bool {
    file.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn missing_artifacts(dir: &Path) -> Vec<&'static str> {
    if !dir.is_dir() {
        return vec!["directory"];
    }
    let mut missing = Vec::new();
    let config = dir.join("config.json");
    if !nonempty(&config) {
        missing.push("config.json");
    } else {
        match fs::read(config)
            .ok()
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
        {
            Some(Value::Object(_)) => {}
            Some(_) => missing.push("config.json(object)"),
            None => missing.push("config.json(valid JSON)"),
        }
    }
    let weights = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let name = if cfg!(windows) {
                name.to_ascii_lowercase()
            } else {
                name.into_owned()
            };
            [".safetensors", ".bin", ".pt", ".pth"]
                .iter()
                .any(|ext| name.ends_with(ext))
                && nonempty(&entry.path())
        });
    if !weights {
        missing.push("weights");
    }
    if ![
        "tokenizer.json",
        "tokenizer_config.json",
        "tokenizer.model",
        "spiece.model",
        "preprocessor_config.json",
        "processor_config.json",
    ]
    .iter()
    .any(|name| nonempty(&dir.join(name)))
    {
        missing.push("tokenizer/processor");
    }
    missing
}

fn parse_probe(stdout: &[u8]) -> Result<Value> {
    let line = stdout
        .split(|b| *b == b'\n')
        .rev()
        .find(|line| !line.iter().all(u8::is_ascii_whitespace))
        .and_then(|line| line.strip_prefix(b"EAP_TORCH="))
        .ok_or_else(|| anyhow::anyhow!("torchの診断応答がありません"))?;
    let data: Value = serde_json::from_slice(line)?;
    ensure!(
        data["version"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            && data["cuda_available"].is_boolean(),
        "torchの診断応答が不正です"
    );
    Ok(json!({
        "returncode": 0, "version": data["version"],
        "cuda_available": data["cuda_available"], "stderr": ""
    }))
}

fn probe(python: &Path, project: &Path, timeout: Duration) -> Result<Option<Value>> {
    let mut cmd = Command::new(python);
    cmd.current_dir(project).args([
        "-B",
        "-c",
        "import json, torch; print('EAP_TORCH=' + json.dumps(dict(version=torch.__version__, cuda_available=torch.cuda.is_available())))",
    ]);
    let (status, stdout, _) = crate::queue::run_python(cmd, Some(timeout))?;
    if !status.success() {
        return Ok(None);
    }
    parse_probe(&stdout).map(Some)
}

pub(crate) fn diagnose(
    payload: &Value,
    root: &Path,
    timeout: Option<Duration>,
) -> Result<Option<Value>> {
    let start = Instant::now();
    let defaults = DesktopConfig::new("").ocr_payload();
    let Some(config) = gui_config(&payload["ocr_config"], &defaults) else {
        return Ok(None);
    };
    let Some(project) = payload["project_root"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
    else {
        return Ok(None);
    };
    // Python ブリッジの cwd は root。相対指定は表示を変えず、検査時にだけ解決する。
    let root = std::path::absolute(root)?;
    let project: PathBuf = project.components().collect();
    let path = |key: &str, default: &str| {
        config[key]
            .as_str()
            .map(|s| Path::new(s).components().collect::<PathBuf>())
            .unwrap_or_else(|| project.join("temp").join(default))
    };
    let python = path("venv_path", "unlimited_ocr_venv").join(if cfg!(windows) {
        r"Scripts\python.exe"
    } else {
        "bin/python"
    });
    let home = path("hf_home", "hf_cache");
    let model = config["model"].as_str().unwrap_or_default();
    let cache = home
        .join("hub")
        .join(format!("models--{}", model.replace('/', "--")));
    let cache_exists = root.join(&cache).exists();
    let local = config["model_path"]
        .as_str()
        .map(|s| Path::new(s).components().collect::<PathBuf>());
    let mut issues = Vec::new();
    let python_exists = root.join(&python).exists();
    if !python_exists {
        issues.push(format!(
            "専用venvのPythonがありません: {}",
            python.display()
        ));
    }
    let artifacts = if let Some(dir) = &local {
        if root.join(dir).exists() {
            Some(("指定モデルパス", dir.clone()))
        } else {
            issues.push(format!("指定モデルパスがありません: {}", dir.display()));
            None
        }
    } else if !cache_exists {
        issues.push(format!("モデルキャッシュがありません: {}", cache.display()));
        None
    } else {
        let dir = cache
            .join("snapshots")
            .join(config["revision"].as_str().unwrap_or_default());
        if root.join(&dir).is_dir() {
            Some(("モデルsnapshot", dir))
        } else {
            issues.push(format!(
                "指定revisionのモデルsnapshotがありません: {}",
                dir.display()
            ));
            None
        }
    };
    if let Some((label, dir)) = artifacts {
        let missing = missing_artifacts(&root.join(&dir));
        if !missing.is_empty() {
            issues.push(format!(
                "{label}に実ロード用ファイルが不足しています: {} ({})",
                dir.display(),
                missing.join(", ")
            ));
        }
    }
    let mut torch = json!({});
    if python_exists {
        let limit = Duration::from_secs(20);
        let remaining = timeout.map_or(limit, |t| limit.min(t.saturating_sub(start.elapsed())));
        ensure!(!remaining.is_zero(), "OCR診断がタイムアウトしました");
        match probe(&root.join(&python), &project, remaining) {
            Ok(Some(info)) => {
                if config["device"] == "cuda" && info["cuda_available"] != true {
                    issues.push(
                        "device=cuda ですが専用venvでCUDAが利用できません（fail-closed）".into(),
                    );
                }
                torch = info;
            }
            Ok(None) => issues.push("専用venvでtorchをimportできません".into()),
            Err(err) => issues.push(format!("専用venvの診断に失敗しました: {err}")),
        }
    }
    let requires_cuda = match &local {
        Some(dir) => fs::read_to_string(root.join(dir).join("modeling_unlimitedocr.py"))
            .is_ok_and(|code| code.contains(".cuda(") && code.contains("autocast(\"cuda\"")),
        None => config["model"] == defaults["model"] && config["revision"] == defaults["revision"],
    };
    if requires_cuda && config["device"] == "cpu" {
        issues.push(format!("device=cpu: {CPU_REASON}（fail-closed）"));
    } else if requires_cuda && config["device"] == "auto" && torch["cuda_available"] != true {
        issues.push(format!(
            "device=auto でCUDAを検出できません: {CPU_REASON}（fail-closed）"
        ));
    }
    ensure!(
        issues.is_empty(),
        "{}",
        crate::crawl::failure_reason(&json!({"issues": issues}))
    );
    Ok(Some(json!({
        "status": "ok", "job": "unlimited_ocr_doctor", "ready": true, "issues": [],
        "config": config, "python": python, "model_source": local.as_deref().unwrap_or(Path::new(model)),
        "hf_home": home, "model_cache": cache, "model_cache_exists": cache_exists,
        "model_requires_cuda": requires_cuda, "torch": torch,
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_doctor_requires_structured_torch_result() -> Result<()> {
        for invalid in [
            "",
            "True\nFalse",
            "EAP_TORCH={}",
            r#"EAP_TORCH={"version":"","cuda_available":true}"#,
            r#"EAP_TORCH={"version":"test","cuda_available":"True"}"#,
        ] {
            assert!(parse_probe(invalid.as_bytes()).is_err());
        }
        let output = b"True\r\nEAP_TORCH={\"version\":\"test\",\"cuda_available\":false}\r\n";
        assert_eq!(parse_probe(output)?["cuda_available"], false);
        Ok(())
    }

    #[test]
    fn native_doctor_reports_missing_venv_and_local_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut config = DesktopConfig::new("");
        config.unlimited_ocr_model_path = root.join("missing-model").to_string_lossy().into_owned();
        let payload = crate::crawl::ocr_doctor_payload(root, &config.ocr_payload());
        let error = diagnose(&payload, root, None).unwrap_err().to_string();
        assert!(error.contains("専用venvのPythonがありません"));
        assert!(error.contains("指定モデルパスがありません:"));
        assert!(!error.contains("CUDA"));
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let python = std::env::var_os("LOCAL_CHECK_PYTHON")
            .map_or_else(|| PathBuf::from("python"), PathBuf::from);
        let legacy = crate::queue::call_bridge(
            "unlimited_ocr_doctor",
            &payload,
            &repo,
            &python,
            Some(Duration::from_secs(20)),
        )
        .unwrap_err();
        assert_eq!(error, legacy.to_string());
        Ok(())
    }

    #[test]
    fn native_doctor_requires_cuda_for_pinned_revision() -> Result<()> {
        let root = std::env::current_dir()?.join(uuid::Uuid::new_v4().to_string());
        let mut config = DesktopConfig::new("");
        config.unlimited_ocr_device = "cpu".into();
        config.unlimited_ocr_revision.clear();
        let payload = crate::crawl::ocr_doctor_payload(&root, &config.ocr_payload());
        let error = diagnose(&payload, &root, None).unwrap_err().to_string();
        assert!(error.contains("モデルキャッシュがありません"));
        assert!(error.contains("device=cpu"));
        assert!(diagnose(&json!({"ocr_config": {}}), &root, None)?.is_none());
        Ok(())
    }
}
