#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Parser;
use eap_desktop::app::{EventAutoPinApp, bind_app_keys};
use eap_desktop::notice;
use eap_desktop::state::{ActiveTab, AppState, resolve_startup_paths};
use eap_store::instance_lock::InstanceLock;
use eap_store::{DataRoot, StoreError};
use gpui::{
    App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

#[derive(Debug, Parser)]
#[command(
    name = "event-autopin-desktop",
    about = "Event AutoPin GPUI デスクトップアプリ"
)]
struct Cli {
    /// データルート（events/, config.yaml, circle_master.json 等を含むディレクトリ）
    #[arg(long)]
    project_root: Option<PathBuf>,

    /// 自動スモーク確認用: 指定ミリ秒後に各タブを巡回して正常終了する
    #[arg(long)]
    smoke_exit_ms: Option<u64>,

    /// スモーク確認の JSON レポート出力先（リリースビルド等のコンソール無し環境向け）
    #[arg(long)]
    smoke_report: Option<PathBuf>,

    /// 自動スモーク確認用: 巡回後に留まるタブ（queue/circles/map/history/mobile/settings/catalog-notices）
    #[arg(long)]
    smoke_tab: Option<String>,

    /// 自動スモーク確認用: 選択するイベントの番号（0 起点）
    #[arg(long)]
    smoke_event: Option<usize>,

    /// 自動スモーク確認用: お品書き詳細で開く投稿ID
    #[arg(long)]
    smoke_catalog_post: Option<String>,

    /// 自動スモーク確認用: お品書き詳細で表示する media_id（省略時は先頭のページ）
    #[arg(long)]
    smoke_catalog_media: Option<String>,

    /// 自動スモーク確認用: お品書き詳細の拡大率（1.0〜4.0）
    #[arg(long)]
    smoke_catalog_zoom: Option<f32>,

    /// 自動スモーク確認用: 全イベントのお品書き状態を走査してレポートへ出す
    #[arg(long)]
    smoke_scan_events: bool,

    /// 自動スモーク確認用: 未紐付けのお品書きを手動でこのイベントへ関連付ける（画面と同じ経路）
    #[arg(long)]
    smoke_catalog_confirm: Option<String>,

    /// 自動スモーク確認用: 手動の関連付けを外す（画面と同じ経路）
    #[arg(long)]
    smoke_catalog_unlink: Option<String>,

    /// 自動スモーク確認用: ウィンドウを画面外に作る（利用者のデスクトップに出さない）
    #[arg(long)]
    smoke_offscreen: bool,

    /// 自動スモーク確認用: 参照のQR待受を開始し、端末が読むURLをこのファイルへ書く
    #[arg(long)]
    smoke_catalog_pair: Option<PathBuf>,

    /// 自動スモーク確認用: LAN IP の代わりに使う待受アドレス（adb reverse で端末から loopback 接続する）
    #[arg(long)]
    smoke_local_ip: Option<std::net::Ipv4Addr>,
}

/// 自動スモーク確認用のタブ名を解決する（不明な名前は受け付けない）。
fn smoke_tab(name: &str) -> Option<ActiveTab> {
    match name.trim().to_ascii_lowercase().as_str() {
        "queue" => Some(ActiveTab::Queue),
        "circles" => Some(ActiveTab::Circles),
        "map" => Some(ActiveTab::Map),
        "history" => Some(ActiveTab::History),
        "mobile" => Some(ActiveTab::Mobile),
        "settings" => Some(ActiveTab::Settings),
        "catalog-notices" | "catalog" => Some(ActiveTab::CatalogNotices),
        _ => None,
    }
}

