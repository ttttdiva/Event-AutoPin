//! `.env`（API キー等）。管理対象のキーだけを更新し、コメント・未知キー・空行・改行形式を
//! 元のバイト列のまま保つ。値はログや `Debug` に出さない。
//!
//! 旧デスクトップ（`main.rs` の `update_env_contents`）の規則をそのまま引き継ぐ。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::atomic::write_atomic;
use crate::error::{StoreError, StoreResult};

/// 画面から管理する 4 つの API キー。
pub const MANAGED_KEYS: [&str; 4] = [
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "ANTHROPIC_API_KEY",
    "XAI_API_KEY",
];

/// EventMonitor CLI の場所など、`.env` が参照先として持つ（管理対象ではない）キー。
pub const EVENT_MONITOR_PATH_KEY: &str = "EVENT_AUTOPIN_EVENT_MONITOR_PATH";

#[derive(Clone, PartialEq, Eq, Default)]
pub struct EnvKeys {
    pub openai_api_key: String,
    pub gemini_api_key: String,
    pub anthropic_api_key: String,
    pub xai_api_key: String,
}

impl std::fmt::Debug for EnvKeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = |value: &str| {
            if value.trim().is_empty() {
                "未設定"
            } else {
                "設定済み"
            }
        };
        formatter
            .debug_struct("EnvKeys")
            .field("openai_api_key", &state(&self.openai_api_key))
            .field("gemini_api_key", &state(&self.gemini_api_key))
            .field("anthropic_api_key", &state(&self.anthropic_api_key))
            .field("xai_api_key", &state(&self.xai_api_key))
            .finish()
    }
}

impl EnvKeys {
    fn values(&self) -> [&str; 4] {
        [
            self.openai_api_key.as_str(),
            self.gemini_api_key.as_str(),
            self.anthropic_api_key.as_str(),
            self.xai_api_key.as_str(),
        ]
    }

    /// 設定済みのキー名（値は返さない）。
    pub fn configured_names(&self) -> Vec<&'static str> {
        MANAGED_KEYS
            .iter()
            .zip(self.values())
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(name, _)| *name)
            .collect()
    }
}

/// 改行（`\n`・`\r\n`・単独の `\r`）を末尾に含めたまま行へ分ける。
pub fn split_env_lines(existing: &str) -> Vec<&str> {
    let bytes = existing.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\n' => {
                index += 1;
                segments.push(&existing[start..index]);
                start = index;
            }
            b'\r' => {
                index += 1;
                if index < bytes.len() && bytes[index] == b'\n' {
                    index += 1;
                }
                segments.push(&existing[start..index]);
                start = index;
            }
            _ => index += 1,
        }
    }
    if start < existing.len() {
        segments.push(&existing[start..]);
    }
    segments
}

fn split_line_ending(segment: &str) -> (&str, &str) {
    if let Some(line) = segment.strip_suffix("\r\n") {
        (line, "\r\n")
    } else if let Some(line) = segment.strip_suffix('\n') {
        (line, "\n")
    } else if let Some(line) = segment.strip_suffix('\r') {
        (line, "\r")
    } else {
        (segment, "")
    }
}

fn unquote(value: &str) -> String {
    let trimmed = value.trim().trim_end_matches(',');
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let last = bytes[trimmed.len() - 1];
        if (bytes[0] == b'"' && last == b'"') || (bytes[0] == b'\'' && last == b'\'') {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    trimmed.to_string()
}

/// 全キーの値（引用符を外したもの）。後ろの重複が前を上書きする。
pub fn parse_env(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for segment in split_env_lines(text) {
        let (line, _) = split_line_ending(segment);
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            values.insert(key.trim().to_string(), unquote(value));
        }
    }
    values
}

/// 管理対象 4 キーの値（旧 `load_env_keys` と同じく、トリムのみで引用符は外さない）。
pub fn load_env_keys(text: &str) -> EnvKeys {
    let mut keys = EnvKeys::default();
    for segment in split_env_lines(text) {
        let (line, _) = split_line_ending(segment);
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim().to_string();
            match key.trim() {
                "OPENAI_API_KEY" => keys.openai_api_key = value,
                "GEMINI_API_KEY" => keys.gemini_api_key = value,
                "ANTHROPIC_API_KEY" => keys.anthropic_api_key = value,
                "XAI_API_KEY" => keys.xai_api_key = value,
                _ => {}
            }
        }
    }
    keys
}

