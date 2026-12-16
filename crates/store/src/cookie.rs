//! X の Cookie（`cookies/` フォルダの Netscape 形式 `.txt`）の簡易確認。
//!
//! 画面には集計だけを返す。ファイル名・Cookie 名・値・ドメイン・パスは返さず、ログにも出さない。
//! ファイルは読み取りだけで、書き込み・削除・移動はしない。検証規則は現行デスクトップ
//! （`validate_netscape_cookie_contents`）と Python 側の `validate_cookie_file_path` に合わせる。
//! 簡易確認はログイン成功を保証しない。

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// 1 ファイルの上限（Python 側と同じ 2MB）。
pub const COOKIE_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// 確認できなかった理由。メッセージにパスや内容は含めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieIssue {
    Missing,
    Directory,
    Unsupported,
    EmptyOrInvalid,
    TooLarge,
    Unreadable,
}

impl CookieIssue {
    pub fn message(self) -> &'static str {
        match self {
            Self::Missing => "Cookieファイルが見つかりません。",
            Self::Directory => "Cookieファイルにフォルダは指定できません。",
            Self::Unsupported => "CookieファイルはNetscape形式の.txtのみ対応しています。",
            Self::EmptyOrInvalid => "CookieファイルはNetscape形式で1件以上のCookieが必要です。",
            Self::TooLarge => "Cookieファイルは最大2MBまでです。",
            Self::Unreadable => "Cookieファイルを読み取れません。",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct FileSummary {
    cookie_count: usize,
    /// 期限切れでなく、値が空でない Cookie の数。
    usable_count: usize,
    x_domain_seen: bool,
    x_auth_ready: bool,
    x_csrf_ready: bool,
}

fn epoch_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

fn is_x_domain(domain: &str) -> bool {
    domain == "x.com"
        || domain.ends_with(".x.com")
        || domain == "twitter.com"
        || domain.ends_with(".twitter.com")
}

fn validate_contents(content: &[u8], now: i64) -> Result<FileSummary, CookieIssue> {
    if content.is_empty() {
        return Err(CookieIssue::EmptyOrInvalid);
    }
    if content.len() as u64 > COOKIE_MAX_BYTES {
        return Err(CookieIssue::TooLarge);
    }
    let text = std::str::from_utf8(content).map_err(|_| CookieIssue::EmptyOrInvalid)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut summary = FileSummary::default();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let trimmed_start = line.trim_start();
        let candidate = if let Some(http_only) = line.strip_prefix("#HttpOnly_") {
            http_only
        } else if trimmed_start.starts_with('#') || trimmed_start.starts_with('$') {
            continue;
        } else {
            line
        };
        let fields: Vec<&str> = candidate.split('\t').collect();
        if fields.len() != 7 {
            return Err(CookieIssue::EmptyOrInvalid);
        }
        let domain = fields[0].trim();
        if domain.is_empty() || domain != fields[0] || domain.chars().any(char::is_whitespace) {
            return Err(CookieIssue::EmptyOrInvalid);
        }
        if !matches!(fields[1], "TRUE" | "FALSE")
            || (fields[1] == "TRUE") != domain.starts_with('.')
        {
            return Err(CookieIssue::EmptyOrInvalid);
        }
        if !fields[2].starts_with('/') || !matches!(fields[3], "TRUE" | "FALSE") {
            return Err(CookieIssue::EmptyOrInvalid);
        }
        let normalized = domain.trim_start_matches('.').to_lowercase();
        if normalized.is_empty()
            || normalized.chars().count() > 253
            || normalized
                .chars()
                .any(|character| character.is_control() || matches!(character, '/' | '\\'))
        {
            return Err(CookieIssue::EmptyOrInvalid);
        }
        // 期限が空のセッション Cookie も、Python の MozillaCookieJar と同じく受け付ける。
        let usable_expiry = if fields[4].is_empty() {
            true
        } else {
            let expiry = fields[4]
                .parse::<i64>()
                .map_err(|_| CookieIssue::EmptyOrInvalid)?;
            expiry > now
        };
        let x_domain = is_x_domain(&normalized);
        summary.x_domain_seen |= x_domain;
        if usable_expiry && !fields[6].trim().is_empty() {
            summary.usable_count += 1;
            if x_domain {
                summary.x_auth_ready |= fields[5] == "auth_token";
                summary.x_csrf_ready |= fields[5] == "ct0";
            }
        }
        summary.cookie_count += 1;
    }
    if summary.cookie_count == 0 {
        return Err(CookieIssue::EmptyOrInvalid);
    }
    Ok(summary)
}

fn validate_file(path: &Path) -> Result<FileSummary, CookieIssue> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(CookieIssue::Missing);
        }
        Err(_) => return Err(CookieIssue::Unreadable),
    };
    if metadata.is_dir() {
        return Err(CookieIssue::Directory);
    }
    if !metadata.is_file() {
        return Err(CookieIssue::Unreadable);
    }
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
    {
        return Err(CookieIssue::Unsupported);
    }
    if metadata.len() == 0 {
        return Err(CookieIssue::EmptyOrInvalid);
    }
    if metadata.len() > COOKIE_MAX_BYTES {
        return Err(CookieIssue::TooLarge);
    }
    let mut content = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(COOKIE_MAX_BYTES + 1).read_to_end(&mut content))
        .map_err(|_| CookieIssue::Unreadable)?;
    validate_contents(&content, epoch_now())
}

