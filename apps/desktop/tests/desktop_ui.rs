//! GPUI TestAppContext を使ったデスクトップアプリ結合テスト。
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::time::Instant;

use eap_core::event::{Circle, EventDocument};
use eap_core::purchase::PurchaseStatus;
use eap_core::record::Record;
use eap_desktop::app::{EventAutoPinApp, bind_app_keys};
use eap_desktop::mobile_sync::{PreviewState, ReadyPreview, SyncPreview};
use eap_desktop::state::{ActiveTab, CircleFilter};
use eap_pipeline::diff::SyncDiff;
use eap_pipeline::sync::{DOWNLOAD_PORT, Direction, UPLOAD_PORT};
use eap_store::events::{SaveOptions, save_event};
use gpui::TestAppContext;
use image::{Rgba, RgbaImage};
use serde_json::Value;

fn build_fixture_workspace(circle_count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let ev_dir = root.join("events").join("SampleEvent_20250501");
    fs::create_dir_all(ev_dir.join("maps")).expect("mkdir maps");
    fs::create_dir_all(ev_dir.join("cuts")).expect("mkdir cuts");

    // テスト用マップ画像・サークルカット画像を生成
    let mut map_img = RgbaImage::new(600, 400);
    for p in map_img.pixels_mut() {
        *p = Rgba([220, 230, 240, 255]);
    }
    map_img
        .save(ev_dir.join("maps").join("map_1.png"))
        .expect("save map");

    let mut cut_img = RgbaImage::new(128, 128);
    for p in cut_img.pixels_mut() {
        *p = Rgba([100, 150, 240, 255]);
    }
    cut_img
        .save(ev_dir.join("cuts").join("cut_0.png"))
        .expect("save cut");

    let mut ev_rec = Record::new();
    ev_rec.set("name", "GPUI テスト即売会");
    ev_rec.set("date", "2025-05-01");
    ev_rec.set("venue", "東京ビッグサイト");
    ev_rec.set(
        "maps",
        Value::Array(vec![Value::String("maps/map_1.png".into())]),
    );
    let mut doc = EventDocument::new(ev_rec);
    doc.extra_mut().set("event_uid", "ev_gpui_test_001");

    for i in 0..circle_count {
        let mut c = Record::new();
        c.set("name", format!("テストサークル_{i:04}"));
        c.set("penname", format!("作家_{i:04}"));
        c.set("space", format!("A-{:02}", (i % 99) + 1));
        c.set("checked", (i % 4) as i64);
        c.set("priority_color", ((i % 10) + 1) as i64);
        if i == 0 {
            c.set("circle_cut_filename", "cuts/cut_0.png");
            c.set("pin_x", 0.42);
            c.set("pin_y", 0.58);
            c.set("map_number", 1_i64);
        }
        doc.circles_mut().push(Circle::from(c));
    }

    save_event(&ev_dir.join("event.json"), &doc, &SaveOptions::default()).expect("save event");
    fs::write(
        root.join("config.yaml"),
        "text_llm_provider: openai\nmodels:\n  - gpt-5.4\n",
    )
    .expect("write config.yaml");
    dir
}

