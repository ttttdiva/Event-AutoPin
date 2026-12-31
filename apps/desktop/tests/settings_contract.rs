//! 設定画面・頒布物の編集と並び替え・優先度と欠席の配色・再処理履歴の結合テスト。
//!
//! 画面のボタンが呼ぶ操作（`EventAutoPinApp` のメソッド）を入力欄から通し、`config.yaml` /
//! `.env` / `event.json` / `logs/` の実ファイルで結果を確かめる。外部の AI・サイト・有料 API へは
//! 何も送らない。ブリッジの実行は、作業場所に置いたスタブの `desktop_bridge.py`（Python だけが要る）と、
//! 実物の `src/commands/desktop_bridge.py`（`probe_grok_search` の契約確認）を使う。
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eap_core::event::{Circle, EventDocument};
use eap_core::llm_settings::Which;
use eap_core::record::Record;
use eap_core::reprocess_history::ReprocessState;
use eap_desktop::app::{EventAutoPinApp, bind_app_keys};
use eap_desktop::settings_model::ProbeState;
use eap_desktop::state::{ActiveTab, AppState, execute_queued_job};
use eap_pipeline::grok_probe::probe_grok_search;
use eap_pipeline::queue::Queue;
use eap_store::config_store::ConfigStore;
use eap_store::events::{SaveOptions, save_event};
use eap_store::reprocess_log;
use gpui::TestAppContext;
use serde_json::{Value, json};

const EVENT_DIR: &str = "SettingsEvent_20990501";

/// スタブの `desktop_bridge.py`。呼ばれたジョブ名を `bridge_calls.log` へ残し、契約どおりの JSON を返す。
const STUB_BRIDGE: &str = r#"
import argparse, json, pathlib, sys, time

parser = argparse.ArgumentParser()
parser.add_argument("--job")
parser.add_argument("--payload")
args = parser.parse_args()
payload = json.loads(pathlib.Path(args.payload).read_text(encoding="utf-8"))
with pathlib.Path("bridge_calls.log").open("a", encoding="utf-8") as handle:
    handle.write(args.job + "\n")
pathlib.Path("last_payload_" + args.job + ".json").write_text(
    json.dumps(payload, ensure_ascii=False), encoding="utf-8"
)

if args.job == "probe_grok_search":
    time.sleep(0.6)
    print(json.dumps({
        "status": "ok", "job": "probe_grok_search", "mode": None, "available": False,
        "modes": {
            "api": {"available": True, "authenticated": True, "auth_status": "configured", "reason": None},
            "build": {"available": False, "auth_status": "unavailable", "reason": "Grok Buildを利用できません"},
            "bot": {"available": False, "auth_status": "unconfigured", "reason": "grok_bot_chat設定が未設定です"},
        },
        "echo_mode": payload.get("grok_search_mode"),
    }))
elif args.job in ("reprocess_circle_from_post", "reprocess_circle_from_image"):
    if pathlib.Path("fail_reprocess").exists():
        sys.exit("stub failure")
    event = json.loads(pathlib.Path(payload["event_json"]).read_text(encoding="utf-8"))
    index = payload["circle_index"]
    print(json.dumps({
        "status": "ok", "job": args.job, "circle_index": index,
        "base_circle": event["circles"][index], "circle_patch": {"memo": "再処理済み"},
    }))
else:
    print(json.dumps({"status": "error", "error": "unexpected job " + str(args.job)}))
    sys.exit(1)
"#;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn python() -> PathBuf {
    std::env::var_os("LOCAL_CHECK_PYTHON").map_or_else(|| PathBuf::from("python"), PathBuf::from)
}

fn circle(name: &str, priority: i64, items: Value) -> Circle {
    let mut record = Record::new();
    record.set("name", name);
    record.set("penname", "筆者");
    record.set("space", "A-01");
    record.set("checked", 0_i64);
    record.set("priority_color", priority);
    record.set("items", items);
    Circle::from(record)
}

