use anyhow::{Result, ensure};
use axum::Router;
use eap_core::fingerprint::ExpectedBase;
use eap_pipeline::{
    archive,
    publish::{Preview, assign_event_uid, locate},
    queue::{Job, Kind, Queue, execute, resource_of},
    sync::{Direction, Session, Target, distribution, legacy_router},
};
use eap_store::{
    DataRoot,
    events::{EventStore, SaveOptions, save_event},
    generations::GenerationPolicy,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Cursor, Write},
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const EVENT: &str = r#"{"event_uid":"ev1","event":{"name":"即売会"},"circles":[{"name":"A","checked":1,"items":[{"name":"本","checked":1}]}],"unknown":42}"#;

/// Python ブリッジを動かす実行ファイル。既定は PATH 上の `python`。依存の入った環境（本番の venv など）は
/// 環境変数 `EAP_TEST_PYTHON` で指定する（PATH 上の python が別の版のときに結果が変わらないように）。
fn test_python() -> std::path::PathBuf {
    std::env::var_os("EAP_TEST_PYTHON").map_or_else(|| "python".into(), Into::into)
}

fn fixture(name: &str) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (path, body) in [
        ("event.json", EVENT),
        (
            "asset_manifest.json",
            r#"{"aliases":{"items/book.jpg":"assets/md5/b.jpg"}}"#,
        ),
        ("assets/md5/b.jpg", "image"),
        (name, "cut"),
    ] {
        zip.start_file(path, zip::write::FileOptions::default())?;
        zip.write_all(body.as_bytes())?;
    }
    Ok(zip.finish()?.into_inner())
}
#[test]
fn rejects_unsafe_members_and_wrong_uid() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for name in [
        "../bad",
        "items/../bad",
        "items/a:ads",
        "items/nul.png",
        "config.yaml",
        "sync_bundle.json",
        "Event.json",
        "items/a.",
    ] {
        assert!(archive::stage(&fixture(name)?, "ev1", tmp.path()).is_err());
    }
    assert!(archive::stage(&fixture("maps/a")?, "other", tmp.path()).is_err());
    assert_eq!(fs::read_dir(tmp.path())?.count(), 0);
    Ok(())
}
#[test]
fn restart_retry_parallel_and_failure() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = tmp.path().join("queue.db");
    let q = Queue::open(&db)?;
    assert!(
        q.enqueue(
            &Job {
                kind: Kind::Ping,
                payload: json!({"config":{"api_key":"dummy"}})
            },
            1
        )
        .is_err()
    );
    for attempts in [2, 2, 1, 1] {
        q.enqueue(
            &Job {
                kind: Kind::Ping,
                payload: json!({}),
            },
            attempts,
        )?;
    }
    rusqlite::Connection::open(&db)?
        .execute("UPDATE jobs SET state='running',attempt=1 WHERE id=1", [])?;
    let count = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let retry = AtomicUsize::new(0);
    Queue::open(&db)?.drain(3, |id, _| {
        peak.fetch_max(count.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(100));
        count.fetch_sub(1, Ordering::SeqCst);
        ensure!(id != 4 && (id != 2 || retry.fetch_add(1, Ordering::SeqCst) > 0));
        Ok(())
    })?;
    assert!(peak.load(Ordering::SeqCst) > 1);
    let log = q.history()?;
    assert_eq!(log.iter().filter(|r| r.2 == "retry").count(), 2);
    assert_eq!(log.iter().filter(|r| r.2 == "done").count(), 3);
    assert_eq!(log.iter().filter(|r| r.2 == "failed").count(), 1);
    q.drain(1, |_, _| panic!("完了済み"))?;
    Ok(())
}
#[test]
fn native_thumbnail() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.png");
    let destination = dir.path().join("preview.png");
    image::RgbImage::new(256, 128).save(&source)?;
    execute(
        Job {
            kind: Kind::Thumbnail,
            payload: json!({"source":source,"destination":destination,"edge":64}),
        },
        dir.path(),
        Path::new(""),
        None,
    )?;
    assert_eq!(image::image_dimensions(destination)?, (64, 32));
    Ok(())
}
#[test]
#[ignore = "Python環境で実行"]
fn python_bridge_zip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let event = tmp.path().join("event.json");
    let zip = tmp.path().join("mobile_export.zip");
    fs::write(&event, EVENT)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    execute(
        Job {
            kind: Kind::CreateMobileZip,
            payload: json!({"event_json":event,"output_dir":tmp.path(),"zip_output_path":zip,"include_shared_settings":false}),
        },
        &root,
        &test_python(),
        None,
    )?;
    let stage = archive::stage(&fs::read(zip)?, "ev1", tmp.path())?;
    assert_eq!(stage.event.to_value()["unknown"], 42);
    Ok(())
}
async fn request(router: Router, url: &str, post: Option<(&str, &[u8])>) -> Result<(u16, Vec<u8>)> {
    let listener = TcpListener::bind((LOCAL, 0)).await?;
    let mut stream = TcpStream::connect(listener.local_addr()?).await?;
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    let path = url
        .strip_prefix("http://")
        .and_then(|s| s.split_once('/'))
        .map_or(url, |(_, p)| p);
    let method = if post.is_some() { "POST" } else { "GET" };
    let (ty, body) = post.unwrap_or(("", b""));
    let headers = format!(
        "{method} /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: {ty}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(body).await?;
    let mut buf = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_to_end(&mut buf),
    )
    .await??;
    task.abort();
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("応答なし"))?;
    Ok((
        std::str::from_utf8(&buf[9..12])?.parse()?,
        buf[split + 4..].to_vec(),
    ))
}
fn compare_legacy(index: usize, status: u16, body: &[u8]) -> Result<()> {
    if let Ok(raw) = std::env::var("EAP_LEGACY_RESPONSES") {
        let baseline: Value = serde_json::from_str(&raw)?;
        let mut value: Value = serde_json::from_slice(body)?;
        value["sessionId"] = json!(eap_core::identity::sha256_hex(b"fixture"));
        for (field, replacement) in [
            ("uploadId", "id"),
            ("downloadUrl", "url"),
            ("download_url", "url"),
        ] {
            if value.get(field).is_some() {
                value[field] = json!(replacement);
            }
        }
        assert_eq!(json!([status, value]), baseline[index]);
    }
    Ok(())
}
#[tokio::test]
async fn sync_to_phone() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let s = Session::new(
        LOCAL,
        Target::new("ev1"),
        Direction::Send,
        tmp.path().into(),
    )?;
    let (up, down) = s.routers();
    let qr = s.qr();
    assert_eq!(
        request(up.clone(), &qr.replace("ev1", "ev2"), None)
            .await?
            .0,
        401
    );
    let (status, body) = request(up.clone(), &qr, None).await?;
    assert_eq!(status, 202);
    compare_legacy(0, status, &body)?;
    let token = qr
        .split("token=")
        .nth(1)
        .and_then(|p| p.split('&').next())
        .unwrap_or_default();
    let session = eap_core::identity::sha256_hex(token.as_bytes());
    assert_eq!(
        serde_json::from_slice::<Value>(&body)?,
        json!({"sessionId":session,"target_uid":"ev1","targetEventUid":"ev1","status":"pending","state":"pending"})
    );
    let zip = fixture("circles/a.jpg")?;
    let post = Some(("application/octet-stream", zip.as_slice()));
    let (status, body) = request(up.clone(), &qr, post).await?;
    assert_eq!(status, 202);
    let id = serde_json::from_slice::<Value>(&body)?["uploadId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let (code, pending) = request(up.clone(), &qr, None).await?;
    compare_legacy(1, code, &pending)?;
    assert_eq!(request(up.clone(), &qr, post).await?.0, 409);
    let ack = Some((
        "application/json",
        br#"{"target_uid":"ev1","mode":"single-event-sync","state":"mobile-applied"}"#.as_slice(),
    ));
    assert_eq!(request(up.clone(), &qr, ack).await?.0, 409);
    s.send(&id, zip.clone().into())?;
    let (status, body) = request(up.clone(), &qr, None).await?;
    assert_eq!(status, 200);
    compare_legacy(2, status, &body)?;
    let data: Value = serde_json::from_slice(&body)?;
    let url = data["downloadUrl"].as_str().unwrap_or_default();
    assert_eq!(
        data,
        json!({"sessionId":session,"target_uid":"ev1","targetEventUid":"ev1","status":"pc-ready","state":"pc-ready","downloadUrl":url,"download_url":url,"source":"pc"})
    );
    assert_eq!(request(down.clone(), url, None).await?, (200, zip));
    let (code, applied) = request(up, &qr, ack).await?;
    assert_eq!(code, 200);
    compare_legacy(3, code, &applied)?;
    assert_eq!(request(down, url, None).await?.0, 404);
    Ok(())
}
#[tokio::test]
async fn receive_purchase_and_refuse_stale_preview() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = DataRoot::new(tmp.path());
    let live = root.events_dir().join("test");
    fs::create_dir_all(&live)?;
    let file = live.join("event.json");
    fs::write(&file, EVENT.replace("1,", "0,"))?;
    let s = Session::new(
        LOCAL,
        Target::new("ev1"),
        Direction::Receive,
        tmp.path().into(),
    )?;
    let (up, _) = s.routers();
    let zip = fixture("circles/a.jpg")?;
    assert_eq!(
        request(
            up.clone(),
            &s.qr(),
            Some(("application/octet-stream", &zip))
        )
        .await?
        .0,
        202
    );
    let (id, stage) = s.pending().ok_or_else(|| anyhow::anyhow!("受信失敗"))?;
    let preview = Preview::new(&root, &stage)?;
    let old = EVENT.replace("即売会", "編集");
    fs::write(&file, &old)?;
    assert!(preview.publish(&root, &stage).is_err());
    assert_eq!(fs::read_to_string(&file)?, old);
    let preview = Preview::new(&root, &stage)?;
    s.apply(&id, |incoming| {
        let saved = preview.publish(&root, incoming)?;
        assert_eq!(fs::read_to_string(saved.join("event.json"))?, old);
        Ok(())
    })?;
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(file)?)?,
        serde_json::from_str::<Value>(EVENT)?
    );
    assert_eq!(fs::read(live.join("items/book.jpg"))?, b"image");
    let response = request(up, &s.qr(), None).await?;
    assert_eq!(
        serde_json::from_slice::<Value>(&response.1)?["state"],
        "mobile-applied"
    );
    Ok(())
}
#[tokio::test]
async fn legacy_waits_for_ack_and_apk_is_scoped() -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let tmp = tempfile::tempdir()?;
    let router = legacy_router(LOCAL, tmp.path().into(), tx);
    let zip = fixture("items/a.jpg")?;
    let (result, ()) = tokio::join!(
        request(router, "upload", Some(("application/octet-stream", &zip))),
        async {
            if let Some(msg) = rx.recv().await {
                assert_eq!(msg.stage.event.event_name(), "即売会");
                let _ = msg.ack.send(true);
            }
        }
    );
    assert_eq!(result?.0, 200);
    let apk = distribution(LOCAL, "app.apk", vec![1, 2].into())?;
    assert_eq!(request(apk.clone(), "other.apk", None).await?.0, 404);
    assert_eq!(request(apk, "app.apk", None).await?, (200, vec![1, 2]));
    Ok(())
}
#[test]
fn patch_preserves_unrelated_edit_and_rejects_repeat() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("event");
    fs::create_dir(&dir)?;
    let file = dir.join("event.json");
    let mut doc: Value = serde_json::from_str(EVENT)?;
    let result = json!({"status":"ok","circle_index":0,"base_circle":doc["circles"][0],"circle_patch":{"memo":"追加"}});
    doc["circles"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("配列"))?
        .push(json!({"name":"B","checked":2}));
    fs::write(&file, serde_json::to_vec(&doc)?)?;
    let backup = tmp.path().join("backups");
    eap_pipeline::queue::apply_patch(&file, &result, &backup)?;
    doc["circles"][0]["memo"] = json!("追加");
    assert!(eap_pipeline::queue::apply_patch(&file, &result, &backup).is_err());
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(file)?)?, doc);
    Ok(())
}

