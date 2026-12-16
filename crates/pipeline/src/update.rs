//! 自己更新。公開リポジトリの `latest.json`（`desktop.version` / `url` / `notes`）を確認し、新しい
//! `EventAutoPin.exe` を `<exe>.new` へ取得して、アプリ終了後に差し替える。旧版（Tauri 0.1.54）と同じ
//! 資産名・タグ規則・`latest.json` を使うので、旧版の端末からも新版へ更新できる。
//!
//! 通信は Windows 標準の `curl.exe`（TLS は OS のもの）で行い、HTTP クライアントの依存を増やさない。
//! 取得先は公開リポジトリのリリース資産に限り、取得した実行ファイルは PE 形式であることと最小サイズを
//! 確かめてから差し替え対象にする（途中で切れたファイルを適用しない）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

pub const LATEST_URL: &str =
    "https://raw.githubusercontent.com/ttttdiva/Event-AutoPin/main/latest.json";
/// 実行ファイルの取得を許す URL の接頭辞（公開リポジトリのリリース資産だけ）。
pub const DOWNLOAD_PREFIX: &str = "https://github.com/ttttdiva/Event-AutoPin/releases/";
/// これより小さい実行ファイルは壊れているとみなす。
const MIN_EXE_BYTES: u64 = 1024 * 1024;
const MAX_LATEST_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub url: String,
    pub notes: String,
    pub available: bool,
}

#[derive(Deserialize)]
struct LatestJson {
    desktop: DesktopEntry,
}

#[derive(Deserialize, Default)]
struct DesktopEntry {
    #[serde(default)]
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    notes: String,
}

fn parse_version(text: &str) -> Option<[u64; 3]> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next().unwrap_or(core);
    let mut parts = core.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        match parts.next() {
            Some(part) => *slot = part.trim().parse().ok()?,
            None => break,
        }
    }
    Some(out)
}

/// `latest` が `current` より新しいか。読めない版は更新なし（誤って更新を促さない）。
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_version(current), parse_version(latest)) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

/// 取得先として許す URL か。
pub fn validate_download_url(url: &str) -> Result<()> {
    ensure!(
        url.starts_with(DOWNLOAD_PREFIX)
            && !url.contains(['\r', '\n', ' ', '"', '\''])
            && !url.contains("/../"),
        "更新ファイルの取得先が公開リポジトリのリリースではありません"
    );
    Ok(())
}

/// `latest.json` の本文から更新情報を作る。
pub fn parse_latest(json: &[u8], current: &str) -> Result<UpdateInfo> {
    ensure!(json.len() <= MAX_LATEST_BYTES, "latest.json が大きすぎます");
    let latest: LatestJson = serde_json::from_slice(json).context("latest.json を読めません")?;
    let desktop = latest.desktop;
    let available = !desktop.url.is_empty() && is_newer_version(current, &desktop.version);
    Ok(UpdateInfo {
        current: current.to_string(),
        latest: desktop.version,
        url: desktop.url,
        notes: desktop
            .notes
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(600)
            .collect(),
        available,
    })
}

fn curl_path() -> PathBuf {
    let system = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("curl.exe"))
        .filter(|path| path.is_file());
    system.unwrap_or_else(|| PathBuf::from("curl.exe"))
}

fn curl(args: &[&str]) -> Command {
    let mut command = Command::new(curl_path());
    command.args(["--silent", "--show-error", "--fail", "--location"]);
    command.args(["--proto", "=https", "--proto-redir", "=https"]);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    let output = curl(&["--max-time", "15", url])
        .output()
        .context("curl.exe を起動できません")?;
    ensure!(
        output.status.success(),
        "更新情報を取得できませんでした（{}）",
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .next()
            .unwrap_or("通信エラー")
            .chars()
            .take(120)
            .collect::<String>()
    );
    Ok(output.stdout)
}

/// 更新の有無を確認する（`latest.json` の取得 1 回）。
pub fn check(current: &str) -> Result<UpdateInfo> {
    check_with(current, fetch)
}

/// 取得手段を差し替えられる版（試験用）。
pub fn check_with(current: &str, get: impl FnOnce(&str) -> Result<Vec<u8>>) -> Result<UpdateInfo> {
    parse_latest(&get(LATEST_URL)?, current)
}

/// `<exe>.new`（適用待ちの実行ファイル）。
pub fn pending_path(exe: &Path) -> PathBuf {
    exe.with_extension("exe.new")
}

