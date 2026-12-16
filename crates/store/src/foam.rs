//! Foam（Markdown ノート）の「感想」ノート作成。
//!
//! `<foamDir>/感想.md` にあるイベントの Wikilink（`[[UID|イベント名]]`）から、そのイベントの感想ノートを
//! 探す。無ければ `<UID>.md` を新規に作り、`感想.md` の末尾へ Wikilink を足す。ノートの末尾には
//! 頒布物ごとの見出し（`# 頒布物名`）を足す。同じ見出しが既にあれば足さない。
//! 現行（Tauri 版 `append_review_entry`）と同じ形式で、Foam 側のテンプレートと互換。

use std::fs;
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

use crate::atomic::write_atomic;
use crate::error::{IoContext, StoreError, StoreResult};

/// 追記の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewEntry {
    /// 感想ノートの場所。
    pub file_path: PathBuf,
    pub uid: String,
    /// このイベントの感想ノートを新しく作った。
    pub created_new: bool,
    /// 同じ見出しが既にあり、追記しなかった。
    pub already_exists: bool,
}

fn single_line(label: &str, value: &str) -> StoreResult<()> {
    if value.trim().is_empty() {
        return Err(StoreError::Invalid(format!("{label}が空です")));
    }
    if value.chars().any(char::is_control) {
        return Err(StoreError::Invalid(format!(
            "{label}に改行や制御文字は使えません"
        )));
    }
    Ok(())
}

/// `[[UID|イベント名]]` の行から、`event_name` に一致するものの UID を探す。
fn find_review_uid(kanso: &str, event_name: &str) -> Option<String> {
    kanso.lines().find_map(|line| {
        let start = line.find("[[")?;
        let end = line[start..].find("]]")?;
        let inner = &line[start + 2..start + end];
        let (uid, name) = inner.split_once('|')?;
        (name == event_name).then(|| uid.to_string())
    })
}

