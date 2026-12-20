//! 収集・解析キューの結合テスト: 入力フォーム（`AppState`）→ 永続キュー → 実物の
//! `src/commands/desktop_bridge.py` まで、送信内容がブリッジの契約どおりに通ることを確かめる。
//!
//! 外部サイト・AI・有料 API へは何も送らない。ブリッジは実物を使い、ブリッジが起動する
//! `main.py` と `extract_twitter_catalogs` だけを、受け取った設定・引数を書き出す代役にする。
//! 実行には `yaml`・`dotenv`・`requests` を入れた Python が要る（`LOCAL_CHECK_PYTHON`、無ければ `python`）。
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use eap_core::event::EventDocument;
use eap_core::record::Record;
use eap_desktop::state::AppState;
use eap_pipeline::crawl::result_log_lines;
use eap_pipeline::queue::{Job, Kind, Queue, execute, run_job};
use eap_store::events::{SaveOptions, save_event};
use serde_json::{Value, json};

/// `main.py` の代役: 実行設定（一時 `config.yaml`）と引数を出力先へ書き出す。
const STUB_MAIN: &str = r#"
import json, pathlib, sys
import yaml

cfg = yaml.safe_load(pathlib.Path("config.yaml").read_text(encoding="utf-8"))
out = pathlib.Path(cfg["output_dir"])
(out / "stub_main_run.json").write_text(
    json.dumps({"config": cfg, "argv": sys.argv[1:]}, ensure_ascii=False), encoding="utf-8"
)
"#;

/// `src.commands.extract_twitter_catalogs` の代役: 受け取った引数を書き出す。
const STUB_EXTRACT: &str = r#"
import json, pathlib, sys

args = sys.argv[1:]
out = pathlib.Path(args[args.index("--output-dir") + 1])
out.mkdir(parents=True, exist_ok=True)
(out / "stub_extract_args.json").write_text(json.dumps(args, ensure_ascii=False), encoding="utf-8")
"#;

const EVENT_DIR: &str = "ContractEvent_20990501";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn python() -> PathBuf {
    std::env::var_os("LOCAL_CHECK_PYTHON").map_or_else(|| PathBuf::from("python"), PathBuf::from)
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let event_dir = root.join("events").join(EVENT_DIR);
    fs::create_dir_all(&event_dir).unwrap();

    let mut event = Record::new();
    event.set("name", "契約テスト即売会");
    event.set("date", "2099-05-01");
    event.set("event_url", "https://example.com/event");
    let mut document = EventDocument::new(event);
    document.extra_mut().set("event_uid", "ev_contract_queue");
    save_event(
        &event_dir.join("event.json"),
        &document,
        &SaveOptions::default(),
    )
    .unwrap();

    fs::write(
        root.join("config.yaml"),
        "models:\n  - gpt-contract-test\ntext_llm_provider: api:openai\nuse_grok_search: false\ndays_before: 14\n",
    )
    .unwrap();
    fs::write(root.join("main.py"), STUB_MAIN).unwrap();
    let commands = root.join("src").join("commands");
    fs::create_dir_all(&commands).unwrap();
    fs::write(root.join("src").join("__init__.py"), "").unwrap();
    fs::write(commands.join("__init__.py"), "").unwrap();
    fs::write(commands.join("extract_twitter_catalogs.py"), STUB_EXTRACT).unwrap();
    dir
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn last_state(queue: &Queue, id: i64) -> String {
    queue
        .history()
        .unwrap()
        .into_iter()
        .rfind(|row| row.0 == id)
        .map(|row| row.2)
        .unwrap_or_default()
}

#[test]
fn worker_applies_desktop_timeout_to_python_job() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let ws = workspace();
    fs::write(
        ws.path().join("src/commands/desktop_bridge.py"),
        r#"import time
time.sleep(3)
print('{"status":"ok"}')
"#,
    )
    .unwrap();
    let mut state = AppState::load(ws.path().to_path_buf());
    state.desktop_config.python_exe = python().to_string_lossy().into_owned();
    state.desktop_config.timeout_ms = 1000;
    let id = state
        .enqueue_job(Kind::RunMainPipeline, json!({}), 1)
        .unwrap();
    assert!(state.start_queue_worker(1).unwrap());
    let deadline = Instant::now() + Duration::from_secs(15);
    while state.worker_running.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    }
    let queue = Queue::open(&state.queue_path).unwrap();
    assert_eq!(last_state(&queue, id), "failed");
    assert!(
        queue
            .logs(Some(id))
            .unwrap()
            .iter()
            .any(|(_, _, _, msg)| msg.contains("1秒以内に応答しませんでした"))
    );
}