/// 実行ファイルとして使える内容か（PE 形式の先頭と最小サイズ）。
pub fn looks_like_executable(path: &Path) -> Result<()> {
    let size = std::fs::metadata(path)?.len();
    ensure!(
        size >= MIN_EXE_BYTES,
        "取得したファイルが小さすぎます（{size} バイト）"
    );
    let mut head = [0u8; 2];
    std::io::Read::read_exact(&mut std::fs::File::open(path)?, &mut head)?;
    ensure!(
        &head == b"MZ",
        "取得したファイルが実行ファイルではありません"
    );
    Ok(())
}

/// 更新ファイルを `<exe>.new` へ取得する。途中のファイルは `.part` に置き、検証後に公開する。
/// 適用はしない（呼び出し側が利用者の確認後に `apply` を呼ぶ）。
pub fn download(url: &str, exe: &Path) -> Result<PathBuf> {
    validate_download_url(url)?;
    let target = pending_path(exe);
    let part = target.with_extension("new.part");
    let output = curl(&[
        "--max-time",
        "600",
        "--output",
        &part.to_string_lossy(),
        url,
    ])
    .output()
    .context("curl.exe を起動できません")?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&part);
        bail!(
            "更新ファイルを取得できませんでした（{}）",
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or("通信エラー")
                .chars()
                .take(120)
                .collect::<String>()
        );
    }
    if let Err(error) = looks_like_executable(&part) {
        let _ = std::fs::remove_file(&part);
        return Err(error);
    }
    if target.exists() {
        std::fs::remove_file(&target)?;
    }
    std::fs::rename(&part, &target)?;
    Ok(target)
}

fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// 差し替えスクリプト。アプリの終了を待ち、旧実行ファイルを `.bak` へ退避して新しいものへ置き換え、
/// 失敗したら元へ戻して、成功したら起動し直す。
pub fn apply_script(exe: &Path, pid: u32) -> String {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "EventAutoPin.exe".into());
    format!(
        r#"# Event AutoPin 自動更新スクリプト
$ErrorActionPreference = "Stop"
$exeDir = {dir}
$exeName = {name}
$exePath = Join-Path $exeDir $exeName
$newPath = Join-Path $exeDir ($exeName + ".new")
$bakName = $exeName + ".bak"
$bakPath = Join-Path $exeDir $bakName
$targetPid = {pid}

# 旧プロセスの終了を待つ（最大 30 秒）
$waited = 0
while ($waited -lt 30) {{
    $p = Get-Process -Id $targetPid -ErrorAction SilentlyContinue
    if (-not $p) {{ break }}
    Start-Sleep -Milliseconds 500
    $waited += 0.5
}}
Start-Sleep -Seconds 1

if (Test-Path $bakPath) {{ Remove-Item $bakPath -Force }}
try {{
    Rename-Item -Path $exePath -NewName $bakName -Force
}} catch {{
    exit 1
}}
try {{
    Rename-Item -Path $newPath -NewName $exeName -Force
}} catch {{
    Rename-Item -Path $bakPath -NewName $exeName -Force
    exit 1
}}
Start-Sleep -Seconds 1
Start-Process -FilePath $exePath
"#,
        dir = ps_quote(&dir.to_string_lossy()),
        name = ps_quote(&name),
    )
}

