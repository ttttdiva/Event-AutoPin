//! X 抽出は専用 CLI を直接起動する。イベントの更新とログインは CLI 側の一回だけ。
use crate::queue::run_python;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{path::Path, process::Command, time::Duration};

pub(crate) fn execute(
    payload: &Value,
    root: &Path,
    python: &Path,
    timeout: Option<Duration>,
) -> Result<Value> {
    // 旧キューには Python の真偽値変換を前提にした "true" や 1 が残り得る。
    // 子プロセスを起動する前に経路を一つに決め、失敗時には再送しない。
    if !matches!(payload["backup"], Value::Bool(_) | Value::Null)
        || ["project_root", "output_dir", "event_date", "event_file"]
            .iter()
            .any(|k| !matches!(payload[*k], Value::String(_) | Value::Null))
    {
        return crate::queue::call_bridge(
            "extract_twitter_catalogs",
            payload,
            root,
            python,
            timeout,
        );
    }
    let required = |key: &str| -> Result<String> {
        match payload[key].as_str() {
            Some(s) if !s.is_empty() => Ok(s.to_owned()),
            _ => bail!("Pythonジョブ失敗: ValueError: Missing required payload field: {key}"),
        }
    };
    let mut args = vec![
        "-m".into(),
        "src.commands.extract_twitter_catalogs".into(),
        required("event_file")?,
        "--event-date".into(),
        required("event_date")?,
    ];
    for (key, flag) in [
        ("output_dir", "--output-dir"),
        ("days_before", "--days-before"),
        ("days_after", "--days-after"),
    ] {
        let value = &payload[key];
        if value.is_null() {
            continue;
        }
        let arg = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        if !arg.trim().is_empty() {
            args.extend([flag.to_owned(), arg]);
        }
    }
    if payload["backup"] == true {
        args.push("--backup".into());
    }
    let mut cmd = Command::new(python);
    cmd.args(&args)
        .current_dir(root.join(payload["project_root"].as_str().unwrap_or_default()))
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONDONTWRITEBYTECODE", "1");
    let (status, stdout, stderr) = run_python(cmd, timeout)?;
    if !status.success() {
        // 出力にはアカウント情報が含まれ得る。キュー履歴には終了コードだけを残す。
        bail!(
            "Pythonジョブ失敗: 終了コード {}",
            status.code().unwrap_or(-1)
        );
    }
    args.insert(0, python.to_string_lossy().into_owned());
    let text = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    };
    Ok(json!({
        "status": "ok", "job": "extract_twitter_catalogs",
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "returncode": 0, "command": args, "cwd": payload["project_root"],
        "stdout": text(&stdout), "stderr": text(&stderr),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::{Job, Kind, call_bridge, execute};
    use std::{fs, path::PathBuf};

    #[test]
    fn native_extract_matches_bridge_and_does_not_retry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let commands = root.join("src/commands");
        fs::create_dir_all(&commands)?;
        fs::write(root.join("src/__init__.py"), "")?;
        fs::write(commands.join("__init__.py"), "")?;
        fs::write(
            commands.join("extract_twitter_catalogs.py"),
            r#"
import pathlib, sys
with pathlib.Path("calls").open("a") as log:
    log.write("x")
print("合成出力")
print("診断", file=sys.stderr)
sys.exit(2 if "fail" in sys.argv else 0)
"#,
        )?;
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let python = std::env::var_os("LOCAL_CHECK_PYTHON")
            .map_or_else(|| PathBuf::from("python"), PathBuf::from);
        let mut payload = json!({
            "project_root":root, "event_file":"合成 イベント/event.json", "event_date":"2099-05-01",
            "output_dir":"出力 1", "days_before":0, "days_after":7, "backup":true,
        });
        let expected = call_bridge("extract_twitter_catalogs", &payload, &repo, &python, None)?;
        let run = |payload: Value| {
            execute(
                Job {
                    kind: Kind::ExtractTwitterCatalogs,
                    payload,
                },
                &repo,
                &python,
                Some(Duration::from_secs(30)),
            )
        };
        let result = run(payload.clone())?;
        payload["backup"] = json!(1);
        let legacy = run(payload.clone())?;
        assert_eq!(legacy["command"], expected["command"]);
        payload["backup"] = json!(false);
        for key in ["status", "job", "returncode", "cwd", "stdout", "stderr"] {
            assert_eq!(result[key], expected[key]);
        }
        assert_eq!(
            result["command"].as_array().map(|a| &a[1..]),
            expected["command"].as_array().map(|a| &a[1..])
        );
        payload["event_file"] = json!("fail");
        assert!(run(payload).is_err_and(|e| e.to_string().contains("終了コード 2")));
        assert_eq!(fs::read_to_string(root.join("calls"))?, "xxxx");
        Ok(())
    }
}