/// `cookies/` フォルダの集計。個々のファイルの名前・中身は含まない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CookieDirectoryStatus {
    pub directory_found: bool,
    /// 検出した `.txt` の数。
    pub total: usize,
    /// 形式・記載期限の簡易確認を通った数。
    pub valid: usize,
    pub invalid_format: usize,
    pub expired_or_empty: usize,
    /// X のドメインだが `auth_token` / `ct0` が揃っていない数。
    pub missing_required: usize,
    /// X 用の認証情報が揃っている数。
    pub x_ready: usize,
}

impl CookieDirectoryStatus {
    /// 「正常なファイル数／検出ファイル数」。
    pub fn headline(&self) -> String {
        format!("{}/{}", self.valid, self.total)
    }

    pub fn is_ready(&self) -> bool {
        self.total > 0 && self.valid == self.total
    }

    pub fn detail(&self) -> String {
        if !self.directory_found {
            return "cookiesフォルダがありません。".to_string();
        }
        format!(
            "形式・記載期限の簡易確認済み。X用認証情報が揃っている候補 {}件。形式/読取不良 {}件、期限切れ・空 {}件、X必須項目不足 {}件。ログイン成功を保証するものではありません。",
            self.x_ready, self.invalid_format, self.expired_or_empty, self.missing_required
        )
    }
}

/// `cookies/` の `.txt` を読み取りだけで確認する。フォルダを読めない時だけ `Err`。
pub fn scan_directory(directory: &Path) -> Result<CookieDirectoryStatus, CookieIssue> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CookieDirectoryStatus::default());
        }
        Err(_) => return Err(CookieIssue::Unreadable),
    };
    let mut status = CookieDirectoryStatus {
        directory_found: true,
        ..Default::default()
    };
    for entry in entries {
        let entry = entry.map_err(|_| CookieIssue::Unreadable)?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("txt"))
        {
            continue;
        }
        let file_type = entry.file_type().map_err(|_| CookieIssue::Unreadable)?;
        if file_type.is_dir() {
            continue;
        }
        status.total += 1;
        if !file_type.is_file() {
            status.invalid_format += 1;
            continue;
        }
        match validate_file(&path) {
            Err(_) => status.invalid_format += 1,
            Ok(summary) if summary.usable_count == 0 => status.expired_or_empty += 1,
            Ok(summary)
                if summary.x_domain_seen && !(summary.x_auth_ready && summary.x_csrf_ready) =>
            {
                status.missing_required += 1;
            }
            Ok(summary) => {
                status.valid += 1;
                if summary.x_domain_seen {
                    status.x_ready += 1;
                }
            }
        }
    }
    Ok(status)
}