#[test]
fn auto_placed_pins_are_applied_per_circle_and_edited_circles_are_left_alone() -> Result<()> {
    use eap_pipeline::queue::{PinPatchReport, apply_pin_patches};
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("event");
    fs::create_dir(&dir)?;
    let file = dir.join("event.json");
    let doc = json!({
        "event_uid": "ev1", "event": {"name": "即売会"}, "unknown": 7,
        "circles": [
            {"name": "A", "space": "A-01"},
            {"name": "B", "space": "A-02"},
            {"name": "C", "space": "A-03", "pin_x": 0.9, "pin_y": 0.9}
        ]
    });
    fs::write(&file, serde_json::to_vec(&doc)?)?;
    let patch = |index: usize, x: f64, base: Value| json!({"circle_index": index, "base_circle": base, "changes": {"pin_x": x, "pin_y": 0.5}});
    let response = json!({
        "status": "ok",
        "circle_patches": [
            patch(0, 0.1, doc["circles"][0].clone()),
            // 解析のあとで利用者が B を編集した。
            patch(1, 0.2, json!({"name": "B", "space": "A-02", "memo": "古い内容"})),
            patch(2, 0.3, doc["circles"][2].clone())
        ]
    });
    let backups = tmp.path().join("backups");
    let report = apply_pin_patches(&file, &response, &backups)?;
    assert_eq!(
        report,
        PinPatchReport {
            applied: 2,
            skipped_changed: 1
        }
    );
    let saved: Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(saved["circles"][0]["pin_x"], 0.1);
    assert_eq!(saved["circles"][0]["pin_y"], 0.5);
    assert!(
        saved["circles"][1].get("pin_x").is_none(),
        "編集済みのサークルには書かない"
    );
    assert_eq!(saved["circles"][2]["pin_x"], 0.3);
    assert_eq!(saved["unknown"], 7, "未知のキーは残る");
    assert!(backups.is_dir(), "保存前のバックアップを残す");

    // 全員が編集済みなら保存しない（ファイルは 1 バイトも変わらない）。
    let before = fs::read(&file)?;
    let stale =
        json!({"status": "ok", "circle_patches": [patch(0, 0.9, doc["circles"][0].clone())]});
    assert_eq!(
        apply_pin_patches(&file, &stale, &backups)?,
        PinPatchReport {
            applied: 0,
            skipped_changed: 1
        }
    );
    assert_eq!(fs::read(&file)?, before);

    // 失敗した応答・別ファイル名・範囲外の番号は適用しない。
    assert!(apply_pin_patches(&file, &json!({"status": "error"}), &backups).is_err());
    assert!(apply_pin_patches(&dir.join("other.json"), &response, &backups).is_err());
    let out_of_range = json!({"status": "ok", "circle_patches": [patch(9, 0.1, json!({}))]});
    assert!(apply_pin_patches(&file, &out_of_range, &backups).is_err());
    assert_eq!(fs::read(&file)?, before);
    Ok(())
}