#[gpui::test]
fn desktop_app_renders_all_tabs_and_handles_large_circle_list(cx: &mut TestAppContext) {
    let fixture = build_fixture_workspace(1200);
    let root = fixture.path().to_path_buf();

    cx.update(bind_app_keys);
    let boot = Instant::now();
    let (view, visual_cx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(root, cx));
    visual_cx.run_until_parked();
    let boot_elapsed = boot.elapsed();

    // 初期状態: 1200 件のサークルとマップをロード済み
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.events.len(), 1);
        assert_eq!(app.state.events[0].circles_count, 1200);
        assert_eq!(app.state.map_slots.len(), 1);
        assert_eq!(app.state.selected_circle_index, Some(0));
    });

    // 6 タブすべてを切替・描画してパニックしないこと
    for tab in ActiveTab::ALL {
        view.update(visual_cx, |app, cx| {
            app.state.active_tab = tab;
            cx.notify();
        });
        visual_cx.run_until_parked();
    }

    // フィルタ・購入状態切替・過去出展検索・画像ビューア開閉
    view.update(visual_cx, |app, cx| {
        app.state.active_tab = ActiveTab::Circles;
        app.state.circle_filter = CircleFilter::Bought;
        let bought = app.state.filtered_circle_indices("");
        assert_eq!(bought.len(), 300);

        app.state.circle_filter = CircleFilter::All;
        assert_eq!(
            app.state.cycle_circle_status(0),
            Some(PurchaseStatus::Bought)
        );
        assert!(app.state.dirty);

        app.state.run_history_search("テストサークル_0999");
        let hist = app.state.history_result.as_ref().expect("history result");
        assert!(hist.total_matches >= 1);
        assert_eq!(hist.results[0].circle_name, "テストサークル_0999");

        app.open_circle_viewer(0, 0, cx);
        assert!(app.state.viewer.is_some());
        cx.notify();
    });
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        app.state.close_viewer();
        assert!(app.state.save_current_event().expect("save"));
        assert!(!app.state.dirty);
        cx.notify();
    });
    visual_cx.run_until_parked();

    assert!(
        boot_elapsed.as_secs() < 5,
        "1200 circles GPUI init took {boot_elapsed:?}"
    );
}

#[gpui::test]
fn selection_and_reload_keep_unsaved_purchases_and_pins(cx: &mut TestAppContext) {
    use eap_desktop::app::ReloadAll;

    let fixture = build_fixture_workspace(1);
    let root = fixture.path().to_path_buf();
    let first = root.join("events/SampleEvent_20250501/event.json");
    let second = root.join("events/ZOtherEvent");
    fs::create_dir(&second).unwrap();
    fs::copy(&first, second.join("event.json")).unwrap();
    let original = fs::read(&first).unwrap();

    cx.update(bind_app_keys);
    let (view, visual_cx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(root, cx));
    visual_cx.run_until_parked();
    let focus = view.read_with(visual_cx, |app, _| app.focus_handle.clone());
    visual_cx.update(|window, cx| window.focus(&focus, cx));
    view.update(visual_cx, |app, cx| {
        assert_eq!(app.state.selected_event_index, Some(0));
        assert_eq!(
            app.state.cycle_circle_status(0),
            Some(PurchaseStatus::Bought)
        );
        app.state.place_pin_for_selected(0.2, 0.8).unwrap();
        // 同じ行の再クリックは未保存状態を維持する。
        app.select_event_index(0, cx);
        assert_eq!(app.state.selected_event_index, Some(0));
        assert!(app.state.dirty);
    });
    visual_cx.dispatch_action(ReloadAll);
    view.read_with(visual_cx, |app, _| {
        assert!(app.state.dirty, "初回の再読込要求では破棄しない");
        assert!(
            app.state
                .banner
                .as_ref()
                .unwrap()
                .text
                .contains("再読み込みすると")
        );
    });
    assert_eq!(fs::read(&first).unwrap(), original);

    // 別イベントへの切替時は保留中の変更を自動フラッシュしてから切り替える。
    view.update(visual_cx, |app, cx| {
        app.select_event_index(1, cx);
        assert!(!app.state.dirty);
        assert_eq!(app.state.selected_event_index, Some(1));
    });
    let persisted: Value = serde_json::from_slice(&fs::read(first).unwrap()).unwrap();
    assert_eq!(persisted["circles"][0]["checked"], 1);
    assert_eq!(persisted["circles"][0]["pin_x"], 0.2);
    assert_eq!(persisted["circles"][0]["pin_y"], 0.8);
}