/// ブラウザの Console で現在のページの Cookie（HttpOnly を除く）を Netscape 形式で保存する
/// コマンド（現行画面の案内と同じ）。Cookie の値を読み取るのは利用者のブラウザだけ。
pub const CONSOLE_COMMAND: &str = r#"(() => {
  const domain = location.hostname;
  const secure = location.protocol === 'https:' ? 'TRUE' : 'FALSE';
  const rows = document.cookie.split(/;\s*/).filter(Boolean).map((pair) => {
    const separator = pair.indexOf('=');
    if (separator < 1) return '';
    const name = pair.slice(0, separator);
    const value = pair.slice(separator + 1);
    return domain + '\tFALSE\t/\t' + secure + '\t\t' + name + '\t' + value;
  }).filter(Boolean);
  if (!rows.length) { window.alert('取得できるCookieが0件です。HttpOnly CookieはConsoleから取得できません。'); return; }
  const blob = new Blob(['# Netscape HTTP Cookie File\n' + rows.join('\n') + '\n'], { type: 'text/plain' });
  const link = document.createElement('a');
  link.href = URL.createObjectURL(blob);
  link.download = 'cookies.txt';
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
})();"#;

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn row(domain: &str, subdomains: &str, expiry: &str, name: &str, value: &str) -> String {
        format!("{domain}\t{subdomains}\t/\tTRUE\t{expiry}\t{name}\t{value}")
    }

    fn x_file(expiry: &str) -> String {
        [
            "# Netscape HTTP Cookie File".to_string(),
            row(".x.com", "TRUE", expiry, "auth_token", "secret-a"),
            format!(
                "#HttpOnly_{}",
                row(".x.com", "TRUE", expiry, "ct0", "secret-b")
            ),
        ]
        .join("\n")
    }

    #[test]
    fn netscape_validation_accepts_session_httponly_and_bom() {
        let summary = validate_contents(x_file("").as_bytes(), NOW).unwrap();
        assert_eq!(summary.cookie_count, 2);
        assert!(summary.x_auth_ready && summary.x_csrf_ready && summary.x_domain_seen);
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(x_file("4102444800").as_bytes());
        assert_eq!(validate_contents(&bom, NOW).unwrap().usable_count, 2);
    }

    #[test]
    fn expired_cookies_are_counted_but_not_usable() {
        let summary = validate_contents(x_file("100").as_bytes(), NOW).unwrap();
        assert_eq!(summary.cookie_count, 2);
        assert_eq!(summary.usable_count, 0);
        assert!(!summary.x_auth_ready);
    }

    #[test]
    fn malformed_rows_are_rejected_without_echoing_content() {
        for bad in [
            "",
            "only\ttwo",
            ".x.com\tFALSE\t/\tTRUE\t\tn\tv", // サブドメインの印とドメインの先頭が食い違う
            "x.com\tTRUE\t/\tTRUE\t\tn\tv",
            ".x.com\tTRUE\tno-slash\tTRUE\t\tn\tv",
            ".x.com\tTRUE\t/\tMAYBE\t\tn\tv",
            ".x.com\tTRUE\t/\tTRUE\tsoon\tn\tv",
            "# only a comment",
        ] {
            assert_eq!(
                validate_contents(bad.as_bytes(), NOW),
                Err(CookieIssue::EmptyOrInvalid),
                "{bad:?}"
            );
        }
        assert_eq!(
            validate_contents(&[0xff, 0xfe, 0x00], NOW),
            Err(CookieIssue::EmptyOrInvalid)
        );
        let large = vec![b'a'; COOKIE_MAX_BYTES as usize + 1];
        assert_eq!(validate_contents(&large, NOW), Err(CookieIssue::TooLarge));
        for issue in [
            CookieIssue::Missing,
            CookieIssue::Directory,
            CookieIssue::Unsupported,
            CookieIssue::EmptyOrInvalid,
            CookieIssue::TooLarge,
            CookieIssue::Unreadable,
        ] {
            assert!(!issue.message().contains("secret"));
        }
    }

    #[test]
    fn directory_scan_returns_only_aggregates_and_never_writes() {
        let dir = tempfile::tempdir().unwrap();
        let cookies = dir.path().join("cookies");
        assert_eq!(
            scan_directory(&cookies).unwrap(),
            CookieDirectoryStatus::default(),
            "フォルダが無い時は未検出"
        );
        fs::create_dir(&cookies).unwrap();
        fs::write(cookies.join("x.com_cookies.txt"), x_file("4102444800")).unwrap();
        fs::write(cookies.join("expired.txt"), x_file("100")).unwrap();
        fs::write(
            cookies.join("partial.txt"),
            format!(
                "# Netscape HTTP Cookie File\n{}",
                row(".x.com", "TRUE", "4102444800", "auth_token", "v")
            ),
        )
        .unwrap();
        fs::write(cookies.join("broken.txt"), "not a cookie file").unwrap();
        fs::write(
            cookies.join("other.txt"),
            format!(
                "# Netscape HTTP Cookie File\n{}",
                row(".example.com", "TRUE", "4102444800", "sid", "v")
            ),
        )
        .unwrap();
        fs::write(cookies.join("note.md"), "ignored").unwrap();
        fs::create_dir(cookies.join("nested.txt")).unwrap();

        let before: Vec<_> = fs::read_dir(&cookies)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let status = scan_directory(&cookies).unwrap();
        assert!(status.directory_found);
        assert_eq!(status.total, 5);
        assert_eq!(status.valid, 2, "x.com と X 以外の正常なファイル");
        assert_eq!(status.x_ready, 1);
        assert_eq!(status.expired_or_empty, 1);
        assert_eq!(status.missing_required, 1);
        assert_eq!(status.invalid_format, 1);
        assert_eq!(status.headline(), "2/5");
        assert!(!status.is_ready());
        let detail = status.detail();
        assert!(detail.contains("ログイン成功を保証するものではありません"));
        assert!(!detail.contains("x.com_cookies"), "ファイル名は出さない");
        assert!(!detail.contains("secret"), "値は出さない");
        let after: Vec<_> = fs::read_dir(&cookies)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            before.len(),
            after.len(),
            "読み取りだけでファイルを増減しない"
        );
    }

    #[test]
    fn console_command_exports_netscape_rows_with_a_header_and_empty_expiry() {
        assert!(CONSOLE_COMMAND.contains("# Netscape HTTP Cookie File"));
        assert!(CONSOLE_COMMAND.contains("HttpOnly"));
        assert!(CONSOLE_COMMAND.contains("cookies.txt"));
    }
}