#[test]
fn read_only_diagnostics_do_not_wait_for_event_folder_jobs() {
    let job = |kind, payload| Job { kind, payload };
    let doctor = resource_of(&job(Kind::UnlimitedOcrDoctor, json!({})));
    let other = resource_of(&job(Kind::UnlimitedOcrDoctor, json!({})));
    assert_ne!(doctor, other, "診断は並列に流せる");
    assert_ne!(
        resource_of(&job(
            Kind::ParseSitePreview,
            json!({"url": "https://example.com"})
        )),
        resource_of(&job(
            Kind::ParseSitePreview,
            json!({"url": "https://example.com"})
        ))
    );
    // 自動ピン配置は、同じイベントの巡回・収集と同じ資源（`event.json` を更新する）。
    let place = resource_of(&job(
        Kind::AutoPlaceMapPins,
        json!({"event_json": concat!("D:", "/Data/events/EventA/event.json")}),
    ));
    let crawl = resource_of(&job(
        Kind::RunMainPipeline,
        json!({"output_dir": concat!("D:", "/Data/events/EventA/")}),
    ));
    assert_eq!(place, crawl);
    assert_eq!(place, concat!("d:", "/data/events/eventa"));
}

#[test]
#[ignore = "既存の Python 依存を使用"]
fn queued_python_reprocess_and_full_sync() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let event = tmp.path().join("events/sample");
    fs::create_dir_all(&event)?;
    let path = event.join("event.json");
    let data =
        json!({"event_uid":"ev1","event":{"name":"即売会","url":""},"circles":[],"unknown":42});
    fs::write(&path, serde_json::to_vec(&data)?)?;
    let queue = Queue::open(&tmp.path().join("q.db"))?;
    queue.enqueue(&Job{kind:Kind::RunMainPipeline,payload:json!({"project_root":root,"output_dir":event,"reprocess":true,"enable_twitter_catalog":true,"urls":["https://example.com/a","https://example.com/b"]})},1)?;
    queue.drain(1, |_, job| {
        let result = eap_pipeline::queue::run_job(job, &root, &test_python(), None)?;
        ensure!(result["mode"] != "multi_event" && result["returncode"] == 0);
        Ok(())
    })?;
    ensure!(
        queue.history()?.last().is_some_and(|r| r.2 == "done"),
        "再処理失敗"
    );
    let out = tmp.path().join("full.zip");
    execute(
        Job {
            kind: Kind::CreateMobileFullSyncZip,
            payload: json!({"project_root":tmp.path(),"zip_output_path":out}),
        },
        &root,
        &test_python(),
        None,
    )?;
    let mut zip = zip::ZipArchive::new(fs::File::open(out)?)?;
    let manifest: Value = serde_json::from_reader(zip.by_name("sync_bundle.json")?)?;
    assert_eq!(manifest["sync_mode"], "full");
    assert!(zip.by_name("asset_manifest.json").is_ok());
    Ok(())
}

#[test]
fn queue_logs_and_cancel() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let q = Queue::open(&tmp.path().join("q.db"))?;
    let id1 = q.enqueue(
        &Job {
            kind: Kind::Ping,
            payload: json!({}),
        },
        2,
    )?;
    let id2 = q.enqueue(
        &Job {
            kind: Kind::Ping,
            payload: json!({}),
        },
        2,
    )?;
    assert!(q.cancel(id1)?);
    let jobs = q.jobs()?;
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].2, "cancelled");

    let attempt = AtomicUsize::new(0);
    q.drain(1, |id, _| {
        assert_eq!(id, id2);
        ensure!(attempt.fetch_add(1, Ordering::SeqCst) > 0, "一時失敗");
        Ok(())
    })?;
    assert!(!q.cancel(id2)?);
    let logs = q.logs(Some(id2))?;
    assert!(
        logs.iter()
            .any(|l| l.2 == "error" && l.3.contains("一時失敗"))
    );
    assert!(logs.iter().any(|l| l.2 == "info" && l.3 == "完了"));
    Ok(())
}

#[test]
fn imaging_batch_thumbnails_and_dimensions() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut tasks = Vec::new();
    for i in 0..5 {
        let src = tmp.path().join(format!("src_{i}.png"));
        let dst = tmp.path().join(format!("dst_{i}.png"));
        image::RgbImage::new(128, 64).save(&src)?;
        tasks.push((src, dst, 32));
    }
    let count = eap_pipeline::imaging::batch_thumbnails(&tasks, 3)?;
    assert_eq!(count, 5);
    for (_, dst, _) in &tasks {
        assert_eq!(eap_pipeline::imaging::dimensions(dst)?, (32, 16));
    }
    Ok(())
}