#[gpui::test]
fn queue_form_follows_the_selected_event_and_enqueues_the_bridge_contract(cx: &mut TestAppContext) {
    let fixture = build_fixture_workspace(3);
    let root = fixture.path().to_path_buf();
    let event_dir = root
        .join("events")
        .join("SampleEvent_20250501")
        .to_string_lossy()
        .replace('\\', "/");

    cx.update(bind_app_keys);
    let (view, visual_cx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(root, cx));
    visual_cx.run_until_parked();

    // 出力先・開催日は選択イベントから入る。URL は未保存なので空で、そのままでは実行できない。
    view.read_with(visual_cx, |app, cx| {
        assert_eq!(app.crawl_output_input.read(cx).text(), event_dir);
        assert_eq!(app.crawl_date_input.read(cx).text(), "2025-05-01");
        assert_eq!(app.crawl_days_before_input.read(cx).text(), "30");
        assert_eq!(app.crawl_days_after_input.read(cx).text(), "7");
        let check = app.crawl_form(cx).check();
        assert!(
            check
                .errors
                .iter()
                .any(|e| e.contains("巡回対象URLを1件以上")),
            "{check:?}"
        );
    });

    // キュー画面（入力チェックの表示を含む）を描画してもパニックしない。
    view.update(visual_cx, |app, cx| {
        app.state.active_tab = ActiveTab::Queue;
        cx.notify();
    });
    visual_cx.run_until_parked();

    // URL を入れると実行可能になり、契約どおりの送信内容がキューへ入る。
    view.update(visual_cx, |app, cx| {
        app.crawl_url_input.update(cx, |input, cx| {
            input.set_text("https://example.com/a, https://example.com/b", cx)
        });
        let form = app.crawl_form(cx);
        assert!(form.check().is_ok(), "{:?}", form.check());
        let id = app.state.enqueue_run_pipeline(&form).expect("enqueue");
        let job = app
            .state
            .queue_jobs
            .iter()
            .find(|job| job.id == id)
            .expect("登録したジョブが一覧にある");
        assert_eq!(job.kind, "run_main_pipeline");
        assert_eq!(job.state, "queued");
        assert_eq!(job.resource, event_dir.to_lowercase());
        assert_eq!(app.state.selected_job_id, Some(id));

        // 収集オプションの切替は送信内容へ反映される。
        app.state.crawl_options.reprocess = true;
        app.state.crawl_options.cycle_grok_mode();
        let reprocess_form = app.crawl_form(cx);
        assert!(reprocess_form.options.reprocess);
        assert_eq!(reprocess_form.options.grok_search_mode, "build");
        cx.notify();
    });
    visual_cx.run_until_parked();

    // 別のイベントへ切り替えない限り、編集した入力は上書きされない。
    view.update(visual_cx, |app, cx| {
        app.sync_event_meta_inputs(cx);
        assert_eq!(
            app.crawl_url_input.read(cx).text(),
            "https://example.com/a, https://example.com/b"
        );
        // 「選択イベントの値に戻す」で入力と収集オプションが保存値へ戻る。
        app.reset_crawl_form(cx);
        assert_eq!(app.crawl_url_input.read(cx).text(), "");
        assert!(!app.state.crawl_options.reprocess);
    });
}