/// 作業用のデータルート（実データは使わない）。`config.yaml` は未知のキーを持つ。
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let event_dir = root.join("events").join(EVENT_DIR);
    fs::create_dir_all(&event_dir).unwrap();

    let mut event = Record::new();
    event.set("name", "設定テスト即売会");
    event.set("date", "2099-05-01");
    event.set("event_url", "https://example.com/event");
    let mut document = EventDocument::new(event);
    document
        .extra_mut()
        .set("event_uid", "ev_settings_contract");
    document.circles_mut().push(circle(
        "テストサークル",
        15,
        json!([
            {"name": "新刊", "price": 500, "type": "新刊", "description": "メモ1",
             "checked": 2, "image": "items/a.png", "extra": true},
            {"name": "既刊", "price": 300, "type": "既刊", "description": "", "checked": 0},
            {"name": "グッズ", "price": 800, "type": "グッズ", "checked": 1}
        ]),
    ));
    let mut absent = circle("欠席サークル", 10, json!([]));
    absent.set_absent(true);
    document.circles_mut().push(absent);
    save_event(
        &event_dir.join("event.json"),
        &document,
        &SaveOptions::default(),
    )
    .unwrap();

    fs::write(
        root.join("config.yaml"),
        "url: https://example.com/event\nfuture_key:\n  a: [1, 2]\nmodels:\n- gpt-5.6-luna\ntext_llm_provider: api:openai\nsite_parsing:\n  prefer_cli: 'false'\ndays_before: 14\n",
    )
    .unwrap();
    fs::write(root.join(".env"), "# memo\nOPENAI_API_KEY=sk-test-secret\n").unwrap();

    // Cookie（値は画面にもログにも出ない）。
    let cookies = root.join("cookies");
    fs::create_dir_all(&cookies).unwrap();
    fs::write(
        cookies.join("x.com_cookies.txt"),
        "# Netscape HTTP Cookie File\n.x.com\tTRUE\t/\tTRUE\t\tauth_token\tSECRET_AUTH\n.x.com\tTRUE\t/\tTRUE\t\tct0\tSECRET_CT0\n",
    )
    .unwrap();
    fs::write(cookies.join("broken.txt"), "not a cookie file").unwrap();

    // スタブのブリッジ。
    let commands = root.join("src").join("commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(root.join("src").join("__init__.py"), "").unwrap();
    fs::write(commands.join("__init__.py"), "").unwrap();
    fs::write(commands.join("desktop_bridge.py"), STUB_BRIDGE).unwrap();
    dir
}

fn read_config(root: &Path) -> Value {
    ConfigStore::new(root.join("config.yaml"))
        .load_value()
        .unwrap()
}

fn event_value(root: &Path) -> Value {
    serde_json::from_slice(
        &fs::read(root.join("events").join(EVENT_DIR).join("event.json")).unwrap(),
    )
    .unwrap()
}