/// 管理対象キーだけを更新した新しい内容。
///
/// - 値が空白だけのキーは、既存の行ごと削除する（空の代入は書き出さない）。
/// - 既存の行は、値が変わらない限り行全体をそのまま残す（空白・インラインコメント・改行形式を保つ）。
/// - 管理対象の重複行は最初の 1 行だけを採用する。
/// - 既存に無かった非空のキーだけを末尾へ足す。
pub fn update_env_contents(existing: &str, keys: &EnvKeys) -> String {
    let values = keys.values();
    let configured = values.map(|value| !value.trim().is_empty());

    // 新しい行にも既存ファイルの改行形式を使う。改行が無いファイルは LF。
    let line_ending = if existing.contains("\r\n") {
        "\r\n"
    } else if existing.contains('\n') {
        "\n"
    } else if existing.contains('\r') {
        "\r"
    } else {
        "\n"
    };

    let mut output = String::with_capacity(existing.len() + 128);
    let mut seen = [false; 4];

    for segment in split_env_lines(existing) {
        let (line, ending) = split_line_ending(segment);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            output.push_str(segment);
            continue;
        }
        let managed_index = line
            .split_once('=')
            .and_then(|(key, _)| MANAGED_KEYS.iter().position(|known| *known == key.trim()));
        let Some(index) = managed_index else {
            output.push_str(segment);
            continue;
        };
        if !configured[index] || seen[index] {
            continue;
        }
        seen[index] = true;
        let existing_value = line
            .split_once('=')
            .map(|(_, value)| value)
            .unwrap_or_default();
        if existing_value == values[index] {
            output.push_str(segment);
        } else {
            output.push_str(MANAGED_KEYS[index]);
            output.push('=');
            output.push_str(values[index]);
            output.push_str(ending);
        }
    }

    for (index, key) in MANAGED_KEYS.iter().enumerate() {
        if !configured[index] || seen[index] {
            continue;
        }
        if !output.is_empty() && !output.ends_with('\n') && !output.ends_with('\r') {
            output.push_str(line_ending);
        }
        output.push_str(key);
        output.push('=');
        output.push_str(values[index]);
        output.push_str(line_ending);
        seen[index] = true;
    }
    output
}

/// 管理対象でない 1 つのキーだけを設定・削除した新しい内容（EventMonitor の場所など）。
///
/// - 値が空白だけなら、そのキーの行をすべて削除する。
/// - 既存の行は、値が変わらない限り行全体をそのまま残す。変わる時は最初の 1 行だけ置き換え、
///   後ろの重複行は削除する。ほかのキー・コメント・空行・改行形式は触らない。
/// - 値の `\` は `/` へ揃える（Windows の Python でそのまま使え、引用符内のエスケープを避ける）。
///   空白や `#` を含む時だけ二重引用符で囲む。
pub fn set_env_value(existing: &str, key: &str, value: &str) -> String {
    let normalized = value.trim().replace('\\', "/");
    let rendered = if normalized.contains([' ', '#', '\t']) {
        format!("\"{normalized}\"")
    } else {
        normalized.clone()
    };
    let line_ending = if existing.contains("\r\n") {
        "\r\n"
    } else if existing.contains('\n') {
        "\n"
    } else if existing.contains('\r') {
        "\r"
    } else {
        "\n"
    };
    let mut output = String::with_capacity(existing.len() + key.len() + rendered.len() + 4);
    let mut written = false;
    for segment in split_env_lines(existing) {
        let (line, ending) = split_line_ending(segment);
        let is_target = !line.trim().starts_with('#')
            && line
                .split_once('=')
                .is_some_and(|(name, _)| name.trim() == key);
        if !is_target {
            output.push_str(segment);
            continue;
        }
        if normalized.is_empty() || written {
            continue;
        }
        written = true;
        let existing_value = line.split_once('=').map(|(_, value)| unquote(value));
        if existing_value.as_deref() == Some(normalized.as_str()) {
            output.push_str(segment);
        } else {
            output.push_str(key);
            output.push('=');
            output.push_str(&rendered);
            output.push_str(ending);
        }
    }
    if !normalized.is_empty() && !written {
        if !output.is_empty() && !output.ends_with('\n') && !output.ends_with('\r') {
            output.push_str(line_ending);
        }
        output.push_str(key);
        output.push('=');
        output.push_str(&rendered);
        output.push_str(line_ending);
    }
    output
}

/// `.env` ファイル。
#[derive(Debug, Clone)]
pub struct EnvFile {
    path: std::path::PathBuf,
}