#[test]
fn rust_mobile_zip_and_full_sync_zip() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let event_dir = root.join("events/ev1_dir");
    fs::create_dir_all(event_dir.join("circles"))?;
    fs::create_dir_all(event_dir.join("items"))?;
    fs::create_dir_all(event_dir.join("maps"))?;
    fs::create_dir_all(root.join("default_cuts"))?;

    image::RgbImage::new(16, 16).save(event_dir.join("event.jpg"))?;
    image::RgbImage::new(16, 16).save(event_dir.join("circles/a.jpg"))?;
    image::RgbImage::new(16, 16).save(event_dir.join("items/b.jpg"))?;
    image::RgbImage::new(16, 16).save(event_dir.join("maps/map_1.png"))?;
    image::RgbImage::new(16, 16).save(root.join("default_cuts/default.png"))?;
    fs::write(root.join("circle_master.json"), b"{\"circles\":[]}")?;
    fs::write(root.join("shared_settings.json"), b"{\"theme\":\"dark\"}")?;

    let event_json_path = event_dir.join("event.json");
    let event_doc = json!({
        "event_uid": "ev1",
        "event": {
            "name": "即売会",
            "date": "2026-12-30",
            "event_image_filename": "event.jpg",
            "maps": [{"filename": "maps/map_1.png"}]
        },
        "circles": [{
            "name": "A",
            "circle_cut_filename": "circles/a.jpg",
            "item_images": [{"path": "items/b.jpg"}],
            "items": [{
                "name": "本",
                "checked": 1
            }]
        }],
        "unknown": 42
    });
    fs::write(&event_json_path, serde_json::to_vec(&event_doc)?)?;

    let zip_no_shared = root.join("mobile_no_shared.zip");
    let report = execute(
        Job {
            kind: Kind::CreateMobileZip,
            payload: json!({
                "event_json": event_json_path,
                "output_dir": event_dir,
                "zip_output_path": zip_no_shared,
                "include_shared_settings": false,
                "project_root": root
            }),
        },
        root,
        Path::new(""),
        None,
    )?;
    assert_eq!(report["status"], "ok");
    assert_eq!(report["event_images"], 1);
    assert_eq!(report["circle_images"], 1);
    assert_eq!(report["item_images"], 1);
    assert_eq!(report["map_images"], 1);
    assert_eq!(report["default_cuts"], 0);

    let stage_dir = root.join("staged");
    fs::create_dir_all(&stage_dir)?;
    let staged = archive::stage(&fs::read(&zip_no_shared)?, "ev1", &stage_dir)?;
    assert_eq!(staged.event.to_value()["unknown"], 42);
    {
        let mut z = zip::ZipArchive::new(fs::File::open(&zip_no_shared)?)?;
        assert!(z.by_name("circle_master.json").is_err());
        let manifest: Value = serde_json::from_reader(z.by_name("asset_manifest.json")?)?;
        assert_eq!(manifest["format"], "eventtrail_asset_manifest");
        assert!(manifest["aliases"]["circles/a.jpg"].is_string());
    }

    let zip_with_shared = root.join("mobile_with_shared.zip");
    let shared_report = execute(
        Job {
            kind: Kind::CreateMobileZip,
            payload: json!({
                "event_json": event_json_path,
                "output_dir": event_dir,
                "zip_output_path": zip_with_shared,
                "include_shared_settings": true,
                "project_root": root
            }),
        },
        root,
        Path::new(""),
        None,
    )?;
    assert_eq!(shared_report["default_cuts"], 1);
    {
        let mut z = zip::ZipArchive::new(fs::File::open(&zip_with_shared)?)?;
        assert!(z.by_name("circle_master.json").is_ok());
    }

    let full_zip = root.join("full_sync.zip");
    let full_report = execute(
        Job {
            kind: Kind::CreateMobileFullSyncZip,
            payload: json!({
                "project_root": root,
                "zip_output_path": full_zip
            }),
        },
        root,
        Path::new(""),
        None,
    )?;
    assert_eq!(full_report["status"], "ok");
    assert_eq!(full_report["event_count"], 1);
    assert_eq!(full_report["default_cut_count"], 1);

    let mut z = zip::ZipArchive::new(fs::File::open(&full_zip)?)?;
    let bundle: Value = serde_json::from_reader(z.by_name("sync_bundle.json")?)?;
    assert_eq!(bundle["format"], "eventtrail_full_sync");
    assert_eq!(bundle["sync_mode"], "full");
    assert_eq!(bundle["event_count"], 1);
    assert_eq!(bundle["includes"]["circle_master"], true);
    assert_eq!(bundle["includes"]["default_cuts"], 1);
    assert_eq!(bundle["events"][0]["event_uid"], "ev1");
    assert!(z.by_name("asset_manifest.json").is_ok());
    assert!(z.by_name("circle_master.json").is_ok());
    assert!(z.by_name("default_cuts/default.png").is_ok());
    assert!(z.by_name("events/ev1_dir/event.json").is_ok());
    Ok(())
}

/// ショッピングアプリ（`shopping-app/lib/database.ts` の `resolveImportedAsset`）と同じ規則で参照を解決する。
/// 参照そのものがZIP内にあればそれを、無ければ `asset_manifest.aliases[参照]` を引く。
/// 解決先が `assets` に載っていればサイズとsha256も照合する。
fn app_resolves(
    zip: &mut zip::ZipArchive<fs::File>,
    manifest: &Value,
    reference: &str,
) -> Result<Vec<u8>> {
    use std::io::Read;
    let logical = reference.trim_start_matches('/');
    let target = if zip.by_name(logical).is_ok() {
        logical.to_owned()
    } else {
        manifest["aliases"][logical]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("参照 {reference} が解決できません"))?
    };
    let mut bytes = Vec::new();
    zip.by_name(&target)?.read_to_end(&mut bytes)?;
    let entry = manifest["assets"]
        .as_object()
        .and_then(|assets| assets.values().find(|a| a["path"] == target.as_str()));
    if let Some(entry) = entry {
        ensure!(entry["size"].as_u64() == Some(bytes.len() as u64));
        ensure!(entry["hash"].as_str() == Some(&eap_core::identity::sha256_hex(&bytes)[..]));
    }
    Ok(bytes)
}