/// 同期画面: QR のネイティブ描画と、受信前後の各表示（待機・計算中・差分・失敗・反映済み）。
#[gpui::test]
fn mobile_tab_renders_qr_and_every_preview_state(cx: &mut TestAppContext) {
    // 実際のポートを使うので、実同期が動いている環境ではこのテストを実行しない。
    assert!(
        [UPLOAD_PORT, DOWNLOAD_PORT]
            .iter()
            .all(|p| std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, *p)).is_ok()),
        "同期用ポートが使用中です。実際の同期を止めてからテストしてください"
    );
    let fixture = build_fixture_workspace(3);
    let root = fixture.path().to_path_buf();
    cx.update(bind_app_keys);
    let (view, visual_cx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(root, cx));
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        app.state.local_ip = std::net::Ipv4Addr::LOCALHOST;
        app.state.active_tab = ActiveTab::Mobile;
        app.state
            .start_single_event_sync(Direction::Receive)
            .expect("同期開始");
        cx.notify();
    });
    visual_cx.run_until_parked();

    let diff = SyncDiff {
        purchase: (0..20)
            .map(|i| format!("A-{i:02} サークル: 購入状態"))
            .collect(),
        circles: eap_pipeline::diff::Changes {
            added: vec!["B-01 新規".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    let states = [
        PreviewState::Computing,
        PreviewState::Ready(Box::new(ReadyPreview {
            diff,
            preview: None,
        })),
        PreviewState::Ready(Box::new(ReadyPreview {
            diff: SyncDiff::default(),
            preview: None,
        })),
        PreviewState::Failed("検証に失敗".into()),
        PreviewState::Applied {
            backup: fixture.path().join("backup"),
        },
    ];
    for state in states {
        view.update(visual_cx, |app, cx| {
            app.state.sync_ui.preview = Some(SyncPreview {
                upload_id: "u1".into(),
                state,
            });
            cx.notify();
        });
        visual_cx.run_until_parked();
    }
    // 終了状態（QR は出さず、状態だけ示す）。
    view.update(visual_cx, |app, cx| {
        app.state.sync_ui.status = "expired";
        cx.notify();
    });
    visual_cx.run_until_parked();
    view.update(visual_cx, |app, _| app.state.stop_single_event_sync());
}

/// 旧版にあって新版へ移した機能の画面側: 画像ビューアのキー操作とサークル跨ぎ、お気に入り・ジャンルの保存、
/// 設定のモデル一覧・更新、キューのサイト解析プレビュー、マップの自動配置の予約、多重起動の通知。
#[gpui::test]
fn migrated_features_work_through_the_real_views(cx: &mut TestAppContext) {
    use eap_desktop::app::{ViewerNext, ViewerPrev, ZoomChange};
    use eap_desktop::features::{CatalogState, UpdateState};
    use eap_pipeline::model_catalog::ModelCatalog;
    use eap_pipeline::update::UpdateInfo;

    let fixture = build_fixture_workspace(3);
    let root = fixture.path().to_path_buf();
    let event_dir = root.join("events").join("SampleEvent_20250501");
    // サークル 0 と 2 に画像を 1 枚ずつ（1 は画像なし）。
    let mut cut2 = RgbaImage::new(64, 64);
    for p in cut2.pixels_mut() {
        *p = Rgba([200, 80, 80, 255]);
    }
    cut2.save(event_dir.join("cuts").join("cut_2.png"))
        .expect("save cut2");
    let json_path = event_dir.join("event.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&json_path).unwrap()).unwrap();
    doc["circles"][2]["circle_cut_filename"] = Value::String("cuts/cut_2.png".into());
    fs::write(&json_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();

    cx.update(bind_app_keys);
    let (view, visual_cx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(root, cx));
    visual_cx.run_until_parked();
    let focus = view.read_with(visual_cx, |app, _| app.focus_handle.clone());
    visual_cx.update(|window, cx| window.focus(&focus, cx));

    // 画像ビューア: ←→ キーで、画像の無いサークルを飛ばして前後のサークルへ移る（先頭・末尾では止まる）。
    view.update(visual_cx, |app, cx| {
        app.open_circle_viewer(0, 0, cx);
        assert_eq!(app.state.viewer.as_ref().and_then(|v| v.circle()), Some(0));
    });
    visual_cx.run_until_parked();
    visual_cx.simulate_keystrokes("right");
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.viewer.as_ref().and_then(|v| v.circle()), Some(2));
        assert_eq!(
            app.state.selected_circle_index,
            Some(2),
            "一覧の選択も追従する"
        );
    });
    visual_cx.simulate_keystrokes("right");
    view.read_with(visual_cx, |app, _| {
        assert_eq!(
            app.state.viewer.as_ref().and_then(|v| v.circle()),
            Some(2),
            "末尾では動かない"
        );
    });
    visual_cx.dispatch_action(ViewerPrev);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.viewer.as_ref().and_then(|v| v.circle()), Some(0));
    });
    view.update(visual_cx, |app, cx| {
        app.zoom_viewer(ZoomChange::In, cx);
        assert!(app.state.viewer.as_ref().unwrap().zoom > 1.0);
        app.zoom_viewer(ZoomChange::Reset, cx);
        assert!((app.state.viewer.as_ref().unwrap().zoom - 1.0).abs() < f32::EPSILON);
    });
    visual_cx.run_until_parked();
    visual_cx.dispatch_action(ViewerNext);
    visual_cx.simulate_keystrokes("escape");
    view.read_with(visual_cx, |app, _| {
        assert!(app.state.viewer.is_none(), "Esc で閉じる")
    });
    // ビューアを開いていないときの ←→ は何もしない（文字入力の移動を奪わない）。
    visual_cx.simulate_keystrokes("right");
    view.read_with(visual_cx, |app, _| assert!(app.state.viewer.is_none()));

    // お気に入り・ジャンル: 押した時点でサークルマスターへ保存され、別のサークルの値を壊さない。
    view.update(visual_cx, |app, cx| {
        app.select_circle_index(1, cx);
        app.toggle_favorite(1, cx);
        app.circle_genre_input
            .update(cx, |input, cx| input.set_text("小説", cx));
        app.save_genre_from_input(cx);
        assert!(
            app.state.banner.as_ref().is_some_and(|b| !b.is_error),
            "{:?}",
            app.state.banner
        );
    });
    let master: Value =
        serde_json::from_slice(&fs::read(fixture.path().join("circle_master.json")).unwrap())
            .unwrap();
    assert_eq!(master["circles"]["テストサークル_0001"]["favorite"], true);
    assert_eq!(master["circles"]["テストサークル_0001"]["genre"], "小説");
    view.update(visual_cx, |app, cx| {
        app.select_circle_index(0, cx);
        app.select_circle_index(1, cx);
        assert_eq!(
            app.circle_genre_input.read(cx).text(),
            "小説",
            "選び直すと保存済みの値が入る"
        );
    });

    // 設定: 取得済みのモデル一覧と更新の各状態を描画できる。
    view.update(visual_cx, |app, cx| {
        app.state.active_tab = ActiveTab::Settings;
        app.state.extras.catalog = CatalogState::Done(Box::new(
            ModelCatalog::from_response(&serde_json::json!({
                "models": [{"provider": "openai", "id": "gpt-5.6-luna", "availability": "available"}],
                "errors": [{"provider": "gemini", "status": "permission_denied"}],
                "providers_queried": ["openai", "gemini"], "providers_without_key": ["xai"]
            }))
            .unwrap(),
        ));
        assert_eq!(app.state.catalog_models("api:openai").len(), 1);
        app.state.extras.update = UpdateState::Checked(UpdateInfo {
            current: "0.1.54".into(),
            latest: "0.1.55".into(),
            url: "https://github.com/ttttdiva/Event-AutoPin/releases/download/desktop-v0.1.55/EventAutoPin.exe".into(),
            notes: "テスト".into(),
            available: true,
        });
        cx.notify();
    });
    visual_cx.run_until_parked();
    view.update(visual_cx, |app, cx| {
        app.state.extras.update = UpdateState::Failed("通信できません".into());
        app.state.extras.catalog = CatalogState::Failed("timeout".into());
        cx.notify();
    });
    visual_cx.run_until_parked();

    // キュー: 保存済みのサイト解析プレビューを一覧と修正指示つきで描画し、再解析を予約できる。
    let preview_path = eap_desktop::features::preview_path(fixture.path());
    eap_pipeline::site_preview::SitePreview::from_response(
        &serde_json::json!({"status": "ok", "adapter_type": "GenericAdapter", "html_context": "<t/>",
            "circles": [{"name": "A", "space": "A-01"}, {"name": "B", "space": "A-02"}]}),
        "https://example.com/e",
        None,
    )
    .unwrap()
    .save(&preview_path)
    .unwrap();
    view.update(visual_cx, |app, cx| {
        app.state.reload_preview();
        app.state.active_tab = ActiveTab::Queue;
        cx.notify();
    });
    visual_cx.run_until_parked();
    view.update(visual_cx, |app, cx| {
        app.preview_feedback_input
            .update(cx, |input, cx| input.set_text("日付を直して", cx));
        let id = app
            .state
            .enqueue_reparse("日付を直して")
            .expect("再解析を予約");
        assert!(
            app.state
                .queue_jobs
                .iter()
                .any(|j| j.id == id && j.kind == "reparse_with_feedback")
        );
    });

    // マップ: 自動配置は保存済みの内容を基準にするので、未保存のあいだは予約できない。
    view.update(visual_cx, |app, cx| {
        app.state.active_tab = ActiveTab::Map;
        app.state.cycle_circle_status(0);
        assert!(app.state.enqueue_auto_place(1).is_err());
        app.state.save_current_event().expect("save");
        let id = app.state.enqueue_auto_place(1).expect("自動配置を予約");
        assert!(
            app.state
                .queue_jobs
                .iter()
                .any(|j| j.id == id && j.kind == "auto_place_map_pins")
        );
        cx.notify();
    });
    visual_cx.run_until_parked();

    // 多重起動の通知ウィンドウは描画でき、案内文にロックの場所が入る。
    let lock = std::path::Path::new(".runtime/eap/instance.lock");
    let (_notice, notice_cx) =
        cx.add_window_view(move |_window, _cx| eap_desktop::notice::already_running(lock));
    notice_cx.run_until_parked();
}