#[test]
fn form_payloads_run_through_queue_and_real_bridge() {
    let ws = workspace();
    let event_dir = ws.path().join("events").join(EVENT_DIR);
    let mut state = AppState::load(ws.path().to_path_buf());
    assert_eq!(state.events.len(), 1);

    // 入力欄の既定値は選択イベントと config.yaml から作る。
    let defaults = state.crawl_defaults();
    assert_eq!(defaults.urls, "https://example.com/event");
    assert_eq!(defaults.event_date, "2099-05-01");
    assert!(
        defaults
            .output_dir
            .ends_with(&format!("events/{EVENT_DIR}"))
    );
    assert_eq!(defaults.days_before, "14");
    assert_eq!(defaults.days_after, "7");

    let form = state.crawl_form(
        &defaults.urls,
        &defaults.output_dir,
        &defaults.event_date,
        &defaults.days_before,
        &defaults.days_after,
    );
    assert!(form.check().is_ok(), "{:?}", form.check());

    let validate_id = state.enqueue_validate_crawl(&form).unwrap();
    let run_id = state.enqueue_run_pipeline(&form).unwrap();
    let extract_id = state.enqueue_extract_catalogs(&form).unwrap();

    // 実際のワーカー（`start_queue_worker`）と同じく、永続キューを 2 並列で流す。
    // ブリッジの実行位置はリポジトリルート、対象データは作業場所（`project_root`）。
    let queue = Queue::open(&state.queue_path).unwrap();
    let (repo, python) = (repo_root(), python());
    queue
        .drain(2, |id, job| {
            let kind = job.kind;
            let response = run_job(job, &repo, &python, None)?;
            for (level, line) in result_log_lines(kind, &response) {
                queue.log(id, level, &line)?;
            }
            Ok(())
        })
        .unwrap();

    for id in [validate_id, run_id, extract_id] {
        assert_eq!(last_state(&queue, id), "done", "ジョブ #{id}");
    }
    let validate_log = queue.logs(Some(validate_id)).unwrap();
    assert!(
        validate_log
            .iter()
            .any(|(_, _, _, message)| message.starts_with("入力検証OK: 実行段階 site_catalog")),
        "{validate_log:?}"
    );
    let run_log = queue.logs(Some(run_id)).unwrap();
    assert!(
        run_log
            .iter()
            .any(|(_, _, _, message)| message.contains("終了コード 0")),
        "{run_log:?}"
    );

    // `main.py` へ渡った実行設定: フォームの値と、config.yaml のモデル設定が届く。
    let run = read_json(&event_dir.join("stub_main_run.json"));
    let config = &run["config"];
    assert_eq!(config["url"], "https://example.com/event");
    assert_eq!(config["event_date"], "2099-05-01");
    assert_eq!(config["event_name"], "契約テスト即売会");
    assert_eq!(config["models"], json!(["gpt-contract-test"]));
    assert_eq!(config["text_llm_provider"], "api:openai");
    assert_eq!(config["days_before"], 14);
    assert_eq!(config["days_after"], 7);
    assert_eq!(config["collect_catalogs"], true);
    assert_eq!(config["use_grok_search"], false);
    assert!(
        config["output_dir"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with(&format!("events/{EVENT_DIR}"))
    );
    assert!(
        run["argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "--verbose")
    );

    // おしながき収集の CLI 引数: `event_file` と `--event-date`、日数。
    let args = read_json(
        &event_dir
            .join("twitter_catalogs")
            .join("stub_extract_args.json"),
    );
    let args: Vec<&str> = args
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(
        args[0]
            .replace('\\', "/")
            .ends_with(&format!("events/{EVENT_DIR}/event.json"))
    );
    for pair in [
        ["--event-date", "2099-05-01"],
        ["--days-before", "14"],
        ["--days-after", "7"],
    ] {
        let at = args.iter().position(|a| *a == pair[0]).unwrap();
        assert_eq!(args[at + 1], pair[1]);
    }
    assert!(!args.contains(&"--backup"));
}

#[test]
fn validate_crawl_resumes_the_same_job_only_until_success() -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ws = workspace();
    let mut state = AppState::load(ws.path().to_path_buf());
    let mut form = state.crawl_form(
        "https://example.invalid/event",
        &state.crawl_defaults().output_dir,
        "2099-05-01",
        "12",
        "3",
    );
    form.options.collect_catalogs = false;
    form.options.skip_circle_images = true;
    let mut payload = form.validate_payload(None)?;
    // 実データに依存せず、保存済みの入力を一切変えずに失敗から復旧させる。
    let fixture = ws.path().join("synthetic.txt");
    payload["cookie_file"] = json!(fixture);
    let id = state.enqueue_job(Kind::ValidateCrawl, payload.clone(), 1)?;
    let path = state.queue_path.clone();
    drop(state);

    let calls = AtomicUsize::new(0);
    let run = |actual_id, job: Job| {
        assert_eq!(actual_id, id);
        assert_eq!(job.kind, Kind::ValidateCrawl);
        assert_eq!(job.payload, payload);
        calls.fetch_add(1, Ordering::SeqCst);
        let result = run_job(job, &repo_root(), &python(), None)?;
        assert_eq!(result["job"], "validate_crawl");
        assert_eq!(result["status"], "ok");
        assert_eq!(result["valid"], true);
        assert_eq!(result["errors"], json!([]));
        let normalized = &result["normalized"];
        assert_eq!(normalized["event_date"], "2099-05-01");
        assert_eq!(
            normalized["event_urls"],
            json!(["https://example.invalid/event"])
        );
        for (key, expected) in [
            ("days_before", json!(12)),
            ("days_after", json!(3)),
            ("collect_catalogs", json!(false)),
            ("skip_circle_images", json!(true)),
        ] {
            assert_eq!(payload[key], expected);
            assert_eq!(normalized[key], expected);
            assert_eq!(result["plan"][key], expected);
        }
        assert_eq!(result["plan"]["effective_stages"], json!(["site_catalog"]));
        Ok(())
    };

    Queue::open(&path)?.drain(1, run)?;
    let queue = Queue::open(&path)?;
    assert_eq!(last_state(&queue, id), "failed");
    assert!(queue.logs(Some(id))?.iter().any(|(_, _, level, message)| {
        level == "error" && message.contains("Cookieファイルが見つかりません")
    }));
    fs::write(
        fixture,
        "# Netscape HTTP Cookie File\nexample.invalid\tFALSE\t/\tFALSE\t0\ttest\tvalue\n",
    )?;
    assert!(queue.retry(id)?);
    assert!(!queue.retry(id)?);
    Queue::open(&path)?.drain(1, run)?;

    let finished = Queue::open(&path)?;
    assert_eq!(last_state(&finished, id), "done");
    assert!(!finished.retry(id)?);
    finished.drain(1, run)?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(finished.jobs()?.len(), 1);
    let history = finished.history()?;
    let transitions: Vec<_> = history
        .iter()
        .map(|(job_id, _, state, attempt)| (*job_id, state.as_str(), *attempt))
        .collect();
    assert_eq!(
        transitions,
        [
            (id, "queued", 0),
            (id, "running", 1),
            (id, "failed", 1),
            (id, "retry", 1),
            (id, "running", 2),
            (id, "done", 2),
        ]
    );
    Ok(())
}

#[test]
fn bridge_rejects_the_previous_config_path_only_payload_with_a_visible_reason() {
    // 修正前は `{"config_path": ...}` だけを送っていた。実物のブリッジは必ず拒否し、
    // 理由が失敗メッセージ（キューのログに出る文）として返る。
    let ws = workspace();
    let (repo, python) = (repo_root(), python());
    let old_payload = json!({"config_path": ws.path().join("config.yaml").to_string_lossy()});

    let error = execute(
        Job {
            kind: Kind::ValidateCrawl,
            payload: old_payload,
        },
        &repo,
        &python,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.starts_with("Pythonジョブ失敗: ") && error.contains("event_date"),
        "{error}"
    );
}

#[test]
fn form_checks_stop_contract_violations_before_anything_is_enqueued() {
    // 画面側の入力検査が、ブリッジの契約違反を送信前に止める。
    let ws = workspace();
    let mut state = AppState::load(ws.path().to_path_buf());
    let defaults = state.crawl_defaults();

    let no_url = state.crawl_form("", &defaults.output_dir, &defaults.event_date, "30", "7");
    let error = state.enqueue_run_pipeline(&no_url).unwrap_err().to_string();
    assert!(error.contains("巡回対象URLを1件以上"), "{error}");

    let bad_date = state.crawl_form(
        &defaults.urls,
        &defaults.output_dir,
        "2099-02-30",
        "30",
        "7",
    );
    let error = state
        .enqueue_validate_crawl(&bad_date)
        .unwrap_err()
        .to_string();
    assert!(error.contains("開催日はYYYY-MM-DD"), "{error}");

    let no_event_json = state.crawl_form(
        &defaults.urls,
        ws.path().to_str().unwrap(),
        "2099-05-01",
        "30",
        "7",
    );
    assert!(state.enqueue_extract_catalogs(&no_event_json).is_err());
    assert!(state.queue_jobs.is_empty(), "不正な入力はキューへ入らない");
}
