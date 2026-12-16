//! Android 単一イベント同期の画面側の流れ（実際の待受ポートと HTTP で検証する）。
//! 18721/18722 を使うため、テスト同士を直列にする。
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use eap_desktop::mobile_sync::{PreviewState, SyncStep};
use eap_desktop::state::AppState;
use eap_pipeline::sync::{DOWNLOAD_PORT, Direction, UPLOAD_PORT};
use serde_json::{Value, json};

static PORTS: Mutex<()> = Mutex::new(());
const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

/// UID の無い既存イベント（保存すると消えてしまう未知のキーも持つ）。
const PC_EVENT: &str = r#"{
  "event": {"name": "夏の即売会 2026", "date": "2026-06-01 (月)", "venue": "ホール"},
  "circles": [
    {"name": "A", "space": "A-01", "checked": 0, "items": [{"name": "本", "checked": 0}]}
  ],
  "metadata": {"note": "pc"},
  "unknown_top_level": {"keep": [1, 2, 3]}
}
"#;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("events").join("summer_20260601");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("event.json"), PC_EVENT).unwrap();
    fs::write(
        dir.path().join("config.yaml"),
        "text_llm_provider: openai\nmodels:\n  - gpt-5.4\n",
    )
    .unwrap();
    dir
}

fn state_of(dir: &Path) -> AppState {
    let mut state = AppState::load(dir.to_path_buf());
    // 端末からの接続はループバックで模擬する（検出した LAN の IP に依存させない）。
    state.local_ip = LOCAL;
    state.select_event(0).unwrap();
    state
}

fn ports_free() -> bool {
    [UPLOAD_PORT, DOWNLOAD_PORT]
        .iter()
        .all(|p| TcpListener::bind((LOCAL, *p)).is_ok())
}