fn env_text(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn main() {
    let boot_start = Instant::now();
    let cli = Cli::parse();
    let smoke_exit_ms = cli.smoke_exit_ms.or_else(|| {
        std::env::var("EAP_DESKTOP_SMOKE_EXIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
    });
    let smoke_report = cli.smoke_report.or_else(|| {
        std::env::var("EAP_DESKTOP_SMOKE_REPORT")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    });
    let smoke_tab = cli
        .smoke_tab
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_TAB"))
        .and_then(|name| smoke_tab(&name));
    let smoke_event = cli
        .smoke_event
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_EVENT").and_then(|v| v.parse::<usize>().ok()));
    let smoke_catalog_post = cli
        .smoke_catalog_post
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_CATALOG_POST"));
    let smoke_catalog_media = cli
        .smoke_catalog_media
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_CATALOG_MEDIA"));
    let smoke_catalog_zoom = cli
        .smoke_catalog_zoom
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_CATALOG_ZOOM").and_then(|v| v.parse::<f32>().ok()));
    let smoke_scan_events = cli.smoke_scan_events
        || env_text("EAP_DESKTOP_SMOKE_SCAN_EVENTS").is_some_and(|v| v == "1" || v == "true");
    let smoke_catalog_confirm = cli
        .smoke_catalog_confirm
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_CATALOG_CONFIRM"));
    let smoke_catalog_unlink = cli
        .smoke_catalog_unlink
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_CATALOG_UNLINK"));
    let smoke_offscreen = cli.smoke_offscreen
        || env_text("EAP_DESKTOP_SMOKE_OFFSCREEN").is_some_and(|v| v == "1" || v == "true");
    let smoke_catalog_pair = cli
        .smoke_catalog_pair
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_CATALOG_PAIR").map(PathBuf::from));
    let smoke_local_ip = cli
        .smoke_local_ip
        .or_else(|| env_text("EAP_DESKTOP_SMOKE_LOCAL_IP").and_then(|v| v.parse().ok()));

    let (project_root, desktop_config_path) = match resolve_startup_paths(cli.project_root) {
        Ok(paths) => paths,
        Err(error) => {
            run_notice(
                notice::StartupNotice::new("データルートを開けません", vec![format!("{error:#}")]),
                "project_root_unavailable",
                smoke_exit_ms,
                smoke_report,
            );
            return;
        }
    };
    let root = DataRoot::new(&project_root);
    // 同じデータルートで 2 つのアプリが event.json を編集しないよう、起動中のロックを取る。
    // 別のアプリが持っているときは、主画面を開かず、通知だけを出す。
    let (_instance_lock, lock_warning, running_lock) = match InstanceLock::acquire(&root) {
        Ok(lock) => (Some(lock), None, None),
        Err(StoreError::AlreadyRunning(path)) => (None, None, Some(path)),
        // ロックを作れない（読み取り専用など）ときは起動を妨げず、画面で知らせる。
        Err(error) => (
            None,
            Some(format!("多重起動の確認ができませんでした: {error}")),
            None,
        ),
    };

    if let Some(lock_path) = running_lock {
        run_notice(
            notice::already_running(&lock_path),
            "already_running",
            smoke_exit_ms,
            smoke_report,
        );
        return;
    }

    if let Err(error) = eap_pipeline::publish::recover_pending_publish(&root) {
        run_notice(
            notice::StartupNotice::new(
                "中断された同期を復旧できません",
                vec![
                    "イベントを保全するため、編集画面と収集・解析を停止しました。".into(),
                    format!("{error:#}"),
                ],
            ),
            "sync_recovery_failed",
            smoke_exit_ms,
            smoke_report,
        );
        return;
    }

    gpui_platform::application().run(move |cx: &mut App| {
        // 旧WebViewの描画と同じグレースケールのアンチエイリアス。
        // OSの設定を変えず、このアプリの文字描画だけを合わせる。
        #[cfg(windows)]
        cx.set_text_rendering_mode(gpui::TextRenderingMode::Grayscale);
        bind_app_keys(cx);
        let bounds = if smoke_offscreen {
            // 自動スモーク確認では利用者のデスクトップに窓を出さない。
            Bounds::new(
                point(px(-4000.0), px(-4000.0)),
                size(px(1920.0), px(1080.0)),
            )
        } else {
            Bounds::centered(None, size(px(1920.0), px(1080.0)), cx)
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Event AutoPin".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let root_for_window = project_root.clone();
        let open_task = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                let mut state =
                    AppState::load_with_desktop_config(root_for_window, desktop_config_path);
                if let Some(ip) = smoke_local_ip {
                    state.local_ip = ip;
                }
                let mut app = EventAutoPinApp::with_state(state, cx);
                if let Some(warning) = lock_warning {
                    app.state.set_error(warning);
                }
                app
            });
            let initial_focus = view.read(cx).focus_handle.clone();
            window.focus(&initial_focus, cx);
            let app = view.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                app.update(cx, |app, cx| {
                    let _ = app.flush_autosave(cx);
                    let allow = app.state.prepare_to_close();
                    if !allow {
                        cx.notify();
                    }
                    allow
                })
                .unwrap_or(true)
            });
            view
        });
        cx.spawn(async move |cx| {
            let window_handle = match open_task.await {
                Ok(handle) => handle,
                Err(err) => {
                    let msg = format!("ウィンドウ初期化に失敗しました: {err}\n");
                    let _ = std::io::Write::write_all(&mut std::io::stderr(), msg.as_bytes());
                    if let Some(report_path) = &smoke_report {
                        let _ = std::fs::write(
                            report_path,
                            serde_json::json!({ "ok": false, "error": err.to_string() })
                                .to_string(),
                        );
                    }
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            if let Some(ms) = smoke_exit_ms {
                let entity = window_handle.entity(cx).ok();
                let window_ready_ms = boot_start.elapsed().as_secs_f64() * 1000.0;
                // お品書きの走査結果（--smoke-scan-events のときだけ埋まる）。
                let mut event_scan: Vec<serde_json::Value> = Vec::new();
                // 全タブを一度ずつ切り替えてクラッシュや描画異常がないことを確認
                if let Some(app_entity) = &entity {
                    for tab in ActiveTab::ALL {
                        app_entity.update(cx, |app, cx| {
                            app.state.active_tab = tab;
                            cx.notify();
                        });
                        cx.background_executor()
                            .timer(Duration::from_millis(60))
                            .await;
                    }
                    app_entity.update(cx, |app, cx| {
                        app.state.active_tab = smoke_tab.unwrap_or(ActiveTab::Queue);
                        cx.notify();
                    });
                    // お品書きの確認は選択イベントに依存するため、必要なら先に選ぶ。
                    if let Some(index) = smoke_event {
                        app_entity.update(cx, |app, cx| app.select_event_index(index, cx));
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await;
                    }
                    // 全イベントのお品書き状態を走査する（QA用。画像入りの例を探す）。
                    if smoke_scan_events {
                        let count = app_entity.read_with(cx, |app, _| app.state.events.len());
                        for index in 0..count {
                            app_entity.update(cx, |app, cx| {
                                app.select_event_index(index, cx);
                                app.refresh_catalog(cx);
                            });
                            for _ in 0..120 {
                                let loading =
                                    app_entity.read_with(cx, |app, _| app.catalog_ui.loading);
                                if !loading {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(100))
                                    .await;
                            }
                            let row = app_entity.read_with(cx, |app, _| {
                                let item = app.state.events.get(index);
                                let mut states: std::collections::BTreeMap<String, usize> =
                                    std::collections::BTreeMap::new();
                                let mut posts: Vec<serde_json::Value> = Vec::new();
                                let mut unlinked: Vec<serde_json::Value> = Vec::new();
                                let mut receipts: std::collections::BTreeMap<String, usize> =
                                    std::collections::BTreeMap::new();
                                if let Some(snapshot) = app.catalog_ui.snapshot.as_ref() {
                                    for notice in snapshot.notices.iter() {
                                        *states.entry(notice.state.clone()).or_insert(0) += 1;
                                        *receipts.entry(notice.receipt.clone()).or_insert(0) += 1;
                                        if notice.state == "ready" || notice.state == "partial" {
                                            posts.push(serde_json::json!({
                                                "post_id": notice.post_id,
                                                "state": notice.state,
                                                "circle": notice.circle_name,
                                                "space": notice.space,
                                                "url": notice.source_url,
                                                "expected": notice.expected_pages,
                                                "verified": notice.verified_pages,
                                                "media": notice
                                                    .pages
                                                    .iter()
                                                    .map(|p| p.media_id.clone())
                                                    .collect::<Vec<_>>(),
                                            }));
                                        } else if notice.state == "unlinked" && unlinked.len() < 200
                                        {
                                            unlinked.push(serde_json::json!({
                                                "post_id": notice.post_id,
                                                "circle": notice.circle_name,
                                                "space": notice.space,
                                                "url": notice.source_url,
                                                "expected": notice.expected_pages,
                                                "hint": notice.hint,
                                                "receipt": notice.receipt,
                                            }));
                                        }
                                    }
                                }
                                serde_json::json!({
                                    "index": index,
                                    "name": item.map(|i| i.name.clone()),
                                    "date": item.map(|i| i.date.clone()),
                                    "venue": item.map(|i| i.venue.clone()),
                                    "dir": item.map(|i| i.entry.dir_name.clone()),
                                    "uid": app
                                        .catalog_ui
                                        .snapshot
                                        .as_ref()
                                        .map(|s| s.event_uid.clone()),
                                    "states": states,
                                    "receipts": receipts,
                                    "posts": posts,
                                    "unlinked": unlinked,
                                    "note": app.catalog_ui.note.clone(),
                                    "error": app.catalog_ui.last_error.clone(),
                                })
                            });
                            event_scan.push(row);
                        }
                    }
                    // 指定のお品書きを詳細表示で開く（描画時に参照と画像を取得する）。
                    if let Some(post_id) = smoke_catalog_post.clone() {
                        for _ in 0..80 {
                            let loaded = app_entity
                                .read_with(cx, |app, _| app.catalog_ui.snapshot.is_some());
                            if loaded {
                                break;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(100))
                                .await;
                        }
                        app_entity.update(cx, |app, cx| {
                            let Some(snapshot) = app.catalog_ui.snapshot.clone() else {
                                return;
                            };
                            let Some(index) =
                                snapshot.notices.iter().position(|n| n.post_id == post_id)
                            else {
                                return;
                            };
                            app.catalog_ui.list_page = index / eap_desktop::catalog_ui::PAGE_SIZE;
                            app.catalog_ui.select(index);
                            if let Some(media) = smoke_catalog_media.as_ref()
                                && let Some(page) = snapshot.notices[index]
                                    .pages
                                    .iter()
                                    .position(|p| &p.media_id == media)
                            {
                                app.catalog_ui.image_page = page;
                            }
                            if let Some(zoom) = smoke_catalog_zoom {
                                app.catalog_ui.zoom = zoom;
                            }
                            cx.notify();
                        });
                        // 画像の取得（成功・失敗）が確定するまで待つ。
                        for _ in 0..80 {
                            let settled = app_entity.read_with(cx, |app, _| {
                                let Some(snapshot) = app.catalog_ui.snapshot.as_ref() else {
                                    return false;
                                };
                                let Some(notice) = app
                                    .catalog_ui
                                    .selection
                                    .and_then(|i| snapshot.notices.get(i))
                                else {
                                    return false;
                                };
                                let Some(page) = notice.pages.get(app.catalog_ui.image_page) else {
                                    return false;
                                };
                                app.catalog_ui
                                    .image_settled(&page.media_id, eap_desktop::catalog_ui::DETAIL)
                            });
                            if settled {
                                break;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(150))
                                .await;
                        }
                    }
                }
                // 手動の関連付け／解除を、画面のボタンと同じ経路で実行する（QA用）。
                for (post_id, unlink) in [
                    (smoke_catalog_unlink.clone(), true),
                    (smoke_catalog_confirm.clone(), false),
                ] {
                    let Some(post_id) = post_id else {
                        continue;
                    };
                    if let Some(app_entity) = &entity {
                        for _ in 0..80 {
                            let loaded = app_entity
                                .read_with(cx, |app, _| app.catalog_ui.snapshot.is_some());
                            if loaded {
                                break;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(100))
                                .await;
                        }
                        app_entity.update(cx, |app, cx| {
                            if unlink {
                                app.remove_catalog_link(&post_id, cx);
                            } else {
                                app.confirm_catalog_link(&post_id, cx);
                            }
                        });
                        for _ in 0..150 {
                            let loading = app_entity.read_with(cx, |app, _| app.catalog_ui.loading);
                            if !loading {
                                break;
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(100))
                                .await;
                        }
                    }
                }
                // 参照のQR待受を開始し、端末が読むURLをファイルへ出す（端末ペアリングの確認用）。
                if let Some(path) = smoke_catalog_pair.as_ref()
                    && let Some(app_entity) = &entity
                {
                    app_entity.update(cx, |app, cx| app.refresh_catalog(cx));
                    for _ in 0..900 {
                        let loaded = app_entity.read_with(cx, |app, _| {
                            app.catalog_ui.snapshot.is_some() && !app.catalog_ui.loading
                        });
                        if loaded {
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    }
                    app_entity.update(cx, |app, cx| app.start_catalog_pairing(cx));
                    for _ in 0..300 {
                        let url = app_entity.read_with(cx, |app, _| app.catalog_ui.qr_url());
                        if let Some(url) = url {
                            let _ = std::fs::write(path, format!("{url}\n"));
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    }
                }
                let wait_ms = ms.saturating_sub((ActiveTab::ALL.len() as u64) * 60);
                if wait_ms > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(wait_ms))
                        .await;
                }
                let mut report = if let Some(app_entity) = &entity {
                    app_entity.read_with(cx, |app, _| {
                        let total_circles: usize =
                            app.state.events.iter().map(|e| e.circles_count).sum();
                        serde_json::json!({
                            "ok": true,
                            "project_root": app.state.root.path().to_string_lossy(),
                            "events_count": app.state.events.len(),
                            "total_circles": total_circles,
                            "state_load_ms": app.state.load_ms,
                            "window_ready_ms": window_ready_ms,
                            "total_elapsed_ms": boot_start.elapsed().as_secs_f64() * 1000.0,
                        })
                    })
                } else {
                    serde_json::json!({ "ok": true })
                };
                if (smoke_catalog_post.is_some()
                    || smoke_catalog_confirm.is_some()
                    || smoke_catalog_unlink.is_some())
                    && let Some(app_entity) = &entity
                {
                    report["catalog"] = app_entity.read_with(cx, |app, _| {
                        let Some(snapshot) = app.catalog_ui.snapshot.as_ref() else {
                            return serde_json::json!({ "snapshot": false });
                        };
                        let selected = app
                            .catalog_ui
                            .selection
                            .and_then(|i| snapshot.notices.get(i));
                        let media_id = selected
                            .and_then(|n| n.pages.get(app.catalog_ui.image_page))
                            .map(|p| p.media_id.clone());
                        let size = media_id.as_ref().and_then(|id| {
                            app.catalog_ui
                                .image_size(id, eap_desktop::catalog_ui::DETAIL)
                        });
                        let mut states = std::collections::BTreeMap::new();
                        let mut receipts = std::collections::BTreeMap::new();
                        for notice in snapshot.notices.iter() {
                            *states.entry(notice.state.clone()).or_insert(0) += 1;
                            *receipts.entry(notice.receipt.clone()).or_insert(0) += 1;
                        }
                        serde_json::json!({
                            "snapshot": true,
                            "event_uid": snapshot.event_uid.clone(),
                            "as_of": snapshot.as_of.clone(),
                            "notices": snapshot.notices.len(),
                            "states": states,
                            "receipts": receipts,
                            "selected_post_id": selected.map(|n| n.post_id.clone()),
                            "selected_state": selected.map(|n| n.state.clone()),
                            "selected_receipt": selected.map(|n| n.receipt.clone()),
                            "selected_circle_name": selected.map(|n| n.circle_name.clone()),
                            "selected_space": selected.map(|n| n.space.clone()),
                            "selected_expected_pages": selected.map(|n| n.expected_pages),
                            "selected_verified_pages": selected.map(|n| n.verified_pages),
                            "selected_manual": selected.map(|n| n.manual),
                            "selected_hint": selected.map(|n| n.hint.clone()),
                            "selected_pages": selected.map(|n| {
                                n.pages.iter().map(|p| p.media_id.clone()).collect::<Vec<_>>()
                            }),
                            "image_page": app.catalog_ui.image_page,
                            "zoom": app.catalog_ui.zoom,
                            "media_id": media_id,
                            "image_loaded": size.is_some(),
                            "image_orig": size.map(|s| [s.0, s.1]),
                            "image_decoded": size.map(|s| [s.2, s.3]),
                            "note": app.catalog_ui.note.clone(),
                        })
                    });
                }
                if smoke_scan_events {
                    report["events"] = serde_json::Value::Array(event_scan);
                }
                if let Some(path) = smoke_report {
                    let _ = std::fs::write(
                        path,
                        serde_json::to_string_pretty(&report).unwrap_or_default(),
                    );
                }
                let _ = std::io::Write::write_all(
                    &mut std::io::stdout(),
                    format!("{report}\n").as_bytes(),
                );
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

/// 起動を続けられないとき、理由を通知ウィンドウとスモークレポートに表示する。
fn run_notice(
    shown: notice::StartupNotice,
    reason: &'static str,
    smoke_exit_ms: Option<u64>,
    smoke_report: Option<PathBuf>,
) {
    gpui_platform::application().run(move |cx: &mut App| {
        // 旧WebViewの描画と同じグレースケールのアンチエイリアス。
        // OSの設定を変えず、このアプリの文字描画だけを合わせる。
        #[cfg(windows)]
        cx.set_text_rendering_mode(gpui::TextRenderingMode::Grayscale);
        bind_app_keys(cx);
        let bounds = Bounds::centered(None, size(px(620.0), px(280.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        let open_task = cx.open_window(options, move |_window, cx| cx.new(|_| shown));
        cx.spawn(async move |cx| {
            let _ = open_task.await;
            if let Some(ms) = smoke_exit_ms {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                if let Some(path) = smoke_report {
                    let _ = std::fs::write(
                        path,
                        serde_json::json!({ "ok": false, "error": reason }).to_string(),
                    );
                }
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}
