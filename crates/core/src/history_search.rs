//! 過去出展検索。過去のイベント（開催日が今日より前）のサークル名・ペンネーム・頒布物名を、
//! 全角半角・大文字小文字・ひらがなカタカナ・小さな表記ゆれを吸収して検索する。
//!
//! 旧 `desktop-app/src-tauri/src/history_search.rs` から、ファイル走査を `eap-store` へ分けて
//! 移した（採点・並び順・上限は同じ）。

use std::cmp::Ordering;
use std::collections::HashSet;

use serde::Serialize;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::error::{CoreError, CoreResult};
use crate::event::EventDocument;
use crate::record::Record;

pub const DEFAULT_RESULT_LIMIT: usize = 100;
pub const MAX_RESULT_LIMIT: usize = 500;

/// 開催日の比較用（`YYYY-MM-DD`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ymd {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Ymd {
    pub fn new(year: i32, month: u32, day: u32) -> Option<Self> {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        (1..=days)
            .contains(&day)
            .then_some(Self { year, month, day })
    }

    /// 文字列の先頭 10 文字を `YYYY-MM-DD` として読む（時刻付きでも先頭だけ見る）。
    pub fn parse_prefix(text: &str) -> Option<Self> {
        let head = text.get(..10)?;
        let bytes = head.as_bytes();
        if bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let digits = |range: std::ops::Range<usize>| -> Option<u32> {
            let part = head.get(range)?;
            part.bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| part.parse().ok())?
        };
        Self::new(
            i32::try_from(digits(0..4)?).ok()?,
            digits(5..7)?,
            digits(8..10)?,
        )
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchItem {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchResult {
    pub event_name: String,
    pub event_date: String,
    pub event_dir: String,
    pub circle_name: String,
    pub penname: String,
    pub space: String,
    pub hall: String,
    pub matched_by: String,
    pub matched_text: String,
    pub matched_titles: Vec<String>,
    pub score: f64,
    pub circle_cut_filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circle_checked: Option<i64>,
    pub items: Vec<HistorySearchItem>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchResponse {
    pub status: &'static str,
    pub query: String,
    pub normalized_query: String,
    pub scanned_events: usize,
    pub scanned_circles: usize,
    pub skipped_events: usize,
    pub excluded_upcoming_events: usize,
    pub total_matches: usize,
    pub truncated: bool,
    pub results: Vec<HistorySearchResult>,
}

pub fn normalize_search_text(value: &str) -> String {
    value
        .nfkc()
        .flat_map(char::to_lowercase)
        .filter_map(|ch| {
            let normalized = match ch {
                // ひらがなをカタカナへ。
                '\u{3041}'..='\u{3096}' => char::from_u32(ch as u32 + 0x60).unwrap_or(ch),
                _ => ch,
            };
            normalized.is_alphanumeric().then_some(normalized)
        })
        .collect()
}

fn levenshtein_distance(left: &[char], right: &[char]) -> usize {
    if left.is_empty() {
        return right.len();
    }
    if right.is_empty() {
        return left.len();
    }
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current = vec![0; right.len() + 1];
    for (left_index, left_char) in left.iter().enumerate() {
        current[0] = left_index + 1;
        for (right_index, right_char) in right.iter().enumerate() {
            let substitution = previous[right_index] + usize::from(left_char != right_char);
            let insertion = current[right_index] + 1;
            let deletion = previous[right_index + 1] + 1;
            current[right_index + 1] = substitution.min(insertion).min(deletion);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[right.len()]
}

fn is_subsequence(needle: &[char], haystack: &[char]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut index = 0;
    for ch in haystack {
        if *ch == needle[index] {
            index += 1;
            if index == needle.len() {
                return true;
            }
        }
    }
    false
}

fn best_window_similarity(query: &[char], candidate: &[char]) -> f64 {
    if query.is_empty() || candidate.is_empty() {
        return 0.0;
    }
    if candidate.len() <= query.len() {
        let max_len = query.len().max(candidate.len());
        return 1.0 - levenshtein_distance(query, candidate) as f64 / max_len as f64;
    }
    let length_slack = match query.len() {
        0..=4 => 1,
        5..=8 => 2,
        _ => 3,
    };
    let min_window = query.len().saturating_sub(length_slack).max(1);
    let max_window = (query.len() + length_slack).min(candidate.len());
    let mut best: f64 = 0.0;
    for window_len in min_window..=max_window {
        for start in 0..=candidate.len() - window_len {
            let window = &candidate[start..start + window_len];
            let max_len = query.len().max(window.len());
            let similarity = 1.0 - levenshtein_distance(query, window) as f64 / max_len as f64;
            best = best.max(similarity);
        }
    }
    best
}

pub fn fuzzy_score(normalized_query: &str, candidate: &str) -> Option<f64> {
    let normalized_candidate = normalize_search_text(candidate);
    if normalized_candidate.is_empty() {
        return None;
    }
    if normalized_candidate == normalized_query {
        return Some(100.0);
    }
    if normalized_candidate.contains(normalized_query) {
        let coverage = normalized_query.chars().count() as f64
            / normalized_candidate.chars().count().max(1) as f64;
        return Some(88.0 + coverage * 10.0);
    }
    if normalized_query.contains(&normalized_candidate) && normalized_candidate.chars().count() >= 3
    {
        let coverage = normalized_candidate.chars().count() as f64
            / normalized_query.chars().count().max(1) as f64;
        if coverage >= 0.70 {
            return Some(80.0 + coverage * 8.0);
        }
    }

    let query_chars: Vec<char> = normalized_query.chars().collect();
    let candidate_chars: Vec<char> = normalized_candidate.chars().collect();
    let similarity = best_window_similarity(&query_chars, &candidate_chars);
    let min_similarity = match query_chars.len() {
        0..=2 => 1.0,
        3..=4 => 0.70,
        5..=7 => 0.62,
        _ => 0.56,
    };
    if similarity >= min_similarity {
        return Some(55.0 + similarity * 30.0);
    }

    if query_chars.len() >= 4 && is_subsequence(&query_chars, &candidate_chars) {
        let coverage = query_chars.len() as f64 / candidate_chars.len().max(1) as f64;
        if coverage >= 0.55 {
            return Some(52.0 + coverage * 20.0);
        }
    }
    None
}

fn value_text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn push_unique(values: &mut Vec<String>, seen: &mut HashSet<String>, value: String) {
    if value.is_empty() {
        return;
    }
    let key = normalize_search_text(&value);
    if !key.is_empty() && seen.insert(key) {
        values.push(value);
    }
}

fn checked_value(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    value.as_bool().map(i64::from)
}

fn collect_history_items(circle: &Record) -> Vec<HistorySearchItem> {
    // 新形式の `items` があれば旧形式（books 系）は読まない。
    let source_keys: &[&str] = if circle.array("items").is_some() {
        &["items"]
    } else {
        &["books", "item_titles", "book_titles"]
    };
    let mut items = Vec::new();
    for key in source_keys {
        let Some(array) = circle.array(key) else {
            continue;
        };
        for item in array {
            if let Some(title) = item.as_str() {
                let title = title.trim();
                if !title.is_empty() {
                    items.push(HistorySearchItem {
                        name: title.to_string(),
                        checked: None,
                    });
                }
                continue;
            }
            let name = ["name", "title", "book_title", "item_name"]
                .iter()
                .find_map(|title_key| {
                    let title = value_text(item.get(title_key));
                    (!title.is_empty()).then_some(title)
                })
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            items.push(HistorySearchItem {
                name,
                checked: checked_value(item.get("checked")),
            });
        }
    }
    items
}

fn collect_item_titles(circle: &Record) -> Vec<String> {
    let mut titles = Vec::new();
    let mut seen = HashSet::new();
    for key in ["items", "books", "item_titles", "book_titles"] {
        let Some(items) = circle.array(key) else {
            continue;
        };
        for item in items {
            if let Some(title) = item.as_str() {
                push_unique(&mut titles, &mut seen, title.trim().to_string());
                continue;
            }
            for title_key in ["name", "title", "book_title", "item_name"] {
                let title = value_text(item.get(title_key));
                if !title.is_empty() {
                    push_unique(&mut titles, &mut seen, title);
                    break;
                }
            }
        }
    }
    for key in ["title", "book_title", "new_book_title"] {
        push_unique(&mut titles, &mut seen, value_text(circle.get(key)));
    }
    titles
}

fn best_text_match<'a>(
    normalized_query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<(f64, String)> {
    candidates
        .into_iter()
        .filter_map(|candidate| {
            fuzzy_score(normalized_query, candidate).map(|score| (score, candidate.to_string()))
        })
        .max_by(|left, right| left.0.partial_cmp(&right.0).unwrap_or(Ordering::Equal))
}

/// 検索の進行状態。イベントを 1 件ずつ渡し、最後に `finish` で並べ替えて上限を適用する。
#[derive(Debug)]
pub struct HistorySearch {
    query: String,
    normalized_query: String,
    today: Ymd,
    scanned_events: usize,
    scanned_circles: usize,
    skipped_events: usize,
    excluded_upcoming_events: usize,
    results: Vec<HistorySearchResult>,
}

impl HistorySearch {
    pub fn new(query: &str, today: Ymd) -> CoreResult<Self> {
        let normalized_query = normalize_search_text(query);
        if normalized_query.chars().count() < 2 {
            return Err(CoreError::InvalidInput(
                "検索語は記号・空白を除いて2文字以上入力してください".into(),
            ));
        }
        Ok(Self {
            query: query.trim().to_string(),
            normalized_query,
            today,
            scanned_events: 0,
            scanned_circles: 0,
            skipped_events: 0,
            excluded_upcoming_events: 0,
            results: Vec::new(),
        })
    }

    /// 読めない・壊れた `event.json`。件数だけ報告する。
    pub fn skip_event(&mut self) {
        self.skipped_events += 1;
    }

    /// `dir_name` はイベントの名前が空のときの表示名、`dir_text` は結果に載せるパス。
    pub fn add_event(&mut self, dir_name: &str, dir_text: &str, document: &EventDocument) {
        self.scanned_events += 1;
        let event = document.event();
        let event_name = value_text(event.get("name"));
        let event_date = value_text(event.get("date"));
        if Ymd::parse_prefix(&event_date).is_some_and(|date| date >= self.today) {
            self.excluded_upcoming_events += 1;
            return;
        }
        for circle in document.circles() {
            self.scanned_circles += 1;
            let circle_name = value_text(circle.get("name"));
            let penname = value_text(circle.get("penname"));
            let titles = collect_item_titles(circle);

            let circle_match = best_text_match(
                &self.normalized_query,
                [circle_name.as_str(), penname.as_str()],
            );
            let mut matched_titles: Vec<(f64, String)> = titles
                .iter()
                .filter_map(|title| {
                    fuzzy_score(&self.normalized_query, title).map(|score| (score, title.clone()))
                })
                .collect();
            matched_titles.sort_by(|left, right| {
                right
                    .0
                    .partial_cmp(&left.0)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| left.1.cmp(&right.1))
            });
            matched_titles.truncate(5);

            let title_match = matched_titles.first().cloned();
            let (score, matched_by, matched_text) = match (circle_match, title_match) {
                (None, None) => continue,
                (Some(circle_hit), Some(title_hit)) if title_hit.0 > circle_hit.0 => {
                    (title_hit.0, "title", title_hit.1)
                }
                (Some(circle_hit), _) => (circle_hit.0, "circle", circle_hit.1),
                (None, Some(title_hit)) => (title_hit.0, "title", title_hit.1),
            };

            self.results.push(HistorySearchResult {
                event_name: if event_name.is_empty() {
                    dir_name.to_string()
                } else {
                    event_name.clone()
                },
                event_date: event_date.clone(),
                event_dir: dir_text.to_string(),
                circle_name,
                penname,
                space: value_text(circle.get("space")),
                hall: value_text(circle.get("hall")),
                matched_by: matched_by.to_string(),
                matched_text,
                matched_titles: matched_titles.into_iter().map(|(_, title)| title).collect(),
                score: (score * 10.0).round() / 10.0,
                circle_cut_filename: value_text(circle.get("circle_cut_filename")),
                circle_checked: checked_value(circle.get("checked")),
                items: collect_history_items(circle),
            });
        }
    }

    pub fn finish(mut self, limit: usize) -> HistorySearchResponse {
        self.results.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| right.event_date.cmp(&left.event_date))
                .then_with(|| left.circle_name.cmp(&right.circle_name))
                .then_with(|| left.event_name.cmp(&right.event_name))
        });
        let total_matches = self.results.len();
        self.results.truncate(limit.clamp(1, MAX_RESULT_LIMIT));
        HistorySearchResponse {
            status: "ok",
            query: self.query,
            normalized_query: self.normalized_query,
            scanned_events: self.scanned_events,
            scanned_circles: self.scanned_circles,
            skipped_events: self.skipped_events,
            excluded_upcoming_events: self.excluded_upcoming_events,
            total_matches,
            truncated: total_matches > self.results.len(),
            results: self.results,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn today() -> Ymd {
        Ymd::new(2026, 1, 1).unwrap()
    }

    fn document(value: Value) -> EventDocument {
        EventDocument::from_value(value).unwrap()
    }

    fn search(query: &str, limit: usize, events: &[(&str, Value)]) -> HistorySearchResponse {
        let mut search = HistorySearch::new(query, today()).unwrap();
        for (dir, value) in events {
            search.add_event(dir, &format!("events/{dir}"), &document(value.clone()));
        }
        search.finish(limit)
    }

    #[test]
    fn normalization_absorbs_width_case_spacing_and_kana() {
        assert_eq!(normalize_search_text(" Ａｂ C！ "), "abc");
        assert_eq!(normalize_search_text("ことのは"), "コトノハ");
        assert_eq!(normalize_search_text("ｺﾄﾉﾊ"), "コトノハ");
    }

    #[test]
    fn fuzzy_score_accepts_partial_and_small_typo_but_rejects_unrelated_text() {
        assert!(fuzzy_score("コトノハ", "ことのは工房").unwrap() > 88.0);
        assert!(fuzzy_score("コトノハフェスタ", "コトノハーズフェスタ").is_some());
        assert!(fuzzy_score("コトノハシマト", "ことのはしまいといっしょ").is_some());
        assert!(fuzzy_score("コトノハシマト", "ことのは").is_none());
        assert!(fuzzy_score("コトノハ", "まったく別の名前").is_none());
    }

    #[test]
    fn search_returns_circle_and_title_matches_in_event_history() {
        let response = search(
            "ことのは",
            100,
            &[
                (
                    "older",
                    json!({"event": {"name": "過去イベント", "date": "2024-05-03"},
                        "circles": [{"name": "ことのは工房", "penname": "作者A", "space": "A-01",
                            "items": [{"name": "琴葉かわいいBOOK3"}]}]}),
                ),
                (
                    "newer",
                    json!({"event": {"name": "新しいイベント", "date": "2025-11-02"},
                        "circles": [{"name": "別サークル", "items": [{"title": "ことのはしまいといっしょ"}]}]}),
                ),
            ],
        );
        assert_eq!(response.scanned_events, 2);
        assert_eq!(response.scanned_circles, 2);
        assert_eq!(response.total_matches, 2);
        assert_eq!(response.results[0].event_name, "過去イベント");
        assert_eq!(response.results[0].matched_by, "circle");
        assert!(response.results.iter().any(|result| {
            result.matched_by == "title" && result.matched_text == "ことのはしまいといっしょ"
        }));
    }

    #[test]
    fn equal_scores_sort_by_newest_event_and_limit_applies() {
        let events: Vec<(&str, Value)> = [("older", "古いイベント", "2023-01-01"), ("newer", "新しいイベント", "2025-01-01")]
            .into_iter()
            .map(|(dir, name, date)| {
                (dir, json!({"event": {"name": name, "date": date}, "circles": [{"name": "完全一致サークル"}]}))
            })
            .collect();
        let response = search("完全一致サークル", 1, &events);
        assert_eq!(response.total_matches, 2);
        assert!(response.truncated);
        assert_eq!(response.results[0].event_name, "新しいイベント");
    }

    #[test]
    fn requires_two_meaningful_characters() {
        let error = HistorySearch::new("! あ ", today()).unwrap_err();
        assert!(error.to_string().contains("2文字以上"));
    }

    #[test]
    fn includes_cut_items_and_circle_checked_and_prefers_items_over_books() {
        let response = search(
            "サークル",
            100,
            &[
                (
                    "legacy",
                    json!({"event": {"name": "旧形式イベント", "date": "2024-01-01"},
                        "circles": [{"name": "レガシーサークル", "checked": 1,
                            "circle_cut_filename": "circles/legacy-cut.jpg", "items": [{"title": "旧タイトル"}]}]}),
                ),
                (
                    "modern",
                    json!({"event": {"name": "新形式イベント", "date": "2025-01-01"},
                        "circles": [{"name": "モダンサークル", "checked": 0,
                            "items": [{"name": "新刊A", "checked": 1}, {"name": "新刊B", "checked": 0}],
                            "books": [{"title": "旧books", "checked": 0}]}]}),
                ),
            ],
        );
        let legacy = response
            .results
            .iter()
            .find(|r| r.event_name == "旧形式イベント")
            .unwrap();
        assert_eq!(legacy.circle_cut_filename, "circles/legacy-cut.jpg");
        assert_eq!(legacy.circle_checked, Some(1));
        assert_eq!(
            legacy.items,
            [HistorySearchItem {
                name: "旧タイトル".into(),
                checked: None
            }]
        );
        let modern = response
            .results
            .iter()
            .find(|r| r.event_name == "新形式イベント")
            .unwrap();
        assert_eq!(modern.items.len(), 2);
        assert_eq!(modern.items[0].checked, Some(1));
        assert_eq!(modern.items[1].checked, Some(0));
    }

    #[test]
    fn events_held_today_or_later_are_excluded() {
        let events: Vec<(&str, Value)> = [("past", "2025-12-31"), ("today", "2026-01-01"), ("future", "2099-01-01")]
            .into_iter()
            .map(|(dir, date)| (dir, json!({"event": {"name": dir, "date": date}, "circles": [{"name": "時系列サークル"}]})))
            .collect();
        let response = search("時系列サークル", 100, &events);
        assert_eq!(response.scanned_events, 3);
        assert_eq!(response.excluded_upcoming_events, 2);
        assert_eq!(response.total_matches, 1);
        assert_eq!(response.results[0].event_name, "past");
    }

    #[test]
    fn ymd_parsing_is_strict() {
        assert_eq!(
            Ymd::parse_prefix("2026-12-14T10:00:00"),
            Ymd::new(2026, 12, 14)
        );
        assert_eq!(Ymd::parse_prefix("2026-02-29"), None);
        assert_eq!(Ymd::parse_prefix("2024-02-29"), Ymd::new(2024, 2, 29));
        assert_eq!(Ymd::parse_prefix("2026/12/14"), None);
        assert_eq!(Ymd::parse_prefix("short"), None);
        assert_eq!(Ymd::parse_prefix("日本語日本語日本語"), None);
    }
}