/// 直前のテストの待受が止まり、ポートが空くのを待つ。使用中のままなら、原因を示して失敗させる。
fn wait_ports_free() {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ports_free() {
        assert!(
            Instant::now() < deadline,
            "同期用ポート {UPLOAD_PORT}/{DOWNLOAD_PORT} が使用中です。実際の同期を止めてからテストしてください"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn post(qr: &str, body: &[u8]) -> u16 {
    let rest = qr.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "POST /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    std::str::from_utf8(&response[9..12])
        .unwrap()
        .parse()
        .unwrap()
}

fn poll(qr: &str) -> Value {
    let (host, path) = qr.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    assert_eq!(&response[9..12], b"200");
    let start = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    serde_json::from_slice(&response[start..]).unwrap()
}

fn zip_with(event_json: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("event.json", zip::write::FileOptions::default())
        .unwrap();
    zip.write_all(event_json.as_bytes()).unwrap();
    for (path, body) in files {
        zip.start_file(*path, zip::write::FileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn read_event(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("events/summer_20260601/event.json")).unwrap())
        .unwrap()
}

#[test]
fn receive_flow_fixes_uid_polls_shows_diff_and_applies_only_after_confirmation() {
    let _lock = PORTS.lock().unwrap_or_else(|p| p.into_inner());
    wait_ports_free();
    let ws = workspace();
    let mut state = state_of(ws.path());

    // 開始: event_uid が event.json のルートに保存され、QR に UID・名前・開催日が載る。
    let qr = state.start_single_event_sync(Direction::Receive).unwrap();
    let handle = state.sync_session.clone().expect("セッション");
    let saved = read_event(ws.path());
    assert_eq!(saved["event_uid"], handle.event_uid.as_str());
    assert_eq!(saved["unknown_top_level"], json!({"keep": [1, 2, 3]}));
    assert_eq!(saved["event"]["name"], "夏の即売会 2026");
    assert!(qr.contains(&format!("target_uid={}", handle.event_uid)));
    assert!(qr.contains("target_date=2026-06-01&") || qr.ends_with("target_date=2026-06-01"));
    assert!(qr.contains("target_name=%E5%A4%8F%E3%81%AE%E5%8D%B3%E5%A3%B2%E4%BC%9A%202026"));
    assert!(!state.dirty, "UID の保存後は未保存の状態を残さない");

    // 受信待機中は何も起きない（自動確認は変化なし）。
    let (step, _) = state.sync_tick();
    assert!(matches!(step, SyncStep::Idle));
    assert_eq!(state.sync_ui.status, "waiting");
    assert!(state.confirm_sync().is_err(), "受信前の確定は拒否する");

    // 端末が QR の URL へ ZIP を POST する（購入・ピン・追加サークル・画像）。
    let mobile = format!(
        r#"{{"event_uid":"{}","event":{{"name":"夏の即売会 2026","date":"2026-06-01 (月)","venue":"ホール"}},
        "circles":[{{"name":"A","space":"A-01","checked":1,"pin_x":0.5,"pin_y":0.5,"map_number":1,
          "items":[{{"name":"本","checked":1,"image":"items/book.jpg"}}]}},
          {{"name":"新規","space":"B-02","items":[]}}],
        "metadata":{{"note":"pc"}},"unknown_top_level":{{"keep":[1,2,3]}}}}"#,
        handle.event_uid
    );
    assert_eq!(
        post(&qr, &zip_with(&mobile, &[("items/book.jpg", b"img")])),
        202
    );

    // 自動確認が受信を見つけ、差分の計算を依頼する。計算が終わるまで確定できない。
    let (step, changed) = state.sync_tick();
    assert!(changed);
    let SyncStep::Preview(request) = step else {
        panic!("差分計算の依頼が返らない")
    };
    assert_eq!(state.sync_ui.status, "pending");
    assert!(matches!(
        state.sync_ui.preview.as_ref().map(|p| &p.state),
        Some(PreviewState::Computing)
    ));
    assert!(state.confirm_sync().is_err());
    // 計算中に再度ポーリングしても、同じ受信の計算を重ねて依頼しない。
    assert!(matches!(state.sync_tick().0, SyncStep::Idle));

    state.finish_sync_preview(request.build());
    let Some(PreviewState::Ready(ready)) = state.sync_ui.preview.as_ref().map(|p| &p.state) else {
        panic!("差分を確認できる状態になっていない")
    };
    assert_eq!(ready.diff.circles.added, ["B-02 新規"]);
    assert_eq!(ready.diff.purchase.len(), 2);
    assert_eq!(ready.diff.map_pins, ["A-01 A"]);
    assert_eq!(ready.diff.images.added, ["A-01 A / 本 画像"]);
    // ここまでは PC のデータに触れていない。
    assert_eq!(read_event(ws.path())["circles"][0]["checked"], 0);

    // 未保存の編集があるときは、失われないよう反映を拒否する。
    state.dirty = true;
    let refused = state.confirm_sync().unwrap_err().to_string();
    assert!(refused.contains("未保存"), "{refused}");
    state.dirty = false;
    assert_eq!(read_event(ws.path())["circles"][0]["checked"], 0);

    // 利用者の確定で初めて反映される。反映前の内容はバックアップに残る。
    let message = state.confirm_sync().unwrap();
    assert!(message.contains("反映しました"), "{message}");
    let applied = read_event(ws.path());
    assert_eq!(applied["circles"][0]["checked"], 1);
    assert_eq!(applied["circles"].as_array().unwrap().len(), 2);
    assert_eq!(
        fs::read(ws.path().join("events/summer_20260601/items/book.jpg")).unwrap(),
        b"img"
    );
    let Some(PreviewState::Applied { backup }) = state.sync_ui.preview.as_ref().map(|p| &p.state)
    else {
        panic!("反映済みの表示になっていない")
    };
    let old: Value = serde_json::from_slice(&fs::read(backup.join("event.json")).unwrap()).unwrap();
    assert_eq!(old["circles"][0]["checked"], 0);
    assert_eq!(state.sync_ui.status, "mobile-applied");
    // 同じ受信内容は二重に反映できず、自動確認も終了する。
    assert!(state.confirm_sync().is_err());
    assert!(matches!(state.sync_tick().0, SyncStep::Stop));
    assert_eq!(poll(&qr)["state"], "mobile-applied");
    state.stop_single_event_sync();
}

#[test]
fn send_flow_previews_the_device_change_and_hands_pc_data_after_confirmation() {
    let _lock = PORTS.lock().unwrap_or_else(|p| p.into_inner());
    wait_ports_free();
    let ws = workspace();
    let mut state = state_of(ws.path());
    let qr = state.start_single_event_sync(Direction::Send).unwrap();
    let uid = state.sync_session.as_ref().unwrap().event_uid.clone();
    // 端末が自分の内容（購入済み・PC にないサークル付き）を QR の URL へ送る。
    let mobile = format!(
        r#"{{"event_uid":"{uid}","event":{{"name":"夏の即売会 2026","date":"2026-06-01 (月)","venue":"ホール"}},
        "circles":[{{"name":"A","space":"A-01","checked":1,"items":[{{"name":"本","checked":1}}]}},
        {{"name":"端末だけ","space":"C-03","items":[]}}],"metadata":{{"note":"pc"}}}}"#
    );
    assert_eq!(post(&qr, &zip_with(&mobile, &[])), 202);
    let SyncStep::Preview(request) = state.sync_tick().0 else {
        panic!("差分計算の依頼が返らない")
    };
    state.finish_sync_preview(request.build());
    let Some(PreviewState::Ready(ready)) = state.sync_ui.preview.as_ref().map(|p| &p.state) else {
        panic!("差分を確認できる状態になっていない")
    };
    // 送信では「端末がこう変わる」向き: 端末だけのサークルは削除、購入状態は PC の内容へ戻る。
    assert_eq!(ready.diff.circles.removed, ["C-03 端末だけ"]);
    assert_eq!(ready.diff.purchase.len(), 2);
    // 確定するまで端末へは渡さない（状態は pending のまま）。
    assert_eq!(
        state.sync_session.as_ref().unwrap().session.status(),
        "pending"
    );
    let path = ws.path().join("events/summer_20260601/event.json");
    let original = fs::read(&path).unwrap();
    let mut edited = read_event(ws.path());
    edited["circles"][0]["checked"] = json!(3);
    fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(
        state
            .confirm_sync()
            .unwrap_err()
            .to_string()
            .contains("PC 側のイベントが変更")
    );
    assert_eq!(
        state.sync_session.as_ref().unwrap().session.status(),
        "pending"
    );
    fs::write(path, original).unwrap();
    state.confirm_sync().unwrap();
    assert_eq!(
        state.sync_session.as_ref().unwrap().session.status(),
        "pc-ready"
    );
    // PC のデータは送信では書き換えない。
    assert_eq!(read_event(ws.path())["circles"][0]["checked"], 0);
    state.stop_single_event_sync();
}