/// ノートの `update:` 行を `now` に更新する（最初の 1 行だけ）。
fn touch_update_line(content: &str, now: &str) -> String {
    let mut done = false;
    let mut out: Vec<String> = Vec::new();
    for line in content.split('\n') {
        if !done && line.trim_end_matches('\r').starts_with("update: ") {
            out.push(format!("update: {now}"));
            done = true;
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

pub fn append_review_entry(
    foam_dir: &Path,
    event_name: &str,
    item_name: &str,
    penname: &str,
) -> StoreResult<ReviewEntry> {
    append_review_entry_at(
        foam_dir,
        event_name,
        item_name,
        penname,
        chrono::Local::now().naive_local(),
    )
}

pub fn append_review_entry_at(
    foam_dir: &Path,
    event_name: &str,
    item_name: &str,
    penname: &str,
    now: NaiveDateTime,
) -> StoreResult<ReviewEntry> {
    single_line("イベント名", event_name)?;
    single_line("頒布物名", item_name)?;
    if penname.chars().any(char::is_control) {
        return Err(StoreError::Invalid(
            "ペンネームに改行や制御文字は使えません".into(),
        ));
    }
    let kanso_path = foam_dir.join("感想.md");
    if !kanso_path.is_file() {
        return Err(StoreError::NotFound(kanso_path));
    }
    let kanso = fs::read_to_string(&kanso_path).at("感想.md の読み込み", &kanso_path)?;
    let stamp = now.format("%Y-%m-%d %H:%M:%S").to_string();

    let mut created_new = false;
    let uid = match find_review_uid(&kanso, event_name) {
        Some(uid) => uid,
        None => {
            let uid = now.format("%Y%m%d%H%M%S").to_string();
            let note_path = foam_dir.join(format!("{uid}.md"));
            let frontmatter = format!(
                "---\ntitle: {event_name}\nuid: {uid}\naliases: \ndate: {stamp}\nupdate: {stamp}\ntags: anything\ndraft: true\nwork: false\nfoam_template:\n  filepath: 'Inbox/{uid}.md'\n---\n\n# ノート\n"
            );
            write_atomic(&note_path, frontmatter.as_bytes())?;
            let linked = format!("{}\n[[{uid}|{event_name}]]", kanso.trim_end());
            write_atomic(&kanso_path, linked.as_bytes())?;
            created_new = true;
            uid
        }
    };
    if !uid
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(StoreError::Invalid(format!(
            "感想.md の UID が不正です: {uid}"
        )));
    }

    let note_path = foam_dir.join(format!("{uid}.md"));
    let content = fs::read_to_string(&note_path).at("感想ノートの読み込み", &note_path)?;
    let heading = format!("# {item_name}");
    let already_exists = content.lines().any(|line| line.trim() == heading);
    let mut updated = content;
    if !already_exists {
        let entry = if penname.is_empty() {
            format!("\n\n{heading}\n\n")
        } else {
            format!("\n\n{heading}\n{penname}さん作\n\n")
        };
        updated = format!("{}{entry}", updated.trim_end());
    }
    let updated = touch_update_line(&updated, &stamp);
    write_atomic(&note_path, updated.as_bytes())?;

    Ok(ReviewEntry {
        file_path: note_path,
        uid,
        created_new,
        already_exists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(h: u32, m: u32, s: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 15)
            .unwrap()
            .and_hms_opt(h, m, s)
            .unwrap()
    }

    #[test]
    fn creates_the_event_note_links_it_and_appends_the_item_heading() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("感想.md"), "# 感想\n\n## イベントごと\n").unwrap();
        let first =
            append_review_entry_at(dir.path(), "即売会", "本A", "さくら", at(9, 0, 0)).unwrap();
        assert!(first.created_new && !first.already_exists);
        assert_eq!(first.uid, "20261215090000");
        let note = fs::read_to_string(&first.file_path).unwrap();
        assert!(note.starts_with("---\ntitle: 即売会\nuid: 20261215090000\n"));
        assert!(note.contains("# 本A\nさくらさん作"));
        let kanso = fs::read_to_string(dir.path().join("感想.md")).unwrap();
        assert!(kanso.trim_end().ends_with("[[20261215090000|即売会]]"));

        // 同じイベントは既存のノートへ追記。同じ見出しは重ねず、update だけ進む。
        let second = append_review_entry_at(dir.path(), "即売会", "本B", "", at(10, 0, 0)).unwrap();
        assert!(!second.created_new && !second.already_exists);
        assert_eq!(second.file_path, first.file_path);
        let again = append_review_entry_at(dir.path(), "即売会", "本B", "", at(11, 30, 5)).unwrap();
        assert!(again.already_exists);
        let note = fs::read_to_string(&first.file_path).unwrap();
        assert_eq!(note.matches("# 本B").count(), 1);
        assert!(note.contains("update: 2026-12-15 11:30:05"));
        assert!(note.contains("date: 2026-12-15 09:00:00"));
        // Wikilink は 1 つだけ。
        let kanso = fs::read_to_string(dir.path().join("感想.md")).unwrap();
        assert_eq!(kanso.matches("[[").count(), 1);
    }

    #[test]
    fn refuses_a_missing_index_note_and_unsafe_names() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            append_review_entry_at(dir.path(), "e", "i", "", at(1, 0, 0)),
            Err(StoreError::NotFound(_))
        ));
        fs::write(dir.path().join("感想.md"), "x").unwrap();
        for bad in ["", "  ", "a\nb"] {
            assert!(append_review_entry_at(dir.path(), bad, "i", "", at(1, 0, 0)).is_err());
            assert!(append_review_entry_at(dir.path(), "e", bad, "", at(1, 0, 0)).is_err());
        }
        assert!(append_review_entry_at(dir.path(), "e", "i", "a\nb", at(1, 0, 0)).is_err());
        // パスを抜ける UID は受け付けない。
        fs::write(dir.path().join("感想.md"), "[[../evil|e]]").unwrap();
        assert!(append_review_entry_at(dir.path(), "e", "i", "", at(1, 0, 0)).is_err());
        assert!(!dir.path().parent().unwrap().join("evil.md").exists());
    }
}
