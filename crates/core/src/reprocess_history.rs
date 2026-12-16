//! X URL 再処理の履歴（`logs/eventtrail_studio.log` の `REPROCESS_HISTORY` 行）。
//!
//! 現行デスクトップと同じ形式で、既存のログ・過去の履歴をそのまま読める。1 行は
//! `[<epoch秒>] REPROCESS_HISTORY {json}`。json は `id` / `state` / `name` / `row` / `event` / `url`
//! （と任意の `identity`）。表示は検証済みの投稿 URL だけを出し、壊れた行や別のログは読み飛ばす。

use serde_json::{Map, Value, json};

/// 履歴の状態。表記は既存ログと同じ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReprocessState {
    Accepted,
    Running,
    Succeeded,
    Failed,
}

impl ReprocessState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Accepted => "受付",
            Self::Running => "処理中",
            Self::Succeeded => "成功",
            Self::Failed => "失敗",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        [Self::Accepted, Self::Running, Self::Succeeded, Self::Failed]
            .into_iter()
            .find(|state| state.label() == label)
    }
}

/// 履歴の 1 件。
#[derive(Debug, Clone, PartialEq)]
pub struct ReprocessRecord {
    pub id: String,
    pub state: ReprocessState,
    pub name: String,
    /// 一覧での行（1 始まり）。
    pub row: i64,
    pub event: String,
    pub url: String,
    pub identity: Option<Value>,
}

/// X の投稿 URL を正規化する。`x.com` / `twitter.com`（`www.` 付きも）の
/// `/<ユーザー>/status/<数字>` だけを受け付け、`https://x.com/<ユーザー>/status/<数字>` に揃える。
pub fn safe_post_url(input: &str) -> Option<String> {
    let input = input.trim();
    let rest = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "x.com" | "twitter.com" | "www.x.com" | "www.twitter.com"
    ) {
        return None;
    }
    // クエリ・フラグメントは落とす（投稿の特定には不要）。
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let path = path.trim_end_matches('/');
    let mut parts = path.split('/');
    let user = parts.next()?;
    let kind = parts.next()?;
    let id = parts.next()?;
    if parts.next().is_some() || !matches!(kind, "status" | "statuses") {
        return None;
    }
    let user_ok = (1..=15).contains(&user.len())
        && user
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !user_ok || id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(format!("https://x.com/{user}/status/{id}"))
}

impl ReprocessRecord {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), json!(self.id));
        map.insert("state".into(), json!(self.state.label()));
        map.insert("name".into(), json!(self.name));
        map.insert("row".into(), json!(self.row));
        if let Some(identity) = &self.identity {
            map.insert("identity".into(), identity.clone());
        }
        map.insert("event".into(), json!(self.event));
        map.insert("url".into(), json!(self.url));
        Value::Object(map)
    }

    /// ログ 1 行（改行なし）。
    pub fn log_line(&self, at: i64) -> String {
        format!("[{at}] REPROCESS_HISTORY {}", self.to_json())
    }
}

/// 読み取った履歴 1 件。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub at: i64,
    pub record: ReprocessRecord,
}

impl HistoryEntry {
    /// 表示用の 1 行。状態・名前・行・URL・実行 ID を必ず含める。
    pub fn display(&self, timestamp: &str) -> String {
        let record = &self.record;
        let identity = record
            .identity
            .as_ref()
            .filter(|value| value.is_object())
            .map(Value::to_string)
            .unwrap_or_default();
        format!(
            "{timestamp} {} / {}（行 {}） / {} / {} / {} / {identity}",
            record.state.label(),
            record.name,
            record.row,
            record.url,
            record.id,
            record.event,
        )
    }
}