#[test]
fn busy_port_is_reported_and_leaves_no_session_and_no_event_json_change() {
    let _lock = PORTS.lock().unwrap_or_else(|p| p.into_inner());
    wait_ports_free();
    let ws = workspace();
    let mut state = state_of(ws.path());
    let before = fs::read(ws.path().join("events/summer_20260601/event.json")).unwrap();

    // 18722 を他のアプリが使っている状態。成功と表示せず、理由付きでエラーにする。
    let held = TcpListener::bind((LOCAL, UPLOAD_PORT)).unwrap();
    let error = state
        .start_single_event_sync(Direction::Receive)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("18722") && error.contains("使用中"),
        "{error}"
    );
    assert!(state.sync_session.is_none());
    assert!(!state.dirty);
    assert_eq!(
        fs::read(ws.path().join("events/summer_20260601/event.json")).unwrap(),
        before,
        "開始に失敗したときは event.json を書き換えない"
    );
    assert!(
        read_event(ws.path()).get("event_uid").is_none(),
        "仮の UID が保存されていない"
    );
    assert!(
        state
            .current_event
            .as_ref()
            .unwrap()
            .document
            .extra()
            .get("event_uid")
            .is_none(),
        "メモリ上の仮の UID も捨てている"
    );

    // 解放されれば同じイベントで開始でき、そのとき初めて UID が保存される。
    drop(held);
    state.start_single_event_sync(Direction::Receive).unwrap();
    assert!(read_event(ws.path()).get("event_uid").is_some());
    state.stop_single_event_sync();
}

#[test]
fn existing_uid_is_kept_and_distribution_reports_a_busy_port() {
    let _lock = PORTS.lock().unwrap_or_else(|p| p.into_inner());
    wait_ports_free();
    let ws = workspace();
    let path = ws.path().join("events/summer_20260601/event.json");
    let with_uid = PC_EVENT.replacen('{', "{\n  \"event_uid\": \"ev_existing-1\",", 1);
    fs::write(&path, &with_uid).unwrap();
    let mut state = state_of(ws.path());
    state.start_single_event_sync(Direction::Receive).unwrap();
    assert_eq!(
        state.sync_session.as_ref().unwrap().event_uid,
        "ev_existing-1"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        with_uid,
        "既存の UID があれば書き換えない"
    );
    state.stop_single_event_sync();

    // 配布サーバー: 使用中のポートでは成功を表示せずエラーにする。
    let apk = ws.path().join("EventTrail.apk");
    fs::write(&apk, b"apk").unwrap();
    let held = TcpListener::bind((LOCAL, 0)).unwrap();
    let port = held.local_addr().unwrap().port();
    let error = state
        .start_file_distribution(&apk, port)
        .unwrap_err()
        .to_string();
    assert!(error.contains(&port.to_string()), "{error}");
    assert!(state.distribution_server.is_none());
    drop(held);
    state.start_file_distribution(&apk, port).unwrap();
    assert!(state.distribution_server.is_some());
    state.stop_file_distribution();
}