#[tokio::test]
async fn mobile_zip_keeps_event_json_references_resolvable_for_the_app() -> Result<()> {
    // 実データには接頭辞なしの参照（`catalog_x.jpg`・`map_01.jpg`）と入れ子の参照がある。
    // event.json の参照はそのまま ZIP に入るので、alias の論理名も参照と一致していなければならない。
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let event_dir = root.join("events/ev_refs");
    fs::create_dir_all(event_dir.join("circles/sub"))?;
    fs::create_dir_all(event_dir.join("circles/other"))?;
    fs::create_dir_all(event_dir.join("items/sub"))?;
    fs::create_dir_all(event_dir.join("maps"))?;
    let write =
        |rel: &str, body: &[u8]| -> Result<()> { Ok(fs::write(event_dir.join(rel), body)?) };
    write("event.jpg", b"event-image")?;
    write("catalog_x.jpg", b"catalog-cut")?;
    write("map_01.jpg", b"map-top")?;
    write("circles/a.jpg", b"prefixed-cut")?;
    // 同名の別ファイルが別ディレクトリにあっても取り違えない。
    write("circles/sub/x.jpg", b"sub-x")?;
    write("circles/other/x.jpg", b"other-x")?;
    write("items/sub/book.png", b"nested-item")?;
    // 内容が同じ別名は1つの実体を共有し、論理名ごとにaliasを持つ。
    write("items/dup_a.png", b"same-bytes")?;
    write("items/dup_b.png", b"same-bytes")?;
    write("maps/map_2.png", b"map-nested")?;

    let event_doc = json!({
        "event_uid": "ev_refs",
        "event": {
            "name": "参照解決",
            "date": "2026-12-30",
            "event_image_filename": "event.jpg",
            "maps": [{"filename": "map_01.jpg"}, {"filename": "maps/map_2.png"}]
        },
        "circles": [
            {"name": "A", "circle_cut_filename": "catalog_x.jpg", "item_images": [{"path": "items/sub/book.png"}]},
            {"name": "B", "circle_cut_filename": "circles/a.jpg", "item_images": [{"path": "items/dup_a.png"}, {"path": "items/dup_b.png"}]},
            {"name": "C", "circle_cut_filename": "circles/sub/x.jpg", "item_images": []},
            {"name": "D", "circle_cut_filename": "circles/other/x.jpg", "item_images": []}
        ]
    });
    let event_json_path = event_dir.join("event.json");
    fs::write(&event_json_path, serde_json::to_vec(&event_doc)?)?;

    let zip_path = root.join("refs.zip");
    let report = execute(
        Job {
            kind: Kind::CreateMobileZip,
            payload: json!({
                "event_json": event_json_path,
                "output_dir": event_dir,
                "zip_output_path": zip_path,
                "include_shared_settings": false,
                "project_root": root
            }),
        },
        root,
        Path::new(""),
        None,
    )?;
    assert_eq!(report["circle_images"], 4);
    assert_eq!(report["item_images"], 3);
    // map_01.jpg はマップ参照と `map_*` の自動収集で2回数えられうるが、実体は1つ。
    assert!(report["map_images"].as_u64().unwrap_or(0) >= 2);

    let session = Session::new(LOCAL, Target::new("ev_refs"), Direction::Send, root.into())?;
    let (upload, download) = session.routers();
    let mobile_zip = event_zip(
        r#"{"event_uid":"ev_refs","event":{"name":"参照解決"},"circles":[]}"#,
        &[],
    )?;
    let (status, _) = request(
        upload.clone(),
        &session.qr(),
        Some(("application/octet-stream", &mobile_zip)),
    )
    .await?;
    assert_eq!(status, 202);
    let (upload_id, _) = session.pending().expect("端末のデータを受信");
    let outgoing = fs::read(&zip_path)?;
    assert!(archive::stage(&outgoing, "ev_refs", root).is_err());
    session.send(&upload_id, outgoing.clone().into())?;
    let (status, ready) = request(upload, &session.qr(), None).await?;
    assert_eq!(status, 200);
    let ready: Value = serde_json::from_slice(&ready)?;
    let url = ready["download_url"].as_str().expect("配信URL");
    let (status, body) = request(download, url, None).await?;
    assert_eq!(status, 200);
    assert_eq!(body, outgoing);

    // 配信された ZIP の参照をアプリと同じ規則で照合する。
    let mut zip = zip::ZipArchive::new(fs::File::open(&zip_path)?)?;
    let sent: Value = serde_json::from_reader(zip.by_name("event.json")?)?;
    let manifest: Value = serde_json::from_reader(zip.by_name("asset_manifest.json")?)?;
    // event.json の参照は変更しない。
    assert_eq!(sent["circles"][0]["circle_cut_filename"], "catalog_x.jpg");
    assert_eq!(sent["event"]["maps"][0]["filename"], "map_01.jpg");

    let references: Vec<(String, &[u8])> = vec![
        (
            "event_image/event.jpg".to_owned(),
            b"event-image".as_slice(),
        ),
        ("catalog_x.jpg".to_owned(), b"catalog-cut".as_slice()),
        ("map_01.jpg".to_owned(), b"map-top".as_slice()),
        ("maps/map_2.png".to_owned(), b"map-nested".as_slice()),
        ("circles/a.jpg".to_owned(), b"prefixed-cut".as_slice()),
        ("circles/sub/x.jpg".to_owned(), b"sub-x".as_slice()),
        ("circles/other/x.jpg".to_owned(), b"other-x".as_slice()),
        ("items/sub/book.png".to_owned(), b"nested-item".as_slice()),
        ("items/dup_a.png".to_owned(), b"same-bytes".as_slice()),
        ("items/dup_b.png".to_owned(), b"same-bytes".as_slice()),
    ];
    // event.json に書かれた全参照を、アプリと同じ規則で解決できること。
    for circle in sent["circles"].as_array().unwrap() {
        if let Some(cut) = circle["circle_cut_filename"].as_str() {
            references.iter().find(|(r, _)| r == cut).expect("fixture");
        }
    }
    for (reference, expected) in &references {
        let bytes = app_resolves(&mut zip, &manifest, reference)?;
        assert_eq!(&bytes, expected, "{reference} の内容が違います");
    }
    // 同名の別ファイルは別のaliasと別の実体になる。
    assert_ne!(
        manifest["aliases"]["circles/sub/x.jpg"],
        manifest["aliases"]["circles/other/x.jpg"]
    );
    // 内容が同じファイルは実体を1つにまとめ、論理名は両方残す。
    assert_eq!(
        manifest["aliases"]["items/dup_a.png"],
        manifest["aliases"]["items/dup_b.png"]
    );
    Ok(())
}

#[test]
fn mobile_zip_rejects_references_that_escape_the_event_folder() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let event_dir = root.join("events/ev_escape");
    fs::create_dir_all(&event_dir)?;
    fs::write(root.join("secret.jpg"), b"outside")?;
    let event_json_path = event_dir.join("event.json");
    fs::write(
        &event_json_path,
        serde_json::to_vec(&json!({
            "event_uid": "ev_escape",
            "event": {"name": "x"},
            "circles": [{"name": "A", "circle_cut_filename": "../../secret.jpg"}]
        }))?,
    )?;
    let result = execute(
        Job {
            kind: Kind::CreateMobileZip,
            payload: json!({
                "event_json": event_json_path,
                "output_dir": event_dir,
                "zip_output_path": root.join("escape.zip"),
                "include_shared_settings": false,
                "project_root": root
            }),
        },
        root,
        Path::new(""),
        None,
    );
    assert!(result.is_err());
    assert!(!root.join("escape.zip").exists());
    Ok(())
}

#[test]
#[ignore = "Python環境で実行"]
fn contract_rust_zip_matches_python_bridge() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let event_dir = root.join("events/ev_contract");
    fs::create_dir_all(event_dir.join("circles/sub"))?;
    fs::create_dir_all(event_dir.join("items"))?;
    image::RgbImage::new(16, 16).save(event_dir.join("circles/a.jpg"))?;
    image::RgbImage::new(17, 16).save(event_dir.join("catalog_x.jpg"))?;
    image::RgbImage::new(18, 16).save(event_dir.join("circles/sub/x.jpg"))?;
    image::RgbImage::new(19, 16).save(event_dir.join("items/b.png"))?;
    image::RgbImage::new(20, 16).save(event_dir.join("map_01.jpg"))?;
    let event_json_path = event_dir.join("event.json");
    // 接頭辞なし・入れ子・頒布物画像・マップの参照を含め、Python 版と alias が一致することを確かめる。
    let event_doc = json!({
        "event_uid": "ev_contract_1",
        "event": {"name": "契約テスト即売会", "date": "2026-12-30", "maps": [{"filename": "map_01.jpg"}]},
        "circles": [
            {"name": "A", "circle_cut_filename": "circles/a.jpg", "items": []},
            {"name": "B", "circle_cut_filename": "catalog_x.jpg", "item_images": [{"path": "items/b.png"}]},
            {"name": "C", "circle_cut_filename": "circles/sub/x.jpg", "items": []}
        ],
        "unknown": 99
    });
    fs::write(&event_json_path, serde_json::to_vec(&event_doc)?)?;

    let rust_zip = root.join("rust_mobile.zip");
    execute(
        Job {
            kind: Kind::CreateMobileZip,
            payload: json!({
                "event_json": event_json_path,
                "output_dir": event_dir,
                "zip_output_path": rust_zip,
                "include_shared_settings": false,
                "project_root": root
            }),
        },
        &repo_root,
        Path::new(""),
        None,
    )?;

    let py_zip = root.join("py_mobile.zip");
    let mut py_payload = tempfile::NamedTempFile::new()?;
    serde_json::to_writer(
        &mut py_payload,
        &json!({
            "event_json": event_json_path,
            "output_dir": event_dir,
            "zip_output_path": py_zip,
            "include_shared_settings": false,
            "project_root": root
        }),
    )?;
    let out = std::process::Command::new("py")
        .current_dir(&repo_root)
        .args([
            "-3.10",
            "-B",
            "-m",
            "src.commands.desktop_bridge",
            "--job",
            "create_mobile_zip",
            "--payload",
        ])
        .arg(py_payload.path())
        .output()?;
    ensure!(out.status.success(), "Python create_mobile_zip failed");

    let mut rz = zip::ZipArchive::new(fs::File::open(&rust_zip)?)?;
    let mut pz = zip::ZipArchive::new(fs::File::open(&py_zip)?)?;
    let rm: Value = serde_json::from_reader(rz.by_name("asset_manifest.json")?)?;
    let pm: Value = serde_json::from_reader(pz.by_name("asset_manifest.json")?)?;
    assert_eq!(rm["format"], pm["format"]);
    assert_eq!(rm["aliases"], pm["aliases"]);
    assert_eq!(rm["assets"], pm["assets"]);
    Ok(())
}