impl EnvFile {
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn read(&self) -> StoreResult<String> {
        match fs::read(&self.path) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|error| {
                StoreError::Invalid(format!(".env が UTF-8 ではありません: {error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(StoreError::io_at(".env の読み込み", &self.path, error)),
        }
    }

    pub fn load_keys(&self) -> StoreResult<EnvKeys> {
        Ok(load_env_keys(&self.read()?))
    }

    pub fn load_all(&self) -> StoreResult<HashMap<String, String>> {
        Ok(parse_env(&self.read()?))
    }

    /// 管理対象キーを保存する。内容が変わらないときは書き換えない（更新時刻も保つ）。
    pub fn save_keys(&self, keys: &EnvKeys) -> StoreResult<bool> {
        let existing = self.read()?;
        let updated = update_env_contents(&existing, keys);
        if updated == existing {
            return Ok(false);
        }
        write_atomic(&self.path, updated.as_bytes())?;
        Ok(true)
    }

    /// 管理対象でない 1 つのキーを保存する（空なら削除）。内容が変わらないときは書き換えない。
    pub fn save_value(&self, key: &str, value: &str) -> StoreResult<bool> {
        let existing = self.read()?;
        let updated = set_env_value(&existing, key, value);
        if updated == existing {
            return Ok(false);
        }
        write_atomic(&self.path, updated.as_bytes())?;
        Ok(true)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl From<&Path> for EnvFile {
    fn from(path: &Path) -> Self {
        Self::new(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(openai: &str, gemini: &str, anthropic: &str, xai: &str) -> EnvKeys {
        EnvKeys {
            openai_api_key: openai.into(),
            gemini_api_key: gemini.into(),
            anthropic_api_key: anthropic.into(),
            xai_api_key: xai.into(),
        }
    }

    #[test]
    fn absent_file_with_empty_values_stays_empty() {
        assert_eq!(update_env_contents("", &keys("", "", "", "")), "");
    }

    #[test]
    fn clearing_an_assignment_removes_only_that_line() {
        let existing = "# keep this comment\nOPENAI_API_KEY=old-value\nOTHER=value\n";
        assert_eq!(
            update_env_contents(existing, &keys("", "", "", "")),
            "# keep this comment\nOTHER=value\n"
        );
    }

    #[test]
    fn whitespace_only_values_are_not_serialized() {
        let existing = "OPENAI_API_KEY=old\nGEMINI_API_KEY=\t\nXAI_API_KEY=   \n";
        let updated = update_env_contents(existing, &keys(" \t ", "\t", "", "\n"));
        assert_eq!(updated, "");
    }

    #[test]
    fn nonempty_values_are_written_once() {
        let existing = "OPENAI_API_KEY=old\nOPENAI_API_KEY=duplicate\n# marker\n";
        let updated = update_env_contents(existing, &keys("  new-value  ", "", "", ""));
        assert_eq!(updated.matches("OPENAI_API_KEY=").count(), 1);
        assert!(updated.contains("OPENAI_API_KEY=  new-value  \n"));
        assert!(updated.contains("# marker\n"));
    }

    #[test]
    fn unchanged_values_keep_original_bytes_including_crlf() {
        let existing = "# heading\r\nOTHER = keep-me\r\nOPENAI_API_KEY =  old-value  \r\n";
        assert_eq!(
            update_env_contents(existing, &keys("  old-value  ", "", "", "")),
            existing
        );
        assert_eq!(
            update_env_contents(
                "OPENAI_API_KEY= old-value \n",
                &keys("old-value", "", "", "")
            ),
            "OPENAI_API_KEY=old-value\n"
        );
    }

    #[test]
    fn lone_cr_files_are_handled_line_by_line() {
        assert_eq!(
            update_env_contents(
                "# heading\rUNKNOWN=keep\rOPENAI_API_KEY=old\r",
                &keys("new", "", "", "")
            ),
            "# heading\rUNKNOWN=keep\rOPENAI_API_KEY=new\r"
        );
        assert_eq!(
            update_env_contents(
                "# heading\rOPENAI_API_KEY=old\rUNKNOWN=keep\r",
                &keys("", "", "", "")
            ),
            "# heading\rUNKNOWN=keep\r"
        );
        let configured = keys("new", "new-gemini", "", "");
        let first = update_env_contents("# heading\rUNKNOWN=keep\r", &configured);
        assert_eq!(update_env_contents(&first, &configured), first);
    }

    #[test]
    fn new_keys_are_appended_with_the_files_line_ending() {
        assert_eq!(
            update_env_contents("A=1\r\nB=2", &keys("x", "", "", "")),
            "A=1\r\nB=2\r\nOPENAI_API_KEY=x\r\n"
        );
        assert_eq!(
            update_env_contents("", &keys("", "g", "", "")),
            "GEMINI_API_KEY=g\n"
        );
    }

    #[test]
    fn repeated_saves_are_idempotent() {
        let existing = "# heading\nOTHER=keep\n";
        let configured = keys("new-openai", "new-gemini", "", "");
        let first = update_env_contents(existing, &configured);
        assert_eq!(update_env_contents(&first, &configured), first);
    }

    #[test]
    fn file_round_trip_does_not_touch_unrelated_lines_or_expose_values() {
        let dir = tempfile::tempdir().unwrap();
        let file = EnvFile::new(dir.path().join(".env"));
        fs::write(
            file.path(),
            "# heading\rOPENAI_API_KEY=old\rEVENT_AUTOPIN_EVENT_MONITOR_PATH=\"fixture/monitor\"\rGEMINI_API_KEY=\r",
        )
        .unwrap();
        let loaded = file.load_keys().unwrap();
        assert_eq!(loaded.openai_api_key, "old");
        assert_eq!(loaded.gemini_api_key, "");
        assert_eq!(loaded.configured_names(), ["OPENAI_API_KEY"]);
        assert_eq!(
            file.load_all()
                .unwrap()
                .get(EVENT_MONITOR_PATH_KEY)
                .map(String::as_str),
            Some("fixture/monitor")
        );
        assert!(!format!("{loaded:?}").contains("old"));

        assert!(file.save_keys(&keys("new", "", "", "")).unwrap());
        assert_eq!(
            fs::read_to_string(file.path()).unwrap(),
            "# heading\rOPENAI_API_KEY=new\rEVENT_AUTOPIN_EVENT_MONITOR_PATH=\"fixture/monitor\"\r"
        );
        // 変更が無ければ書き換えない。
        assert!(!file.save_keys(&keys("new", "", "", "")).unwrap());
    }

    #[test]
    fn set_env_value_adds_replaces_and_removes_only_the_target_key() {
        let key = EVENT_MONITOR_PATH_KEY;
        // 追加: 他のキー・コメントはそのまま、改行形式は既存に合わせる。
        let added = set_env_value(
            "# memo\r\nOPENAI_API_KEY=a\r\n",
            key,
            "fixture\\EventMonitor",
        );
        assert_eq!(
            added,
            "# memo\r\nOPENAI_API_KEY=a\r\nEVENT_AUTOPIN_EVENT_MONITOR_PATH=fixture/EventMonitor\r\n"
        );
        // 同じ値なら行を一切変えない（空白・引用符を含めてそのまま）。
        let same = "A=1\nEVENT_AUTOPIN_EVENT_MONITOR_PATH = \"fixture/monitor\"  \nB=2\n";
        assert_eq!(set_env_value(same, key, "fixture/monitor"), same);
        // 置換: 最初の 1 行だけ書き換え、重複は消す。
        let dup =
            "EVENT_AUTOPIN_EVENT_MONITOR_PATH=old\nX=1\nEVENT_AUTOPIN_EVENT_MONITOR_PATH=older\n";
        assert_eq!(
            set_env_value(dup, key, "fixture/new"),
            "EVENT_AUTOPIN_EVENT_MONITOR_PATH=fixture/new\nX=1\n"
        );
        // 空白を含む値は引用符で囲む。
        assert_eq!(
            set_env_value("", key, "fixture/My Tools/monitor"),
            "EVENT_AUTOPIN_EVENT_MONITOR_PATH=\"fixture/My Tools/monitor\"\n"
        );
        // 削除: 該当行だけが消える。コメント内の同名は残る。
        let removed = set_env_value(
            "# EVENT_AUTOPIN_EVENT_MONITOR_PATH=comment\nEVENT_AUTOPIN_EVENT_MONITOR_PATH=x\nY=2\n",
            key,
            "  ",
        );
        assert_eq!(removed, "# EVENT_AUTOPIN_EVENT_MONITOR_PATH=comment\nY=2\n");
        assert_eq!(set_env_value("", key, ""), "");
    }

    #[test]
    fn save_value_leaves_api_keys_and_skips_unchanged_writes() {
        let dir = tempfile::tempdir().unwrap();
        let file = EnvFile::new(dir.path().join(".env"));
        fs::write(file.path(), "OPENAI_API_KEY=sk-test\n").unwrap();
        assert!(
            file.save_value(EVENT_MONITOR_PATH_KEY, "fixture/monitor")
                .unwrap()
        );
        assert!(
            !file
                .save_value(EVENT_MONITOR_PATH_KEY, "fixture/monitor")
                .unwrap()
        );
        let all = file.load_all().unwrap();
        assert_eq!(all[EVENT_MONITOR_PATH_KEY], "fixture/monitor");
        assert_eq!(all["OPENAI_API_KEY"], "sk-test");
        assert!(file.save_value(EVENT_MONITOR_PATH_KEY, "").unwrap());
        assert_eq!(
            fs::read_to_string(file.path()).unwrap(),
            "OPENAI_API_KEY=sk-test\n"
        );
    }

    #[test]
    fn missing_file_loads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = EnvFile::new(dir.path().join(".env"));
        assert_eq!(file.load_keys().unwrap(), EnvKeys::default());
        // 空の内容を保存しても、無かったファイルは作らない。
        assert!(!file.save_keys(&keys("", "", "", "")).unwrap());
        assert!(!file.path().exists());
    }
}