/// 差し替えスクリプトを書いて、非表示で起動する。呼び出し側はこの後すぐにアプリを終了すること。
pub fn apply(exe: &Path) -> Result<()> {
    let pending = pending_path(exe);
    ensure!(pending.is_file(), "適用待ちの更新ファイルがありません");
    looks_like_executable(&pending)?;
    let dir = exe.parent().context("実行ファイルの場所を取得できません")?;
    let script = dir.join("_update.ps1");
    let mut file = std::fs::File::create(&script)?;
    file.write_all(apply_script(exe, std::process::id()).as_bytes())?;
    drop(file);
    let mut command = Command::new("powershell");
    command.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ]);
    command.arg(&script);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.spawn().context("更新スクリプトを起動できません")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions_are_detected_numerically_not_textually() {
        assert!(is_newer_version("0.1.54", "0.1.55"));
        assert!(is_newer_version("0.1.9", "0.1.10"));
        assert!(is_newer_version("0.1.54", "v0.2.0"));
        assert!(!is_newer_version("0.1.55", "0.1.55"));
        assert!(!is_newer_version("0.2.0", "0.1.99"));
        assert!(
            is_newer_version("0.1.54", "0.1.55-beta.1"),
            "接尾辞は無視して数値で比べる"
        );
        // 読めない版は更新なし。
        assert!(!is_newer_version("0.1.54", ""));
        assert!(!is_newer_version("0.1.54", "latest"));
        assert!(!is_newer_version("x", "0.1.55"));
    }

    #[test]
    fn latest_json_gives_update_info_and_ignores_other_platform_entries() {
        let json = r#"{"desktop":{"version":"0.1.55","url":"https://github.com/ttttdiva/Event-AutoPin/releases/download/desktop-v0.1.55/EventAutoPin.exe","notes":"修正\n追加\u0007","date":"2026-12-15"},"mobile":{"version":"9.9.9","url":"x"}}"#
            .as_bytes();
        let info = parse_latest(json, "0.1.54").unwrap();
        assert!(info.available);
        assert_eq!(info.latest, "0.1.55");
        assert_eq!(info.notes, "修正\n追加");
        let same = parse_latest(json, "0.1.55").unwrap();
        assert!(!same.available);
        // URL が空なら、版が新しくても更新なし。
        let no_url =
            parse_latest(br#"{"desktop":{"version":"0.2.0","url":""}}"#, "0.1.54").unwrap();
        assert!(!no_url.available);
        assert!(parse_latest(b"not json", "0.1.54").is_err());
        assert!(parse_latest(br#"{"mobile":{}}"#, "0.1.54").is_err());
        assert!(parse_latest(&vec![b' '; MAX_LATEST_BYTES + 1], "0.1.54").is_err());
    }

    #[test]
    fn the_check_fetches_only_the_public_latest_json() {
        let mut asked = Vec::new();
        let info = check_with("0.1.54", |url| {
            asked.push(url.to_string());
            Ok(br#"{"desktop":{"version":"0.1.54","url":"https://github.com/ttttdiva/Event-AutoPin/releases/x"}}"#.to_vec())
        })
        .unwrap();
        assert_eq!(asked, [LATEST_URL]);
        assert!(!info.available);
        assert!(check_with("0.1.54", |_| bail!("offline")).is_err());
    }

    #[test]
    fn downloads_are_limited_to_the_public_release_assets() {
        let ok = format!("{DOWNLOAD_PREFIX}download/desktop-v0.1.55/EventAutoPin.exe");
        assert!(validate_download_url(&ok).is_ok());
        for bad in [
            "http://github.com/ttttdiva/Event-AutoPin/releases/x",
            "https://github.com/other/repo/releases/x",
            "https://evil.example/ttttdiva/Event-AutoPin/releases/",
            "https://github.com/ttttdiva/Event-AutoPin/releases/../../evil",
            "https://github.com/ttttdiva/Event-AutoPin/releases/a b",
            "https://github.com/ttttdiva/Event-AutoPin/releases/a\"b",
            "file:///fixture/x.exe",
            "",
        ] {
            assert!(validate_download_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_truncated_or_non_executable_download_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.exe");
        std::fs::write(&small, b"MZ").unwrap();
        assert!(looks_like_executable(&small).is_err());
        let text = dir.path().join("text.exe");
        std::fs::write(&text, vec![b'a'; MIN_EXE_BYTES as usize]).unwrap();
        assert!(looks_like_executable(&text).is_err());
        let good = dir.path().join("good.exe");
        let mut body = vec![0u8; MIN_EXE_BYTES as usize];
        body[..2].copy_from_slice(b"MZ");
        std::fs::write(&good, body).unwrap();
        assert!(looks_like_executable(&good).is_ok());
    }

    #[test]
    fn the_apply_script_waits_for_the_process_and_rolls_back_quoting_paths_safely() {
        let exe = Path::new(concat!("C:", r"\fixture\o'brien\App\EventAutoPin.exe"));
        let script = apply_script(exe, 4242);
        assert!(script.contains("$targetPid = 4242"));
        assert!(
            !script.contains("$pid"),
            "$PID は読み取り専用で代入できない"
        );
        assert!(
            script.contains(concat!("'C:", r"\fixture\o''brien\App'")),
            "単一引用符は二重にして文字列を抜けさせない"
        );
        assert!(script.contains("'EventAutoPin.exe'"));
        assert!(
            script.contains("Rename-Item -Path $bakPath -NewName $exeName"),
            "失敗時は元へ戻す"
        );
        assert!(script.contains("Start-Process -FilePath $exePath"));
        assert_eq!(
            pending_path(exe),
            Path::new(concat!("C:", r"\fixture\o'brien\App\EventAutoPin.exe.new"))
        );
    }

    #[test]
    fn applying_without_a_pending_file_fails_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("EventAutoPin.exe");
        std::fs::write(&exe, b"current").unwrap();
        assert!(apply(&exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"current");
        assert!(!dir.path().join("_update.ps1").exists());
    }
}
