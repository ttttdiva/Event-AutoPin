#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Parser;
use eap_desktop::app::{EventAutoPinApp, bind_app_keys};
use eap_desktop::notice;
use eap_desktop::state::{ActiveTab, AppState, resolve_startup_paths};
use eap_store::instance_lock::InstanceLock;
use eap_store::{DataRoot, StoreError};
use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};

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
        bind_app_keys(cx);
        let bounds = Bounds::centered(None, size(px(1320.0), px(860.0)), cx);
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
                let state =
                    AppState::load_with_desktop_config(root_for_window, desktop_config_path);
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
                        app.state.active_tab = ActiveTab::Queue;
                        cx.notify();
                    });
                }
                let wait_ms = ms.saturating_sub((ActiveTab::ALL.len() as u64) * 60);
                if wait_ms > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(wait_ms))
                        .await;
                }
                let report = if let Some(app_entity) = &entity {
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