#[test]
fn x_catalog_extraction_shares_the_event_folder_resource_with_the_crawl() -> Result<()> {
    // 同じイベントの `event.json` を更新するジョブは一つずつ、別イベントは並列に流す。
    let crawl = |dir: &str| Job {
        kind: Kind::RunMainPipeline,
        payload: json!({"output_dir": dir}),
    };
    let extract = |file: &str, out: &str| Job {
        kind: Kind::ExtractTwitterCatalogs,
        payload: json!({"event_file": file, "output_dir": out}),
    };
    let crawl_a = resource_of(&crawl(concat!("D:", "/Data/events/EventA/")));
    assert_eq!(crawl_a, concat!("d:", "/data/events/eventa"));
    assert_eq!(
        resource_of(&extract(
            concat!("D:", r"\Data\events\EventA\event.json"),
            concat!("D:", "/Data/events/EventA/twitter_catalogs")
        )),
        crawl_a
    );
    assert_ne!(
        resource_of(&extract(
            concat!("D:", "/Data/events/EventB/event.json"),
            concat!("D:", "/x")
        )),
        crawl_a
    );
    // 検証ジョブは出力先を持たず、実行中の巡回の完了を待たない。
    assert_eq!(
        resource_of(&Job {
            kind: Kind::ValidateCrawl,
            payload: json!({"urls": ["https://example.com"]})
        }),
        ""
    );

    // キュー上でも、同じイベントのジョブは同時に running にならない。
    let tmp = tempfile::tempdir()?;
    let queue = Queue::open(&tmp.path().join("q.db"))?;
    let a = queue.enqueue(&crawl(concat!("D:", "/Data/events/EventA")), 1)?;
    let b = queue.enqueue(
        &extract(
            concat!("D:", "/Data/events/EventA/event.json"),
            concat!("D:", "/Data/events/EventA/twitter_catalogs"),
        ),
        1,
    )?;
    let running = AtomicUsize::new(0);
    let max_running = AtomicUsize::new(0);
    queue.drain(2, |_, _| {
        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
        max_running.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(300));
        running.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    })?;
    assert_eq!(max_running.load(Ordering::SeqCst), 1);
    for id in [a, b] {
        assert!(
            queue
                .history()?
                .iter()
                .rfind(|r| r.0 == id)
                .is_some_and(|r| r.2 == "done")
        );
    }
    Ok(())
}

// ---- Android 単一イベント同期の契約（shopping-app/lib/single-event-sync.ts と照合）----