fn bridge_calls(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("bridge_calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn wait_for(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "待機がタイムアウトしました");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[gpui::test]
fn llm_roles_are_edited_through_the_screen_and_saved_without_losing_other_config(
    cx: &mut TestAppContext,
) {
    let ws = workspace();
    let root = ws.path().to_path_buf();
    let before_yaml = fs::read_to_string(root.join("config.yaml")).unwrap();

    cx.update(bind_app_keys);
    let app_root = root.clone();
    let (view, vcx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(app_root, cx));
    vcx.run_until_parked();
    // 設定タブ（全パネル）を描画してもパニックしない。
    view.update(vcx, |app, cx| {
        app.state.active_tab = ActiveTab::Settings;
        cx.notify();
    });
    vcx.run_until_parked();

    // テキスト解析: Codex CLI・gpt-5.5・xhigh へ変える。
    view.update(vcx, |app, cx| {
        assert_eq!(app.state.settings.roles.len(), 4);
        assert_eq!(app.state.settings.roles[0].primary.provider, "api:openai");
        app.choose_role_provider(0, Which::Primary, "cli:codex", cx);
        app.role_model_inputs[0]
            .0
            .update(cx, |input, cx| input.set_text("gpt-5.5", cx));
        // 対応しない値は選べない: Codex に `max` は無いので `medium` のまま変わらない。
        app.choose_role_effort(0, Which::Primary, "max", cx);
        assert_ne!(app.state.settings.roles[0].primary.effort, "max");
        app.choose_role_effort(0, Which::Primary, "xhigh", cx);
        assert_eq!(app.state.settings.roles[0].primary.effort, "xhigh");
        assert!(app.state.settings.role_dirty(0, "gpt-5.5", "gpt-5.5"));
        app.save_role_from_inputs(0, cx);
        let banner = app.state.banner.clone().expect("保存の結果が出る");
        assert!(!banner.is_error, "{}", banner.text);
        assert!(banner.text.contains("テキスト解析"), "{}", banner.text);
    });
    vcx.run_until_parked();

    let config = read_config(&root);
    assert_eq!(config["text_llm_provider"], "cli:codex");
    assert_eq!(config["text_llm_cli_models"], json!({"codex": "gpt-5.5"}));
    assert_eq!(config["text_llm_cli_efforts"], json!({"codex": "xhigh"}));
    assert_eq!(
        config["future_key"],
        json!({"a": [1, 2]}),
        "未知のキーは残る"
    );
    assert_eq!(config["site_parsing"], json!({"prefer_cli": "false"}));
    assert_eq!(config["days_before"], 14);
    assert_eq!(config["url"], "https://example.com/event");
    let keys: Vec<_> = config
        .as_object()
        .unwrap()
        .keys()
        .take(3)
        .cloned()
        .collect();
    assert_eq!(keys, ["url", "future_key", "models"], "既存のキー順を保つ");

    // 再起動（再読込）で同じ選択が表示される。
    let reloaded = AppState::load(root.clone());
    assert_eq!(reloaded.settings.roles[0].primary.provider, "cli:codex");
    assert_eq!(reloaded.settings.roles[0].primary.model, "gpt-5.5");
    assert_eq!(reloaded.settings.roles[0].primary.effort, "xhigh");

    // 不正な入力（モデルが空）は保存せず、config.yaml を変えない。
    let saved_yaml = fs::read_to_string(root.join("config.yaml")).unwrap();
    view.update(vcx, |app, cx| {
        app.role_model_inputs[0]
            .0
            .update(cx, |input, cx| input.set_text("  ", cx));
        app.save_role_from_inputs(0, cx);
        let banner = app.state.banner.clone().unwrap();
        assert!(
            banner.is_error && banner.text.contains("モデル"),
            "{}",
            banner.text
        );
    });
    assert_eq!(
        fs::read_to_string(root.join("config.yaml")).unwrap(),
        saved_yaml
    );
    assert_ne!(saved_yaml, before_yaml);

    // 旧版と同じく未設定のサイト構造解析にも初期候補を表示する。保存前の設定は変えない。
    view.update(vcx, |app, cx| {
        assert_eq!(app.state.settings.roles[1].primary.model, "gpt-5.6-luna");
        assert_eq!(app.role_model_inputs[1].0.read(cx).text(), "gpt-5.6-luna");
        assert!(read_config(&root)["site_parsing"].get("model").is_none());
        app.choose_role_provider(1, Which::Primary, "api:openai", cx);
        assert_eq!(app.role_model_inputs[1].0.read(cx).text(), "gpt-5.6-luna");
        app.save_role_from_inputs(1, cx);
        let banner = app.state.banner.clone().unwrap();
        assert!(!banner.is_error, "{}", banner.text);
    });
    let config = read_config(&root);
    let block = config["site_parsing"].as_object().unwrap();
    assert_eq!(block["prefer_cli"], "false", "ブロック内の未知キーは残る");
    assert_eq!(block["provider"], "api:openai");
    assert_eq!(block["model"], "gpt-5.6-luna");
    assert_eq!(
        config["text_llm_provider"], "cli:codex",
        "他の role は変わらない"
    );
}

#[test]
fn grok_mode_is_saved_with_validation_and_other_keys_stay() {
    let ws = workspace();
    let mut state = AppState::load(ws.path().to_path_buf());
    assert!(!state.settings.grok_enabled);
    assert_eq!(state.settings.grok_mode, "api");
    assert!(state.save_grok_search(true, "zzz").is_err());
    assert!(
        read_config(ws.path()).get("grok_search_mode").is_none(),
        "不正な方式は保存しない"
    );
    state.save_grok_search(true, "bot").unwrap();
    let config = read_config(ws.path());
    assert_eq!(config["grok_search_mode"], "bot");
    assert_eq!(config["use_grok_search"], true);
    assert_eq!(config["future_key"], json!({"a": [1, 2]}));
    let reloaded = AppState::load(ws.path().to_path_buf());
    assert!(reloaded.settings.grok_enabled);
    assert_eq!(reloaded.settings.grok_mode, "bot");
}

#[test]
fn grok_probe_runs_once_per_explicit_click_and_reports_each_mode() {
    let ws = workspace();
    let mut state = AppState::load(ws.path().to_path_buf());
    state.desktop_config.python_exe = python().to_string_lossy().into_owned();
    state.settings.grok_mode = "build".into();

    assert!(matches!(state.settings.probe, ProbeState::Idle));
    assert!(state.start_grok_probe(), "最初の操作で開始する");
    assert!(
        !state.start_grok_probe(),
        "実行中の連打は無視する（重複して送らない）"
    );
    assert!(matches!(state.settings.probe, ProbeState::Running { .. }));
    wait_for(|| state.poll_grok_probe());
    match &state.settings.probe {
        ProbeState::Done { mode, probe } => {
            assert_eq!(mode, "build");
            assert!(probe.mode("api").unwrap().available);
            assert_eq!(
                probe.summary_for("build"),
                "BUILD：Grok Buildを利用できません"
            );
            assert!(!probe.mode("bot").unwrap().available);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        bridge_calls(ws.path()),
        ["probe_grok_search"],
        "確認は 1 回だけ（自動の再実行・再試行なし）"
    );
    // 完了後も自動では再実行しない。次の明示操作で、もう 1 回だけ実行する。
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(bridge_calls(ws.path()).len(), 1);
    assert!(state.start_grok_probe());
    wait_for(|| state.poll_grok_probe());
    assert_eq!(bridge_calls(ws.path()).len(), 2);
}

#[test]
fn grok_probe_failure_is_shown_not_swallowed() {
    let ws = workspace();
    let mut state = AppState::load(ws.path().to_path_buf());
    state.desktop_config.python_exe = ws
        .path()
        .join("no-such-python.exe")
        .to_string_lossy()
        .into_owned();
    assert!(state.start_grok_probe());
    wait_for(|| state.poll_grok_probe());
    assert!(
        matches!(&state.settings.probe, ProbeState::Failed { reason, .. } if !reason.is_empty()),
        "{:?}",
        state.settings.probe
    );
}

/// 実物の `desktop_bridge.py` の `probe_grok_search` に通す。Build は存在しない実行ファイルを指して
/// 外部の CLI を起動せず、API は `.env` のキーの有無、Bot は未設定の理由を返す。
#[test]
fn probe_contract_with_the_real_bridge() {
    let ws = workspace();
    fs::write(ws.path().join(".env"), "XAI_API_KEY=test-key-not-real\n").unwrap();
    // 実物のブリッジは、作業場所の config.yaml を読む（Grok Bot は未設定）。
    fs::write(ws.path().join("config.yaml"), "use_grok_search: true\n").unwrap();

    let python = hermetic_python(ws.path());
    let probe = probe_grok_search(&repo_root(), ws.path(), &python, "build").unwrap();
    assert_eq!(probe.modes.len(), 3);
    assert!(probe.mode("api").unwrap().available, "{probe:?}");
    let build = probe.mode("build").unwrap();
    assert!(!build.available && build.reason.is_some(), "{build:?}");
    let bot = probe.mode("bot").unwrap();
    assert!(!bot.available);
    assert!(bot.reason.as_deref().unwrap().contains("grok_bot_chat"));
    // 秘密値は結果へ出ない。
    assert!(!format!("{probe:?}").contains("test-key-not-real"));
}

/// 外部の `grok` CLI を起動しないよう、`GROK_BIN` を存在しない実行ファイルへ向ける Python の入口。
fn hermetic_python(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let wrapper = dir.join("python_without_grok.cmd");
        fs::write(
            &wrapper,
            format!(
                "@echo off\r\nset GROK_BIN={}\r\nset PYTHON_DOTENV_DISABLED=\r\n\"{}\" %*\r\n",
                dir.join("no-such-grok.exe").display(),
                python().display()
            ),
        )
        .unwrap();
        wrapper
    }
    #[cfg(not(windows))]
    {
        let wrapper = dir.join("python_without_grok.sh");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nGROK_BIN={} exec \"{}\" \"$@\"\n",
                dir.join("no-such-grok").display(),
                python().display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        wrapper
    }
}

#[test]
fn cookie_status_is_aggregate_only_and_event_monitor_path_is_saved_to_env_only() {
    let ws = workspace();
    let root = ws.path();
    let mut state = AppState::load(root.to_path_buf());

    // Cookie: 集計だけ。名前・値は状態にも残らない。
    let Some(Ok(status)) = state.settings.cookie.clone() else {
        panic!("{:?}", state.settings.cookie);
    };
    assert_eq!((status.total, status.valid, status.x_ready), (2, 1, 1));
    assert_eq!(status.invalid_format, 1);
    let shown = format!("{status:?} {} {}", status.headline(), status.detail());
    for secret in ["SECRET_AUTH", "SECRET_CT0", "x.com_cookies", "broken"] {
        assert!(!shown.contains(secret), "{secret} が出ています: {shown}");
    }
    let files_before: Vec<_> = fs::read_dir(root.join("cookies"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    state.refresh_cookie_status();
    let files_after: Vec<_> = fs::read_dir(root.join("cookies"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        files_before.len(),
        files_after.len(),
        "再確認は読み取りだけ"
    );

    // EventMonitor: 使えない場所は保存せず、.env は変わらない。
    let env_before = fs::read_to_string(root.join(".env")).unwrap();
    assert!(state.save_event_monitor_path("relative/path").is_err());
    assert!(
        state
            .save_event_monitor_path("missing-monitor-for-test")
            .is_err()
    );
    assert_eq!(fs::read_to_string(root.join(".env")).unwrap(), env_before);

    let monitor = root.join("EventMonitorFake");
    fs::create_dir_all(monitor.join("src")).unwrap();
    fs::write(monitor.join("src").join("event_post_candidates.py"), "").unwrap();
    let venv_python = if cfg!(windows) {
        monitor.join("venv").join("Scripts").join("python.exe")
    } else {
        monitor.join("venv").join("bin").join("python")
    };
    fs::create_dir_all(venv_python.parent().unwrap()).unwrap();
    fs::write(&venv_python, "").unwrap();

    assert!(
        state
            .save_event_monitor_path(monitor.to_str().unwrap())
            .unwrap()
    );
    assert!(state.settings.event_monitor.is_ready());
    let env = fs::read_to_string(root.join(".env")).unwrap();
    assert!(
        env.starts_with("# memo\nOPENAI_API_KEY=sk-test-secret\n"),
        "{env}"
    );
    assert!(env.contains("EVENT_AUTOPIN_EVENT_MONITOR_PATH="), "{env}");
    // API キーの保存は EventMonitor の行を消さない。
    state
        .save_env_api_keys(eap_store::env_file::EnvKeys {
            openai_api_key: "sk-changed".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(
        fs::read_to_string(root.join(".env"))
            .unwrap()
            .contains("EVENT_AUTOPIN_EVENT_MONITOR_PATH=")
    );
    // 再読込でも同じ設定が表示され、空で保存すると連携が無効になる。
    let mut reloaded = AppState::load(root.to_path_buf());
    assert!(reloaded.settings.event_monitor.is_ready());
    assert!(reloaded.save_event_monitor_path("").unwrap());
    assert!(
        !fs::read_to_string(root.join(".env"))
            .unwrap()
            .contains("EVENT_AUTOPIN_EVENT_MONITOR_PATH")
    );
    assert_eq!(
        reloaded.settings.event_monitor,
        eap_store::event_monitor::EventMonitorCheck::NotConfigured
    );
}

#[gpui::test]
fn items_are_edited_and_reordered_and_saved_keeping_everything_else(cx: &mut TestAppContext) {
    let ws = workspace();
    let root = ws.path().to_path_buf();
    cx.update(bind_app_keys);
    let app_root = root.clone();
    let (view, vcx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(app_root, cx));
    vcx.run_until_parked();

    view.update(vcx, |app, cx| {
        app.state.active_tab = ActiveTab::Circles;
        app.select_circle_index(0, cx);
        // 1 件目を選ぶと、編集欄へ値が入る。
        app.state.selected_item_index = Some(0);
        app.sync_item_inputs(cx);
        assert_eq!(app.item_edit_name.read(cx).text(), "新刊");
        assert_eq!(app.item_edit_price.read(cx).text(), "500");
        assert_eq!(app.item_edit_description.read(cx).text(), "メモ1");
        cx.notify();
    });
    vcx.run_until_parked();

    view.update(vcx, |app, cx| {
        // 不正な価格は反映せず、何も変えない。
        app.item_edit_price
            .update(cx, |input, cx| input.set_text("12.5", cx));
        app.apply_item_edit(cx);
        assert!(app.state.banner.clone().unwrap().is_error);
        assert!(!app.state.dirty);
        // 正しい入力は反映する。
        app.item_edit_name
            .update(cx, |input, cx| input.set_text(" 新刊セット ", cx));
        app.item_edit_price
            .update(cx, |input, cx| input.set_text("700", cx));
        app.item_edit_type
            .update(cx, |input, cx| input.set_text("セット", cx));
        app.item_edit_description
            .update(cx, |input, cx| input.set_text("会場限定", cx));
        app.apply_item_edit(cx);
        assert!(!app.state.banner.clone().unwrap().is_error);
        assert!(app.state.dirty);
        // 並び替え: 1 件目を 1 つ下へ。編集対象は動かした頒布物に付いていく。
        app.state.move_item(0, 0, false).unwrap();
        assert_eq!(app.state.selected_item_index, Some(1));
        // 端は何も起きない。
        app.state.move_item(0, 0, true).unwrap();
        app.state.move_item(0, 2, false).unwrap();
        // 最後の 1 件目（グッズ）を先頭へ。
        app.state.move_item(0, 2, true).unwrap();
        app.state.move_item(0, 1, true).unwrap();
        assert!(app.state.save_current_event().unwrap());
    });
    vcx.run_until_parked();

    let event = event_value(&root);
    let items = event["circles"][0]["items"].as_array().unwrap();
    let names: Vec<_> = items
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["グッズ", "既刊", "新刊セット"]);
    let edited = &items[2];
    assert_eq!(edited["price"], 700);
    assert_eq!(edited["type"], "セット");
    assert_eq!(edited["description"], "会場限定");
    assert_eq!(edited["checked"], 2, "購入状態は動いた項目に付いていく");
    assert_eq!(edited["image"], "items/a.png");
    assert_eq!(edited["extra"], true, "未知のキーは残る");
    assert_eq!(items[0]["checked"], 1);
}

#[gpui::test]
fn priority_accepts_only_the_four_stored_values_and_rows_render_themed(cx: &mut TestAppContext) {
    let ws = workspace();
    let root = ws.path().to_path_buf();
    cx.update(bind_app_keys);
    let app_root = root.clone();
    let (view, vcx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(app_root, cx));
    vcx.run_until_parked();

    view.update(vcx, |app, cx| {
        app.state.active_tab = ActiveTab::Circles;
        // 旧画面の 1〜10 の連続値は、データへ書かれない。
        for invalid in [0, 1, 7, 12, 99] {
            assert!(!app.state.set_circle_priority(0, invalid), "{invalid}");
        }
        assert_eq!(
            app.state.selected_circle().unwrap().priority_color(),
            Some(15)
        );
        assert!(!app.state.dirty);
        for (value, label) in [(5, "低"), (11, "中"), (10, "高"), (15, "最優先")] {
            assert!(app.state.set_circle_priority(0, value));
            assert_eq!(
                eap_core::row_theme::priority_option(value).unwrap().label,
                label
            );
        }
        // 欠席: 優先度は低（5）に固定され、解除しても元へ戻さない。
        assert_eq!(app.state.toggle_circle_absent(0), Some(true));
        assert_eq!(app.state.selected_circle().unwrap().effective_priority(), 5);
        assert_eq!(app.state.toggle_circle_absent(0), Some(false));
        assert_eq!(
            app.state.selected_circle().unwrap().priority_color(),
            Some(5)
        );
        cx.notify();
    });
    // 4 値の行・欠席の行・選択中の行を含めて描画してもパニックしない。
    vcx.run_until_parked();
}

#[test]
fn reprocess_history_accepts_runs_and_records_every_state() {
    let ws = workspace();
    let root = ws.path();
    let mut state = AppState::load(root.to_path_buf());

    // 検証できない URL は受け付けない（キューにも履歴にも入らない）。
    for bad in [
        "",
        "https://evil.example/u/status/1",
        "https://x.com/u/likes/1",
    ] {
        assert!(state.enqueue_reprocess_x_url(bad).is_err(), "{bad}");
    }
    assert!(state.queue_jobs.is_empty());
    assert!(
        reprocess_log::read(&eap_store::DataRoot::new(root))
            .unwrap()
            .is_empty()
    );

    // 受付: 履歴へ保存してからキューへ入る。URL は正規化される。
    let id = state
        .enqueue_reprocess_x_url("https://twitter.com/circle_a/status/12345?s=20")
        .unwrap();
    let job = state.queue_jobs.iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.kind, "reprocess_circle_from_post");
    state.refresh_queue();
    let lines = state.reprocess_history_lines(80);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, ReprocessState::Accepted);
    for expected in [
        "受付",
        "テストサークル",
        "行 1",
        "https://x.com/circle_a/status/12345",
    ] {
        assert!(lines[0].1.contains(expected), "{expected}: {}", lines[0].1);
    }

    // 成功: 処理中 → 成功。結果の差分が event.json へ適用される。
    let queue = Queue::open(&state.queue_path).unwrap();
    let python = python();
    queue
        .drain(1, |id, job| {
            execute_queued_job(
                root,
                &python,
                &queue,
                id,
                job,
                Duration::from_millis(state.desktop_config.timeout_ms),
            )
        })
        .unwrap();
    state.refresh_queue();
    let states: Vec<_> = state
        .reprocess_history_lines(80)
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    assert_eq!(
        states,
        [
            ReprocessState::Accepted,
            ReprocessState::Running,
            ReprocessState::Succeeded
        ]
    );
    assert_eq!(event_value(root)["circles"][0]["memo"], "再処理済み");
    // 同じ実行 ID が 3 行すべてに入る。
    let entries = &state.reprocess_history;
    assert!(entries.iter().all(|e| e.record.id == entries[0].record.id));
    assert!(entries[0].record.id.starts_with("reprocess-post-"));

    // 失敗後は再送信せず、処理中 → 失敗を一度だけ残す。
    fs::write(root.join("fail_reprocess"), "").unwrap();
    let failed_id = state
        .enqueue_reprocess_x_url("https://x.com/circle_a/status/777")
        .unwrap();
    queue
        .drain(1, |id, job| {
            execute_queued_job(
                root,
                &python,
                &queue,
                id,
                job,
                Duration::from_millis(state.desktop_config.timeout_ms),
            )
        })
        .unwrap();
    state.refresh_queue();
    let last = state.reprocess_history.last().unwrap();
    assert_eq!(last.record.state, ReprocessState::Failed);
    assert!(last.record.url.ends_with("/777"));
    let failed_history: Vec<_> = state
        .reprocess_history
        .iter()
        .filter(|entry| entry.record.url.ends_with("/777"))
        .map(|entry| entry.record.state)
        .collect();
    assert_eq!(
        failed_history,
        [
            ReprocessState::Accepted,
            ReprocessState::Running,
            ReprocessState::Failed
        ]
    );
    assert!(
        queue
            .logs(Some(failed_id))
            .unwrap()
            .iter()
            .any(|(_, _, _, message)| message.contains("外部再処理の結果を確認できません"))
    );
    assert!(!state.retry_job(failed_id).unwrap());
    assert_eq!(bridge_calls(root).len(), 2);
}

#[test]
fn queue_worker_can_start_after_open_failure() {
    let ws = workspace();
    let mut state = AppState::load(ws.path().to_path_buf());
    let valid_queue = state.queue_path.clone();
    state.queue_path = ws.path().to_path_buf();
    assert!(state.start_queue_worker(1).is_err());
    assert!(!state.worker_running.load(Ordering::SeqCst));

    state.queue_path = valid_queue;
    assert!(state.start_queue_worker(1).unwrap());
    wait_for(|| !state.worker_running.load(Ordering::SeqCst));
    assert_eq!(
        state.worker_message.lock().unwrap().as_deref(),
        Some("キュー処理が完了しました")
    );
}

#[test]
fn reprocess_is_not_queued_when_the_acceptance_cannot_be_logged() {
    let ws = workspace();
    let root = ws.path();
    // `logs` をファイルにして、履歴を書けない状態にする。
    fs::write(root.join("logs"), "not a folder").unwrap();
    let mut state = AppState::load(root.to_path_buf());
    let error = state
        .enqueue_reprocess_x_url("https://x.com/circle_a/status/1")
        .unwrap_err()
        .to_string();
    assert!(error.contains("キューに追加していません"), "{error}");
    assert!(
        state.queue_jobs.is_empty(),
        "履歴を残せない時はキューへ入れない"
    );
}

fn last_payload(root: &Path, job: &str) -> Value {
    serde_json::from_slice(&fs::read(root.join(format!("last_payload_{job}.json"))).unwrap())
        .unwrap()
}

/// 保存したモデル設定が、再処理ジョブの送信内容に入る（ブリッジは再処理でも送信内容からしか
/// モデル設定を読まない）。旧画面の `test_post_model_settings_runtime` が確かめていた反映。
#[test]
fn saved_model_settings_reach_post_and_image_reprocess_jobs() {
    let ws = workspace();
    let root = ws.path();
    let mut state = AppState::load(root.to_path_buf());

    // 画像解析（主・予備）とおしながき投稿判定を、画面の保存経路で変える。
    let vision =
        eap_desktop::settings_model::SettingsModel::role_index(eap_core::config::Role::Vision);
    state.settings.roles[vision].choose_provider(Which::Primary, "api:openai");
    state.settings.roles[vision].choose_effort(Which::Primary, "high");
    state
        .save_llm_role(vision, "gpt-5.6-sol", "grok-4.7")
        .unwrap();
    let post = eap_desktop::settings_model::SettingsModel::role_index(
        eap_core::config::Role::OshinagakiPost,
    );
    state.settings.roles[post].fill_defaults();
    state.save_llm_role(post, "gpt-6.1-sol", "").unwrap();

    state
        .enqueue_reprocess_x_url("https://x.com/circle_a/status/4242")
        .unwrap();
    let items_dir = root.join("events").join(EVENT_DIR).join("items");
    fs::create_dir_all(&items_dir).unwrap();
    fs::write(items_dir.join("shot.png"), b"png").unwrap();
    state.enqueue_reprocess_image("items/shot.png").unwrap();
    assert!(
        state
            .enqueue_reprocess_image("items/missing.png")
            .unwrap_err()
            .to_string()
            .contains("画像ファイルが見つかりません")
    );

    let queue = Queue::open(&state.queue_path).unwrap();
    let python = python();
    queue
        .drain(1, |id, job| {
            execute_queued_job(
                root,
                &python,
                &queue,
                id,
                job,
                Duration::from_millis(state.desktop_config.timeout_ms),
            )
        })
        .unwrap();

    for job in ["reprocess_circle_from_post", "reprocess_circle_from_image"] {
        let payload = last_payload(root, job);
        assert_eq!(payload["image_llm_model"], "gpt-5.6-sol", "{job}");
        assert_eq!(payload["image_llm_provider"], "api:openai");
        assert_eq!(payload["image_llm_effort"], "high");
        assert_eq!(payload["image_fallback_llm_model"], "grok-4.7");
        assert_eq!(payload["model"], "gpt-5.6-luna", "テキスト解析のモデル");
        assert_eq!(payload["text_llm_provider"], "api:openai");
        assert_eq!(
            payload["circle_identity"]["name"], "テストサークル",
            "{job}"
        );
        assert_eq!(payload["event_date"], "2099-05-01");
        assert_eq!(payload["circle_index"], 0);
        assert!(
            payload.get("config_path").is_none(),
            "ブリッジが読まないキーは送らない"
        );
        assert!(
            payload["project_root"]
                .as_str()
                .unwrap()
                .replace('\\', "/")
                .ends_with(&root.to_string_lossy().replace('\\', "/")),
            "{job}"
        );
    }
    // おしながき投稿の role（主候補・予備候補）は X URL 再処理だけが使う。
    let post_payload = last_payload(root, "reprocess_circle_from_post");
    assert_eq!(post_payload["oshinagaki_post"]["model"], "gpt-6.1-sol");
    assert_eq!(post_payload["oshinagaki_post"]["provider"], "api:openai");
    assert_eq!(
        post_payload["post_url"],
        "https://x.com/circle_a/status/4242"
    );
    assert!(
        post_payload["run_id"]
            .as_str()
            .unwrap()
            .starts_with("reprocess-post-")
    );
    // 画像の再解析は、解決した絶対パスとファイル名を送る。
    let image_payload = last_payload(root, "reprocess_circle_from_image");
    assert_eq!(image_payload["image_filename"], "shot.png");
    let sent = image_payload["image_path"].as_str().unwrap();
    assert!(Path::new(sent).is_absolute(), "{sent}");
    assert!(sent.ends_with("items/shot.png"));
    // 画像の再解析には、おしながき投稿の role を送らない。
    assert!(
        !image_payload
            .as_object()
            .unwrap()
            .contains_key("oshinagaki_post")
    );
}

/// 他のイベントで買えた頒布物は、選択中のサークルの頒布物に「購入済み」の目印が付く
/// （旧画面の `purchase-history-index`）。現在のイベント自身の記録では目印を付けない。
#[test]
fn items_bought_at_another_event_are_marked_known() {
    let ws = workspace();
    let root = ws.path();
    let past_dir = root.join("events").join("PastEvent_20240101");
    fs::create_dir_all(&past_dir).unwrap();
    let mut event = Record::new();
    event.set("name", "過去のイベント");
    event.set("date", "2024-01-01");
    let mut past = EventDocument::new(event);
    past.circles_mut().push(circle(
        "テストサークル",
        5,
        json!([
            {"name": "新刊", "checked": 1},
            {"name": "既刊", "checked": 2}
        ]),
    ));
    save_event(&past_dir.join("event.json"), &past, &SaveOptions::default()).unwrap();

    let mut state = AppState::load(root.to_path_buf());
    // 新しい開催日の現在のイベントを選ぶ（先頭）。
    assert_eq!(state.events[0].entry.dir_name, EVENT_DIR);
    let known = state.known_purchased_items(0);
    assert_eq!(
        known.into_iter().collect::<Vec<_>>(),
        [0],
        "「新刊」だけが目印"
    );

    // 過去のイベントを開くと、そのイベント自身の記録は対象外。現在のイベントの購入済みが目印になる。
    state.select_event(1).unwrap();
    assert!(state.known_purchased_items(0).is_empty());
}