/// 旧 Tauri UI 再現の操作面回帰テスト: Alt+1〜6・Ctrl+Tab・↑↓/Enter/Esc・優先度1〜4・
/// サークル展開ドロワー＋自動保存・マップのピンホバー/ドラッグ/校正点/ピン追加モーダル/マップ切替。
#[gpui::test]
fn rebuilt_ui_shortcuts_circles_drawer_and_map_interactions(cx: &mut TestAppContext) {
    use eap_desktop::app::{
        CircleNext, CirclePrev, CloseOverlay, NextTab, PrevTab, PriorityPick3, Tab1, Tab2, Tab3,
        Tab4, Tab5, Tab6, ToggleCircleExpand, ViewerNext, ViewerPrev,
    };
    use eap_desktop::state::{CatalogFilter, MapCircleFilter, MapMode, MapPinDragState};

    let fixture = build_fixture_workspace(8);
    let root = fixture.path().to_path_buf();
    let event_dir = root.join("events").join("SampleEvent_20250501");
    // 2枚目のマップ画像を追加して ←/→ マップ切替を検証する。
    let mut map2 = RgbaImage::new(500, 350);
    for p in map2.pixels_mut() {
        *p = Rgba([200, 215, 235, 255]);
    }
    map2.save(event_dir.join("maps").join("map_2.png"))
        .expect("save map2");

    cx.update(bind_app_keys);
    let (view, visual_cx) = cx.add_window_view(move |_window, cx| EventAutoPinApp::new(root, cx));
    visual_cx.run_until_parked();
    let focus = view.read_with(visual_cx, |app, _| app.focus_handle.clone());
    visual_cx.update(|window, cx| window.focus(&focus, cx));

    // Alt+1〜6 と Ctrl+Tab / Ctrl+Shift+Tab で全タブを正しく移動できる。
    visual_cx.dispatch_action(Tab2);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Circles);
    });
    visual_cx.dispatch_action(Tab3);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Map);
    });
    visual_cx.dispatch_action(Tab4);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::History);
    });
    visual_cx.dispatch_action(Tab5);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Mobile);
    });
    visual_cx.dispatch_action(Tab6);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Settings);
    });
    visual_cx.dispatch_action(Tab1);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Queue);
    });
    visual_cx.dispatch_action(NextTab);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Circles);
    });
    visual_cx.dispatch_action(PrevTab);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_tab, ActiveTab::Queue);
    });

    // サークルタブ: ↑/↓ 移動・Enter で展開ドロワー開閉・Esc で閉じる・優先度ドロップダウン 1〜4・
    // イベントメモ/予算パネル展開・フィルタ切替がすべて動作し描画できる。
    visual_cx.dispatch_action(Tab2);
    visual_cx.dispatch_action(CircleNext);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.selected_circle_index, Some(1));
    });
    visual_cx.dispatch_action(CirclePrev);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.selected_circle_index, Some(0));
    });
    visual_cx.dispatch_action(ToggleCircleExpand);
    visual_cx.run_until_parked();
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.expanded_circle_index, Some(0));
    });

    // 優先度ドロップダウンを開き、旧版のキー 3（中 = 11）で即時変更できる。
    view.update(visual_cx, |app, cx| {
        app.open_priority_dropdown(0, (300.0, 200.0), cx);
        app.state.event_memo_expanded = true;
        app.state.budget_panel_expanded = true;
        app.state.set_check_filters_except_skipped();
        app.state.catalog_filter = CatalogFilter::HasCut;
        cx.notify();
    });
    visual_cx.run_until_parked();
    visual_cx.dispatch_action(PriorityPick3);
    view.read_with(visual_cx, |app, _| {
        assert!(app.state.priority_dropdown.is_none());
        assert_eq!(
            app.state.selected_circle().unwrap().effective_priority(),
            11
        );
    });
    visual_cx.dispatch_action(CloseOverlay);
    view.read_with(visual_cx, |app, _| {
        assert!(
            app.state.expanded_circle_index.is_none(),
            "Esc で展開ドロワーを閉じる"
        );
    });

    // マップタブ: マップ2枚を ←/→ で切替、ピンホバー・ドラッグ・校正点・ピン追加モーダル描画と Esc。
    visual_cx.dispatch_action(Tab3);
    visual_cx.run_until_parked();
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.map_slots.len(), 2);
        assert_eq!(app.state.active_map_index, 0);
    });
    visual_cx.dispatch_action(ViewerNext);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_map_index, 1);
    });
    visual_cx.dispatch_action(ViewerPrev);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.active_map_index, 0);
    });

    view.update(visual_cx, |app, cx| {
        let (sp, _, _) = app.state.add_calibration_from_pin(0).expect("add cal");
        assert_eq!(sp, "A-01");
        app.state.map_hovered_pin = Some(0);
        app.state.map_circle_filter = MapCircleFilter::Placed;
        cx.notify();
    });
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        app.state.map_hovered_pin = None;
        app.state.map_dragging_pin = Some(MapPinDragState {
            circle_index: 0,
            start_x: 0.42,
            start_y: 0.58,
            current_x: 0.50,
            current_y: 0.60,
        });
        app.state.map_pin_add_modal = Some((0.7, 0.3));
        app.state.map_mode = MapMode::PlacePin;
        app.state.map_circle_filter = MapCircleFilter::All;
        cx.notify();
    });
    visual_cx.run_until_parked();

    // Esc 階層でドラッグ → ピン追加モーダル → 配置モードが順に解除される。
    visual_cx.dispatch_action(CloseOverlay);
    view.read_with(visual_cx, |app, _| {
        assert!(app.state.map_dragging_pin.is_none());
        assert!(app.state.map_pin_add_modal.is_some());
    });
    visual_cx.dispatch_action(CloseOverlay);
    view.read_with(visual_cx, |app, _| {
        assert!(app.state.map_pin_add_modal.is_none());
        assert_eq!(app.state.map_mode, MapMode::PlacePin);
    });
    visual_cx.dispatch_action(CloseOverlay);
    view.read_with(visual_cx, |app, _| {
        assert_eq!(app.state.map_mode, MapMode::SelectPin);
    });
}
