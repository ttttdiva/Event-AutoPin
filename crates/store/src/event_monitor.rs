//! EventMonitor（48）の場所の確認。
//!
//! 現行の連携は `.env` の `EVENT_AUTOPIN_EVENT_MONITOR_PATH`（EventMonitor のチェックアウトの
//! 絶対パス）を `src/utils/event_monitor_client.py` が読み、その配下の `venv` の Python で
//! `src.event_post_candidates` の CLI を呼ぶ。ここは同じ前提（絶対パス・CLI・venv の Python が
//! 配下にあること）を、呼び出しなしで確認する。EventMonitor への問い合わせや書き込みはしない。

use std::path::{Path, PathBuf};

/// 設定値の確認結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventMonitorCheck {
    /// 設定なし（連携は無効。通常の探索だけを使う）。
    NotConfigured,
    /// CLI と venv の Python が見つかった。
    Ready { root: PathBuf },
    /// 連携は設定されているが使えない。理由はそのまま画面へ出せる（パスの中身は含めない）。
    Invalid(&'static str),
}

impl EventMonitorCheck {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn label(&self) -> String {
        match self {
            Self::NotConfigured => "未設定（EventMonitor 連携は無効）".to_string(),
            Self::Ready { .. } => "利用可能（CLI と venv を確認）".to_string(),
            Self::Invalid(reason) => format!("利用できません: {reason}"),
        }
    }
}

fn python_in(root: &Path) -> PathBuf {
    if cfg!(windows) {
        root.join("venv").join("Scripts").join("python.exe")
    } else {
        root.join("venv").join("bin").join("python")
    }
}

/// `.env` の値を確認する。空白だけなら未設定。
pub fn check(value: &str) -> EventMonitorCheck {
    let value = value.trim();
    if value.is_empty() {
        return EventMonitorCheck::NotConfigured;
    }
    let path = Path::new(value);
    if !path.is_absolute() {
        return EventMonitorCheck::Invalid("EventMonitor のパスは絶対パスで指定してください");
    }
    let Ok(root) = path.canonicalize() else {
        return EventMonitorCheck::Invalid("EventMonitor のフォルダが見つかりません");
    };
    if !root.is_dir() {
        return EventMonitorCheck::Invalid("EventMonitor のパスがフォルダではありません");
    }
    let module = root.join("src").join("event_post_candidates.py");
    if !module.is_file() {
        return EventMonitorCheck::Invalid(
            "EventMonitor の CLI（src/event_post_candidates.py）が見つかりません",
        );
    }
    let python = python_in(&root);
    if !python.is_file() {
        return EventMonitorCheck::Invalid("EventMonitor の venv の Python が見つかりません");
    }
    // シンボリックリンク等で配下の外を指していないこと（クライアントと同じ条件）。
    let inside = |candidate: &Path| {
        candidate
            .canonicalize()
            .is_ok_and(|resolved| resolved.starts_with(&root))
    };
    if !inside(&module) || !inside(&python) {
        return EventMonitorCheck::Invalid(
            "EventMonitor の CLI または Python が指定先の外にあります",
        );
    }
    EventMonitorCheck::Ready { root }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fake_monitor(root: &Path) {
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src").join("event_post_candidates.py"), "").unwrap();
        let python = python_in(root);
        fs::create_dir_all(python.parent().unwrap()).unwrap();
        fs::write(python, "").unwrap();
    }

    #[test]
    fn empty_value_means_the_integration_is_off() {
        assert_eq!(check(""), EventMonitorCheck::NotConfigured);
        assert_eq!(check("   "), EventMonitorCheck::NotConfigured);
        assert!(!check("").is_ready());
    }

    #[test]
    fn relative_missing_and_incomplete_checkouts_are_rejected_with_a_reason() {
        assert!(matches!(
            check("relative/path"),
            EventMonitorCheck::Invalid(reason) if reason.contains("絶対パス")
        ));
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert!(matches!(
            check(missing.to_str().unwrap()),
            EventMonitorCheck::Invalid(reason) if reason.contains("見つかりません")
        ));
        let file = dir.path().join("file.txt");
        fs::write(&file, "").unwrap();
        assert!(matches!(
            check(file.to_str().unwrap()),
            EventMonitorCheck::Invalid(_)
        ));
        // CLI も venv も無いフォルダ。
        assert!(matches!(
            check(dir.path().to_str().unwrap()),
            EventMonitorCheck::Invalid(reason) if reason.contains("CLI")
        ));
        // CLI はあるが venv の Python が無い。
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src").join("event_post_candidates.py"), "").unwrap();
        assert!(matches!(
            check(dir.path().to_str().unwrap()),
            EventMonitorCheck::Invalid(reason) if reason.contains("venv")
        ));
    }

    #[test]
    fn complete_checkout_is_ready_and_label_never_echoes_the_path() {
        let dir = tempfile::tempdir().unwrap();
        fake_monitor(dir.path());
        let result = check(dir.path().to_str().unwrap());
        assert!(result.is_ready());
        assert!(!result.label().contains(dir.path().to_str().unwrap()));
    }
}