/// ログの本文から履歴を読む。壊れた行・別のログ・検証できない URL の行は読み飛ばす。
pub fn parse_history(text: &str) -> Vec<HistoryEntry> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix('[')?;
            let (epoch, rest) = rest.split_once("] REPROCESS_HISTORY ")?;
            let at: i64 = epoch.parse().ok()?;
            let value: Value = serde_json::from_str(rest.trim()).ok()?;
            let object = value.as_object()?;
            let url = safe_post_url(object.get("url")?.as_str()?)?;
            Some(HistoryEntry {
                at,
                record: ReprocessRecord {
                    id: object.get("id")?.as_str()?.to_string(),
                    state: ReprocessState::from_label(object.get("state")?.as_str()?)?,
                    name: object.get("name")?.as_str()?.to_string(),
                    row: object.get("row")?.as_i64()?,
                    event: object
                        .get("event")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    url,
                    identity: object.get("identity").filter(|v| v.is_object()).cloned(),
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(state: ReprocessState) -> ReprocessRecord {
        ReprocessRecord {
            id: "0123456789abcdef0123456789abcdef".into(),
            state,
            name: "サークル一".into(),
            row: 1,
            event: "qa-escape".into(),
            url: "https://x.com/first/status/123".into(),
            identity: Some(json!({"name": "サークル一", "space": "01"})),
        }
    }

    #[test]
    fn post_urls_are_normalized_and_everything_else_is_rejected() {
        assert_eq!(
            safe_post_url("https://twitter.com/abc_1/status/12345?s=20#x").as_deref(),
            Some("https://x.com/abc_1/status/12345")
        );
        assert_eq!(
            safe_post_url(" http://www.x.com/abc/statuses/9/ ").as_deref(),
            Some("https://x.com/abc/status/9")
        );
        for bad in [
            "",
            "javascript:alert(1)",
            "https://evil.example/abc/status/1",
            "https://x.com.evil.example/abc/status/1",
            "https://x.com/abc/status/",
            "https://x.com/abc/status/12a",
            "https://x.com/abc/likes/12",
            "https://x.com/abc/status/12/photo/1",
            "https://x.com/abcdefghijklmnop/status/1",
            "https://x.com/a-b/status/1",
            "ftp://x.com/abc/status/1",
        ] {
            assert_eq!(safe_post_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn history_round_trips_through_the_legacy_log_format() {
        let accepted = record(ReprocessState::Accepted);
        let line = accepted.log_line(1_700_000_000);
        assert!(line.starts_with("[1700000000] REPROCESS_HISTORY {"));
        let text = format!(
            "{line}\n{}\nunrelated log line\n",
            record(ReprocessState::Succeeded).log_line(1_700_000_001)
        );
        let entries = parse_history(&text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].record, accepted);
        assert_eq!(entries[1].record.state, ReprocessState::Succeeded);
        assert_eq!(entries[1].at, 1_700_000_001);
    }

    #[test]
    fn displayed_lines_carry_state_name_row_url_and_run_id() {
        let entry = HistoryEntry {
            at: 1,
            record: record(ReprocessState::Failed),
        };
        let line = entry.display("2026-12-15 09:00:00");
        for expected in [
            "失敗",
            "サークル一",
            "行 1",
            "https://x.com/first/status/123",
            "0123456789abcdef0123456789abcdef",
            "qa-escape",
        ] {
            assert!(line.contains(expected), "{expected}: {line}");
        }
    }

    #[test]
    fn existing_log_lines_from_the_previous_desktop_are_read() {
        // 旧デスクトップが書いた形式（identity が先に入る）。
        let text = concat!(
            "[1700000000] REPROCESS_HISTORY {\"id\":\"run-1\",\"state\":\"受付\",\"name\":\"サークル一\",",
            "\"row\":1,\"identity\":{\"name\":\"サークル一\"},\"event\":\"e\",\"url\":\"https://x.com/first/status/123\"}\n",
            "[bad] REPROCESS_HISTORY {}\n",
            "[1700000002] REPROCESS_HISTORY {\"id\":\"r\",\"state\":\"不明\",\"name\":\"x\",\"row\":1,\"url\":\"https://x.com/a/status/1\"}\n",
            "[1700000003] REPROCESS_HISTORY {\"id\":\"r\",\"state\":\"成功\",\"name\":\"x\",\"row\":1,\"url\":\"https://evil.example/a/status/1\"}\n",
            "[1700000004] REPROCESS_HISTORY {broken",
        );
        let entries = parse_history(text);
        assert_eq!(entries.len(), 1, "検証できない行は読み飛ばす");
        assert_eq!(entries[0].record.id, "run-1");
        assert_eq!(entries[0].record.state, ReprocessState::Accepted);
    }
}