/// 端末の `parseSingleEventSyncUploadUrl` と同じ規則で QR を解析する。
struct Pairing {
    uid: String,
    name: Option<String>,
    date: Option<String>,
    direction: String,
    token: String,
}
fn percent_decode(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 1..i + 3])?,
                16,
            )?);
            i += 3;
        } else {
            ensure!(bytes[i] != b'+', "+ は空白として解釈されるため使わない");
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(out)?)
}
fn parse_pairing_qr(qr: &str) -> Result<Pairing> {
    let rest = qr
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("http のみ"))?;
    let (host_port, path_query) = rest
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("パスなし"))?;
    let host: Ipv4Addr = host_port.split(':').next().unwrap_or_default().parse()?;
    ensure!(host.is_private() || host.is_loopback(), "LAN の IPv4 のみ");
    let (path, query) = path_query
        .split_once('?')
        .ok_or_else(|| anyhow::anyhow!("クエリなし"))?;
    ensure!(path == "upload");
    let mut map = std::collections::HashMap::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        ensure!(
            [
                "token",
                "mode",
                "target_uid",
                "target_name",
                "target_date",
                "direction"
            ]
            .contains(&key),
            "未対応のキー {key}"
        );
        ensure!(
            map.insert(key, percent_decode(value)?).is_none(),
            "{key} が重複"
        );
    }
    ensure!(map.get("mode").map(String::as_str) == Some("single-event-sync"));
    let direction = map.get("direction").cloned().unwrap_or_default();
    ensure!(direction == "send" || direction == "receive");
    let uid = map.get("target_uid").cloned().unwrap_or_default();
    ensure!(
        !uid.is_empty()
            && uid.len() <= 256
            && !uid.chars().any(|c| c.is_whitespace() || c.is_control())
    );
    let token = map.get("token").cloned().unwrap_or_default();
    ensure!(!token.is_empty() && token.len() <= 2048);
    for optional in ["target_name", "target_date"] {
        if let Some(v) = map.get(optional) {
            ensure!(v.encode_utf16().count() <= 512 && !v.chars().any(char::is_control));
        }
    }
    Ok(Pairing {
        uid,
        name: map.get("target_name").cloned(),
        date: map.get("target_date").cloned(),
        direction,
        token,
    })
}
fn event_zip(event_json: &str, files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("event.json", zip::write::FileOptions::default())?;
    zip.write_all(event_json.as_bytes())?;
    for (path, body) in files {
        zip.start_file(*path, zip::write::FileOptions::default())?;
        zip.write_all(body)?;
    }
    Ok(zip.finish()?.into_inner())
}
fn write_event(root: &DataRoot, dir: &str, json: &str) -> Result<std::path::PathBuf> {
    let live = root.events_dir().join(dir);
    fs::create_dir_all(&live)?;
    fs::write(live.join("event.json"), json)?;
    Ok(live)
}
/// GUI と同じ保存（読み込み時の指紋の照合・世代バックアップ・原子的な書込み）。
fn assign_and_save(root: &DataRoot, dir: &str) -> Result<(String, bool)> {
    let store = EventStore::new(root.events_dir());
    let mut loaded = store.load_by_name(dir)?;
    let (uid, changed) = assign_event_uid(&mut loaded.document, dir)?;
    if changed {
        save_event(
            &loaded.entry.json_path,
            &loaded.document,
            &SaveOptions {
                expected: ExpectedBase {
                    sha256: Some(loaded.sha256.clone()),
                    ..Default::default()
                },
                backup: Some(GenerationPolicy::new(root.generation_backups_dir(), 5)),
                style: Some(loaded.style),
            },
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    Ok((uid, changed))
}

#[tokio::test]
async fn qr_carries_encoded_name_and_date_and_the_server_accepts_it() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let name = "夏コミ 2026 & 新刊=100%";
    let target = Target::new("ev_abc-1").with_event(&format!("  {name}  "), "2026-06-01T10:00:00");
    let s = Session::new(LOCAL, target, Direction::Receive, tmp.path().into())?;
    let qr = s.qr();
    assert!(qr.is_ascii(), "QR の URL は ASCII のみ: {qr}");
    let pairing = parse_pairing_qr(&qr)?;
    assert_eq!(pairing.uid, "ev_abc-1");
    assert_eq!(
        pairing.name.as_deref(),
        Some(name),
        "前後の空白は除き、記号は符号化される"
    );
    assert_eq!(pairing.date.as_deref(), Some("2026-06-01"));
    assert_eq!(pairing.direction, "receive");
    assert!(pairing.token.len() >= 32);
    // 端末は QR の URL へそのまま POST する。名前・日付付きの URL をサーバーが受け付ける。
    let (up, _) = s.routers();
    let (status, body) = request(up, &qr, None).await?;
    assert_eq!(status, 202);
    assert_eq!(
        serde_json::from_slice::<Value>(&body)?["target_uid"],
        "ev_abc-1"
    );
    assert_eq!(s.target().name.as_deref(), Some(name));
    Ok(())
}
#[test]
fn qr_omits_values_the_phone_would_reject() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let qr_of = |name: &str, date: &str| -> Result<Pairing> {
        let target = Target::new("ev1").with_event(name, date);
        parse_pairing_qr(&Session::new(LOCAL, target, Direction::Send, tmp.path().into())?.qr())
    };
    // 符号化後 450 文字（日本語 50 文字）まで。超える名前は載せない（QR が高密度になり読めない）。
    let ok = qr_of(&"あ".repeat(50), "2026-06-01")?;
    assert_eq!(ok.name.as_deref().map(|n| n.chars().count()), Some(50));
    assert_eq!(qr_of(&"あ".repeat(51), "2026-06-01")?.name, None);
    assert_eq!(
        qr_of(&"a".repeat(450), "2026-06-01")?.name.map(|n| n.len()),
        Some(450)
    );
    assert_eq!(qr_of(&"a".repeat(451), "2026-06-01")?.name, None);
    assert_eq!(qr_of(&"😀".repeat(40), "2026-06-01")?.name, None);
    assert_eq!(qr_of("改行\nあり", "2026-06-01")?.name, None);
    assert_eq!(qr_of("   ", "2026-06-01")?.name, None);
    for date in ["", "令和8年6月1日", "2026/06/01", "2026-6-1", "20260601"] {
        assert_eq!(qr_of("イベント", date)?.date, None, "{date}");
    }
    let plain = qr_of("イベント", "2026-06-01")?;
    assert_eq!(
        (plain.name.as_deref(), plain.date.as_deref()),
        (Some("イベント"), Some("2026-06-01"))
    );
    Ok(())
}
#[test]
fn uid_is_assigned_once_saved_atomically_and_keeps_other_fields() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = DataRoot::new(tmp.path());
    let original = "{\n  \"event\": {\"name\": \"即売会\", \"date\": \"2026-06-01\", \"extra_event_key\": [1, 2]},\n  \"circles\": [{\"name\": \"A\", \"unknown_circle_key\": true}],\n  \"slug\": \"keep\",\n  \"metadata\": {\"note\": \"x\"}\n}\n";
    let live = write_event(&root, "no_uid", original)?;
    let (uid, changed) = assign_and_save(&root, "no_uid")?;
    assert!(changed);
    assert!(uid.starts_with("ev_") && uid.len() == 19, "{uid}");
    let saved: Value = serde_json::from_slice(&fs::read(live.join("event.json"))?)?;
    assert_eq!(saved["event_uid"], uid.as_str());
    let before: Value = serde_json::from_str(original)?;
    for key in ["event", "circles", "slug", "metadata"] {
        assert_eq!(saved[key], before[key], "{key} が変わった");
    }
    assert_eq!(saved.as_object().map(|o| o.len()), Some(5));
    // 原子的な書込みの一時ファイルが残らず、直前の内容が世代バックアップに残る。
    let names: Vec<_> = fs::read_dir(&live)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    assert_eq!(names, ["event.json"]);
    let backups: Vec<_> = walk(&root.generation_backups_dir());
    assert!(
        backups
            .iter()
            .any(|p| fs::read(p).is_ok_and(|b| b == original.as_bytes())),
        "保存前の内容が世代バックアップにある"
    );
    // 2 回目は同じ UID で、ファイルを書き換えない。
    let bytes = fs::read(live.join("event.json"))?;
    assert_eq!(assign_and_save(&root, "no_uid")?, (uid, false));
    assert_eq!(fs::read(live.join("event.json"))?, bytes);
    Ok(())
}
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(read) = fs::read_dir(dir) {
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}
#[test]
fn existing_identifier_is_never_replaced() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = DataRoot::new(tmp.path());
    write_event(
        &root,
        "keep",
        r#"{"event_uid":"keep-me","event":{"name":"A","event_id":"other"},"circles":[]}"#,
    )?;
    assert_eq!(assign_and_save(&root, "keep")?, ("keep-me".into(), false));
    // ルートに無く event.event_id だけにある ID は、同じ値をルートへ写す（別の ID を作らない）。
    let live = write_event(
        &root,
        "nested",
        r#"{"event":{"name":"B","event_id":"nested_1"},"circles":[]}"#,
    )?;
    assert_eq!(assign_and_save(&root, "nested")?, ("nested_1".into(), true));
    let saved: Value = serde_json::from_slice(&fs::read(live.join("event.json"))?)?;
    assert_eq!(saved["event_uid"], "nested_1");
    assert_eq!(saved["event"]["event_id"], "nested_1");
    // 空白だけのルート値は未設定として扱い、新しく決める。
    write_event(
        &root,
        "blank",
        r#"{"event_uid":"   ","event":{"name":"C"},"circles":[]}"#,
    )?;
    assert!(assign_and_save(&root, "blank")?.0.starts_with("ev_"));
    // 同期 UID に使えない既存 ID・文字列でないルート値は、書き換えずエラーにする。
    for (dir, json) in [
        (
            "space",
            r#"{"event_uid":"a b","event":{"name":"D"},"circles":[]}"#,
        ),
        (
            "dot",
            r#"{"event":{"name":"E","event_id":"a.b"},"circles":[]}"#,
        ),
        (
            "number",
            r#"{"event_uid":42,"event":{"name":"F"},"circles":[]}"#,
        ),
    ] {
        let live = write_event(&root, dir, json)?;
        assert!(assign_and_save(&root, dir).is_err(), "{dir}");
        assert_eq!(
            fs::read_to_string(live.join("event.json"))?,
            json,
            "{dir} は変更しない"
        );
    }
    Ok(())
}

#[test]
fn queue_log_appends_job_scoped_lines() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let queue = Queue::open(&tmp.path().join("q.db"))?;
    let id = queue.enqueue(
        &Job {
            kind: Kind::Ping,
            payload: json!({}),
        },
        1,
    )?;
    queue.log(id, "warn", &"長".repeat(900))?;
    let logs = queue.logs(Some(id))?;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].2, "warn");
    assert_eq!(
        logs[0].3.chars().count(),
        500,
        "ログは 500 文字までに収める"
    );
    Ok(())
}

/// `call_bridge` の挙動: 時間内に応答すれば結果を返し、超えたら子プロセスを止めて失敗にする。
/// 実行には Python（標準ライブラリだけ）が要る。
#[test]
fn bridge_call_returns_the_last_json_line_and_stops_a_child_that_does_not_answer() -> Result<()> {
    use eap_pipeline::queue::call_bridge;
    use std::time::{Duration, Instant};
    let python = std::env::var_os("LOCAL_CHECK_PYTHON").map_or_else(
        || std::path::PathBuf::from("python"),
        std::path::PathBuf::from,
    );
    let tmp = tempfile::tempdir()?;
    let commands = tmp.path().join("src").join("commands");
    fs::create_dir_all(&commands)?;
    fs::write(tmp.path().join("src").join("__init__.py"), "")?;
    fs::write(commands.join("__init__.py"), "")?;
    fs::write(
        commands.join("desktop_bridge.py"),
        r#"
import argparse, json, pathlib, sys, time
parser = argparse.ArgumentParser()
parser.add_argument("--job")
parser.add_argument("--payload")
args = parser.parse_args()
payload = json.loads(pathlib.Path(args.payload).read_text(encoding="utf-8"))
if payload.get("sleep"):
    time.sleep(payload["sleep"])
print("noise line before the result")
print(json.dumps({"status": "ok", "job": args.job, "echo": payload.get("echo")}))
"#,
    )?;

    // 時間内に応答: 最後の JSON 行が返る（前の行は読み飛ばす）。
    let ok = call_bridge(
        "probe_grok_search",
        &json!({"echo": "値"}),
        tmp.path(),
        &python,
        Some(Duration::from_secs(20)),
    )?;
    assert_eq!(ok["echo"], "値");
    assert_eq!(ok["job"], "probe_grok_search");

    // 応答が遅い: 上限で止めて失敗にする（待ち続けない）。
    let started = Instant::now();
    let error = call_bridge(
        "probe_grok_search",
        &json!({"sleep": 30}),
        tmp.path(),
        &python,
        Some(Duration::from_secs(1)),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("応答しませんでした"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

#[test]
fn locate_matches_the_identifier_used_for_assignment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = DataRoot::new(tmp.path());
    let a = write_event(
        &root,
        "a",
        r#"{"event_uid":"a1","event":{"name":"A"},"circles":[]}"#,
    )?;
    let b = write_event(
        &root,
        "b",
        r#"{"event":{"name":"B","event_id":"b1"},"circles":[]}"#,
    )?;
    write_event(&root, "c", r#"{"event":{"name":"C"},"circles":[]}"#)?;
    assert_eq!(locate(&root, "a1")?, a);
    assert_eq!(
        locate(&root, "b1")?,
        b,
        "ルート以外にだけある ID でも見つかる"
    );
    assert!(locate(&root, "ev_nothing").is_err());
    // UID 確定後は、UID 未設定だったイベントも見つかる。
    let (uid, _) = assign_and_save(&root, "c")?;
    assert_eq!(locate(&root, &uid)?, root.events_dir().join("c"));
    // 同じ UID が複数あれば、どちらへも反映しない。
    write_event(
        &root,
        "dup",
        r#"{"event_uid":"a1","event":{"name":"D"},"circles":[]}"#,
    )?;
    assert!(locate(&root, "a1").is_err());
    Ok(())
}
#[tokio::test]
async fn event_without_uid_syncs_after_assignment_and_shows_a_diff_before_applying() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = DataRoot::new(tmp.path());
    let pc = r#"{"event":{"name":"即売会","date":"2026-06-01"},"circles":[{"name":"A","space":"A-01","checked":0,"items":[{"name":"本","checked":0}]}]}"#;
    let live = write_event(&root, "uidless", pc)?;
    fs::create_dir_all(live.join("items"))?;
    fs::write(live.join("items/book.jpg"), b"old image")?;
    // 修正前の動作: UID が無いイベントは同期先として見つからない。
    assert!(locate(&root, "ev_x").is_err());
    let (uid, _) = assign_and_save(&root, "uidless")?;
    let store = EventStore::new(root.events_dir());
    let doc = store.load_by_name("uidless")?.document;
    let s = Session::new(
        LOCAL,
        Target::from_document(&uid, &doc),
        Direction::Receive,
        tmp.path().into(),
    )?;
    let pairing = parse_pairing_qr(&s.qr())?;
    assert_eq!(pairing.uid, uid);
    assert_eq!(pairing.name.as_deref(), Some("即売会"));
    assert_eq!(pairing.date.as_deref(), Some("2026-06-01"));
    // 端末が返す event.json は、PC が渡した root event_uid を持つ。購入状態・ピン・画像が変わっている。
    let mobile = format!(
        r#"{{"event_uid":"{uid}","event":{{"name":"即売会","date":"2026-06-01"}},"circles":[{{"name":"A","space":"A-01","checked":1,"pin_x":0.5,"pin_y":0.5,"map_number":1,"items":[{{"name":"本","checked":1,"image":"items/book.jpg"}}]}},{{"name":"新規","space":"B-02","items":[]}}]}}"#
    );
    let zip = event_zip(&mobile, &[("items/book.jpg", b"new image")])?;
    let (up, _) = s.routers();
    assert_eq!(
        request(up, &s.qr(), Some(("application/octet-stream", &zip)))
            .await?
            .0,
        202
    );
    let (id, stage) = s.pending().ok_or_else(|| anyhow::anyhow!("受信失敗"))?;
    let preview = Preview::new(&root, &stage)?;
    let diff = preview.diff(&stage)?;
    assert_eq!(diff.circles.added, ["B-02 新規"]);
    // 端末側で頒布物に画像が付いたので、頒布物は「変更」になる。
    assert_eq!(diff.items.changed, ["A-01 A / 本"]);
    assert_eq!(
        diff.purchase,
        ["A-01 A: サークル購入状態", "A-01 A / 本: 購入状態"]
    );
    assert_eq!(diff.map_pins, ["A-01 A"]);
    assert_eq!(diff.images.added, ["A-01 A / 本 画像"]);
    // プレビューを出しただけでは反映されない。確定（apply）してはじめて書き換わる。
    let before: Value = serde_json::from_slice(&fs::read(live.join("event.json"))?)?;
    assert_eq!(before["circles"][0]["checked"], 0);
    assert_eq!(fs::read(live.join("items/book.jpg"))?, b"old image");
    s.apply(&id, |incoming| {
        preview.publish(&root, incoming)?;
        Ok(())
    })?;
    let applied: Value = serde_json::from_slice(&fs::read(live.join("event.json"))?)?;
    assert_eq!(applied["circles"][0]["checked"], 1);
    assert_eq!(fs::read(live.join("items/book.jpg"))?, b"new image");
    assert_eq!(s.status(), "mobile-applied");
    Ok(())
}
#[test]
fn bind_reports_a_busy_port_instead_of_pretending_to_listen() -> Result<()> {
    // 18722 を先に占有しておくと、bind は理由付きのエラーを返し、18721 も掴んだままにしない。
    let tmp = tempfile::tempdir()?;
    let s = Session::new(
        LOCAL,
        Target::new("ev1"),
        Direction::Receive,
        tmp.path().into(),
    )?;
    let Ok(held) = std::net::TcpListener::bind((LOCAL, eap_pipeline::sync::UPLOAD_PORT)) else {
        // 開発機で実際の同期が動いているなら、その状態でもエラーが返ることだけを確かめる。
        assert!(s.bind().is_err());
        return Ok(());
    };
    let error = s
        .bind()
        .err()
        .ok_or_else(|| anyhow::anyhow!("使用中のポートで成功した"))?;
    let message = error.to_string();
    assert!(
        message.contains("18722") && message.contains("使用中"),
        "{message}"
    );
    assert!(
        std::net::TcpListener::bind((LOCAL, eap_pipeline::sync::DOWNLOAD_PORT)).is_ok(),
        "失敗した bind は 18721 を掴んだままにしない"
    );
    drop(held);
    Ok(())
}
