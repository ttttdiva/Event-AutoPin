//! タブ 5: モバイル連携（旧 UI の 5 ボタン構成 + 段階的ペアリング/差分適用フロー + LAN 配布・旧 APK 受信）。

use std::fs;
use std::path::PathBuf;

use eap_core::identity::first_event_identifier;
use eap_pipeline::archive::{MAX_UPLOAD, stage};
use eap_pipeline::publish::Preview;
use eap_pipeline::sync::{DOWNLOAD_PORT, Direction, UPLOAD_PORT};
use gpui::{
    ClipboardItem, Context, Div, IntoElement, PathPromptOptions, Window, div, prelude::*, px, rgb,
};

use crate::app::EventAutoPinApp;
use crate::legacy_sync::{LegacySync, LegacySyncStatus};
use crate::mobile_sync::{PreviewState, QrMatrix, diff_sections, qr_view, status_label};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE, DANGER,
    SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger,
    btn_primary, panel,
};

/// 1 分類あたり画面に出す差分の行数。残りは件数だけ示す。
const DIFF_LINES: usize = 8;

const HELP_MOBILE_TRANSFER: &str = "① モバイルに送信: 選択イベントを PC からモバイルへ送信します（QR 読取）。\n② モバイルから受信: PC の QR をモバイル側で読み取り、差分確認後に PC へ反映します。\n③ 全イベント同期: 全イベント一括 ZIP を作成し LAN 配布を開始します。\n④ ZIP エクスポート / インポート: 選択イベントの ZIP 書き出し・読み込みを行います。\n※ 通信は暗号化されない HTTP のため、同一の信頼できる LAN 内で使用してください。";

const HELP_SYNC_PAIRING: &str = "端末のアプリで対応する方向を選び、この QR を読み取ってください。\nQR にはこの同期専用の合言葉が含まれます。有効期限は開始から 20 分です。\n通信中はこの画面を開いたままにしてください。";

const HELP_SYNC_PREVIEW: &str = "画像差分はファイルハッシュで比較します。\nPC への反映前に対象イベントのバックアップを自動作成します。\n対象ファイルが比較後に変化した場合は反映を中止します。";

const HELP_LAN_DIST: &str = "APK や一括 ZIP をポート 8766 で LAN 内配布します。\nプライベート IP / ループバックからのみダウンロード可能です。\n※ 単一イベント同期と同じポートを使うため、同期セッション中は同時に起動できません。";

const HELP_LEGACY_SYNC: &str = "旧 Android アプリから選択イベントを受信します。\n信頼できる LAN 内で使用してください。端末の共通設定は取り込まず、対象イベントだけを反映します。";

fn help_btn(
    id: &'static str,
    help_text: &'static str,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(20.0))
        .h(px(20.0))
        .rounded_full()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(TEXT_SECONDARY))
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(BG_HOVER))
                .border_color(rgb(BORDER_STRONG))
                .text_color(rgb(TEXT_PRIMARY))
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_help_popover(help_text, cx);
        }))
        .child("?")
}

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let dist = app.state.distribution_server.clone();
    let local_ip = app.state.local_ip;

    div()
        .id("mobile-tab-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .bg(rgb(BG_BASE))
        .flex()
        .flex_col()
        .gap_4()
        .child(
            // ヘッダー行: タイトル + ? ヘルプ + LAN IP バッジ
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("モバイルと同期"),
                        )
                        .child(help_btn("help-mobile-transfer", HELP_MOBILE_TRANSFER, cx)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(badge(
                            format!("LAN IP: {local_ip}"),
                            if local_ip.is_loopback() {
                                rgb(WARNING)
                            } else {
                                rgb(ACCENT)
                            },
                        ))
                        .child(badge(
                            format!("Port {UPLOAD_PORT}/{DOWNLOAD_PORT}"),
                            rgb(TEXT_SECONDARY),
                        )),
                ),
        )
        .when(local_ip.is_loopback(), |el| {
            el.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(BG_ELEVATED))
                    .border_1()
                    .border_color(rgb(WARNING))
                    .text_xs()
                    .text_color(rgb(WARNING))
                    .child("LAN IP を検出できません。端末から接続できない場合があります。"),
            )
        })
        .child(active_event_box(app))
        .child(main_action_panel(app, cx))
        .when(app.state.sync_session.is_some(), |el| {
            el.child(sync_stage_card(app, cx))
        })
        .when_some(dist, |el, handle| {
            el.child(distribution_qr_card(handle, cx))
        })
        .child(extra_tools_panel(app, cx))
        .into_any_element()
}

/// 旧 UI の `#mobileActiveEvent`: 選択中イベントのコンパクト表示。
fn active_event_box(app: &EventAutoPinApp) -> Div {
    let box_el = div()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(BG_SURFACE))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2();

    let Some(ev) = app.state.current_event.as_ref() else {
        return box_el.child(
            div()
                .text_sm()
                .text_color(rgb(TEXT_MUTED))
                .child("サイドバーでイベントを選択してください"),
        );
    };

    let name = ev.document.event_name().trim();
    let display_name = if name.is_empty() {
        ev.entry.dir_name.clone()
    } else {
        name.to_string()
    };
    let date = ev.document.event_date().trim().to_string();
    let circles = ev.document.circles().len();

    box_el
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(badge("対象イベント", rgb(ACCENT)))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(display_name),
                )
                .when(!date.is_empty(), |d| {
                    d.child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child(date))
                }),
        )
        .child(badge(format!("{circles} サークル"), rgb(TEXT_SECONDARY)))
}

/// 旧 UI の 5 ボタン構成パネル（モバイルに送信 / モバイルから受信 / 全イベント同期 / ZIPエクスポート / ZIPインポート）。
fn main_action_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let has_sync = app.state.sync_session.is_some();
    let finished = matches!(
        app.state.sync_ui.status,
        "mobile-applied" | "cancelled" | "expired" | "error"
    );

    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    btn_primary("btn-sync-send", "モバイルに送信").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.begin_sync(Direction::Send, cx);
                        },
                    )),
                )
                .child(
                    btn("btn-sync-recv", "モバイルから受信").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.begin_sync(Direction::Receive, cx);
                        },
                    )),
                )
                .child(btn("btn-zip-full", "全イベント同期").on_click(cx.listener(
                    |this, _, _, cx| match this.state.export_full_sync_zip() {
                        Ok(p) => {
                            let path_str = p.to_string_lossy().into_owned();
                            this.dist_file_input
                                .update(cx, |i, cx| i.set_text(path_str, cx));
                            match this.state.start_file_distribution(&p, DOWNLOAD_PORT) {
                                Ok(url) => this
                                    .state
                                    .set_info(format!("全イベント同期の配布を開始しました: {url}")),
                                Err(e) => this.state.set_error(format!(
                                    "一括 ZIP は生成しましたが配布を開始できません: {e}"
                                )),
                            }
                            cx.notify();
                        }
                        Err(e) => {
                            this.state.set_error(format!("{e}"));
                            cx.notify();
                        }
                    },
                )))
                .child(
                    btn("btn-zip-single", "ZIPエクスポート").on_click(cx.listener(
                        |this, _, _, cx| {
                            match this.state.export_current_event_zip(false) {
                                Ok(p) => this.state.set_info(format!(
                                    "モバイル ZIP を出力しました: {}",
                                    p.display()
                                )),
                                Err(e) => this.state.set_error(format!("{e}")),
                            }
                            cx.notify();
                        },
                    )),
                )
                .child(btn("btn-zip-import", "ZIPインポート").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.prompt_import_local_zip(cx);
                    },
                )))
                .child(
                    btn("btn-zip-single-shared", "標準カット付きZIP").on_click(cx.listener(
                        |this, _, _, cx| {
                            match this.state.export_current_event_zip(true) {
                                Ok(p) => this.state.set_info(format!(
                                    "共通設定付き ZIP を出力しました: {}",
                                    p.display()
                                )),
                                Err(e) => this.state.set_error(format!("{e}")),
                            }
                            cx.notify();
                        },
                    )),
                )
                .when(has_sync, |d| {
                    let label = if finished {
                        "セッションを閉じる"
                    } else {
                        "同期を中断"
                    };
                    d.child(btn_danger("btn-sync-stop", label).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.state.stop_single_event_sync();
                            this.state.set_info(if finished {
                                "同期セッションを閉じました"
                            } else {
                                "同期を中断しました"
                            });
                            cx.notify();
                        },
                    )))
                }),
        )
        .when_some(app.state.last_export_report.clone(), |el, report| {
            el.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .bg(rgb(BG_ELEVATED))
                    .text_xs()
                    .text_color(rgb(SUCCESS))
                    .child(report),
            )
        })
}

/// 段階的な単一イベント同期フロー（1. QRペアリング → 2. 差分確認・適用 → 完了）。
fn sync_stage_card(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let Some(handle) = app.state.sync_session.clone() else {
        return div();
    };
    let status = app.state.sync_ui.status;
    let finished = matches!(status, "mobile-applied" | "cancelled" | "expired" | "error");
    let remaining_min = handle.session.remaining().as_secs().div_ceil(60);
    let status_color = match status {
        "mobile-applied" => SUCCESS,
        "cancelled" | "expired" | "error" => DANGER,
        "pending" => WARNING,
        _ => ACCENT,
    };
    let url_for_copy = handle.qr_url.clone();
    let direction = handle.direction;
    let is_preview_ready = matches!(
        app.state.sync_ui.preview.as_ref().map(|p| &p.state),
        Some(PreviewState::Ready(_))
    );

    let (stage_title, stage_help_id, stage_help_text) = if is_preview_ready {
        (
            "2. 差分を確認して適用",
            "help-sync-preview",
            HELP_SYNC_PREVIEW,
        )
    } else if finished {
        ("同期結果", "help-sync-preview", HELP_SYNC_PREVIEW)
    } else {
        (
            "1. QRでモバイルとペアリング",
            "help-sync-pairing",
            HELP_SYNC_PAIRING,
        )
    };

    let mut card = panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(stage_title),
                        )
                        .child(help_btn(stage_help_id, stage_help_text, cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(badge(handle.direction_label(), rgb(ACCENT)))
                        .child(badge(status_label(status, direction), rgb(status_color)))
                        .when(!finished, |d| {
                            d.child(badge(
                                format!("残り {remaining_min} 分"),
                                rgb(TEXT_SECONDARY),
                            ))
                        }),
                ),
        )
        .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
            "対象: {} (UID: {})",
            handle.event_dir_name, handle.event_uid
        )));

    if !finished && !is_preview_ready {
        card = card.child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_4()
                .child(qr_view(handle.qr.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(rgb(BG_ELEVATED))
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(handle.qr_url.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(btn("btn-copy-sync-url", "URL コピー").on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            url_for_copy.clone(),
                                        ));
                                        this.state.set_info("同期 URL をコピーしました");
                                        cx.notify();
                                    }),
                                ))
                                .child(btn_danger("btn-sync-cancel-stage", "同期を中断").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.state.stop_single_event_sync();
                                        this.state.set_info("同期を中断しました");
                                        cx.notify();
                                    }),
                                )),
                        ),
                ),
        );
    }

    if status == "mobile-applied" {
        card =
            card.child(div().text_xs().text_color(rgb(SUCCESS)).child(
                "端末へ送信が完了しました。端末側の表示を確認後にセッションを閉じてください。",
            ));
    }

    card =
        match app.state.sync_ui.preview.as_ref().map(|p| &p.state) {
            None if !finished => card.child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("端末からの接続を自動確認しています…"),
            ),
            None => card,
            Some(PreviewState::Computing) => card.child(
                div()
                    .text_sm()
                    .text_color(rgb(WARNING))
                    .child("受信データを検証し、差分を計算しています…"),
            ),
            Some(PreviewState::Failed(reason)) => card.child(
                div()
                    .text_sm()
                    .text_color(rgb(DANGER))
                    .child(format!("確認失敗（未変更）: {reason}")),
            ),
            Some(PreviewState::Applied { backup }) => {
                card.child(div().text_sm().text_color(rgb(SUCCESS)).child(format!(
                    "PC へ反映しました（バックアップ: {}）",
                    backup.display()
                )))
            }
            Some(PreviewState::Ready(ready)) => {
                let diff = &ready.diff;
                let (heading, confirm_label) = match direction {
                    Direction::Receive => ("PC 側の変更差分", "この内容で PC に反映する"),
                    Direction::Send => ("モバイル側への送信差分", "この内容で端末へ送信する"),
                };
                card.when(!diff.is_empty(), |node| {
                    node.child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child(format!("{heading}（{} 件）", diff.total())),
                    )
                })
                .child(sync_diff_lines(diff, direction))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(btn_primary("btn-sync-confirm", confirm_label).on_click(
                            cx.listener(|this, _, _, cx| {
                                match this.state.confirm_sync() {
                                    Ok(message) => {
                                        this.sync_event_meta_inputs(cx);
                                        this.sync_circle_inputs(cx);
                                        this.state.set_info(message);
                                    }
                                    Err(e) => this.state.set_error(format!("{e:#}")),
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            btn("btn-sync-abort-preview", "中断して変更しない").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.state.stop_single_event_sync();
                                    this.state.set_info("同期を中断しました（変更なし）");
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            }
        };

    card
}

/// 旧 UI の `#qrCodeArea`: LAN 配布サーバー稼働中の QR・URL・停止ボタン。
fn distribution_qr_card(
    handle: crate::state::DistributionHandle,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    let copy_url = handle.url.clone();
    let qr = QrMatrix::encode(&handle.url).ok().map(std::sync::Arc::new);

    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(badge("LAN 配布中", rgb(SUCCESS)))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(handle.file_name),
                        ),
                )
                .child(
                    btn_danger("btn-dist-stop", "サーバー停止").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state.stop_file_distribution();
                            this.state.set_info("LAN 配布サーバーを停止しました");
                            cx.notify();
                        },
                    )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_4()
                .when_some(qr, |el, matrix| el.child(qr_view(matrix)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(rgb(BG_ELEVATED))
                                .text_xs()
                                .text_color(rgb(SUCCESS))
                                .child(handle.url),
                        )
                        .child(div().child(btn("btn-copy-dist-url", "URL コピー").on_click(
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                                this.state.set_info("配布 URL をコピーしました");
                                cx.notify();
                            }),
                        ))),
                ),
        )
}

/// 補助ツール（任意ファイル/APK の LAN 配布・旧 Android アプリ受信）。
fn extra_tools_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            panel()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("APK / ファイル LAN 配布（Port {DOWNLOAD_PORT}）")),
                        )
                        .child(help_btn("help-lan-dist", HELP_LAN_DIST, cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(app.dist_file_input.clone()),
                        )
                        .child(btn("btn-dist-start", "配布開始").on_click(cx.listener(
                            |this, _, _, cx| {
                                let raw = this.dist_file_input.read(cx).text().trim().to_string();
                                if raw.is_empty() {
                                    this.state
                                        .set_error("配布するファイルパスを入力してください");
                                    cx.notify();
                                    return;
                                }
                                let p = PathBuf::from(raw);
                                match this.state.start_file_distribution(&p, DOWNLOAD_PORT) {
                                    Ok(url) => this
                                        .state
                                        .set_info(format!("LAN 配布を開始しました: {url}")),
                                    Err(e) => this.state.set_error(format!("配布開始失敗: {e}")),
                                }
                                cx.notify();
                            },
                        ))),
                ),
        )
        .child(legacy_sync_section(app, cx))
}

fn legacy_sync_section(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let mut section = panel().p_3().flex().flex_col().gap_2().child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT_PRIMARY))
                            .child("旧 Android アプリから受信"),
                    )
                    .child(help_btn("help-legacy-sync", HELP_LEGACY_SYNC, cx)),
            )
            .when(app.state.legacy_sync.is_none(), |d| {
                d.child(
                    btn("legacy-sync-start", "受信 QR を表示").on_click(cx.listener(
                        |this, _, _, cx| {
                            let result = (|| {
                                anyhow::ensure!(
                                    this.state.sync_session.is_none(),
                                    "比較同期を閉じてから旧 APK の受信を開始してください"
                                );
                                anyhow::ensure!(
                                    !this.state.dirty,
                                    "イベントを保存してから受信してください"
                                );
                                let event = this.state.current_event.as_ref().ok_or_else(|| {
                                    anyhow::anyhow!("受信するイベントを選択してください")
                                })?;
                                LegacySync::start(
                                    &this.state.root,
                                    this.state.local_ip,
                                    &event.entry.dir_name,
                                    &event.document,
                                )
                            })();
                            match result {
                                Ok(session) => {
                                    this.state.legacy_sync = Some(session);
                                    this.schedule_legacy_poll(cx);
                                }
                                Err(error) => this.state.set_error(format!("{error:#}")),
                            }
                            cx.notify();
                        },
                    )),
                )
            })
            .when(app.state.legacy_sync.is_some(), |d| {
                d.child(
                    btn_danger("legacy-sync-stop", "受信を閉じる").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state.legacy_sync = None;
                            cx.notify();
                        },
                    )),
                )
            }),
    );

    let Some(session) = &app.state.legacy_sync else {
        return section;
    };

    section = match &session.status {
        LegacySyncStatus::Waiting => section.child(qr_view(session.qr.clone())).child(
            div().text_xs().text_color(rgb(TEXT_MUTED)).child(format!(
                "受信待ち（残り {} 秒）",
                session.remaining().as_secs()
            )),
        ),
        LegacySyncStatus::Ready(ready) => section
            .child(sync_diff_lines(&ready.diff, Direction::Receive))
            .child(
                btn_primary("legacy-sync-confirm", "この内容で PC に反映する").on_click(
                    cx.listener(|this, _, _, cx| {
                        let result = (|| {
                            anyhow::ensure!(!this.state.dirty, "未保存の編集を保存してください");
                            let session = this.state.legacy_sync.as_mut().ok_or_else(|| {
                                anyhow::anyhow!("旧 APK の受信セッションがありません")
                            })?;
                            let dir = session.event_dir_name.clone();
                            anyhow::ensure!(
                                this.state
                                    .current_event
                                    .as_ref()
                                    .is_some_and(|event| event.entry.dir_name == dir),
                                "受信対象のイベントを選択してください"
                            );
                            session.confirm()?;
                            this.state.reload_events();
                            this.state.select_event_by_dir(&dir)?;
                            this.sync_event_meta_inputs(cx);
                            this.sync_circle_inputs(cx);
                            Ok::<(), anyhow::Error>(())
                        })();
                        if let Err(error) = result {
                            this.state.set_error(format!("{error:#}"));
                        }
                        cx.notify();
                    }),
                ),
            ),
        LegacySyncStatus::Applied(backup) => section
            .child(div().text_xs().text_color(rgb(SUCCESS)).child(format!(
                "反映しました（バックアップ: {}）",
                backup.display()
            )))
            .when(session.delivery_unconfirmed, |d| {
                d.child(div().text_xs().text_color(rgb(WARNING)).child(
                    "端末の完了通知を確認できませんでした。再送前に反映結果を確認してください。",
                ))
            }),
        LegacySyncStatus::Failed(error) => section.child(
            div()
                .text_xs()
                .text_color(rgb(DANGER))
                .child(format!("受信失敗: {error}")),
        ),
        LegacySyncStatus::Expired => section.child(
            div()
                .text_xs()
                .text_color(rgb(WARNING))
                .child("受信の有効期限が切れました。"),
        ),
    };
    section
}

fn sync_diff_lines(diff: &eap_pipeline::diff::SyncDiff, direction: Direction) -> Div {
    let mut block = div().flex().flex_col().gap_2();
    if diff.is_empty() {
        return block.child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .child("差分はありません（内容は同じです）"),
        );
    }
    for (title, lines) in diff_sections(diff, direction) {
        let hidden = lines.len().saturating_sub(DIFF_LINES);
        block = block.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(ACCENT))
                        .child(format!("{title}（{} 件）", lines.len())),
                )
                .children(lines.into_iter().take(DIFF_LINES).map(|line| {
                    div()
                        .pl_2()
                        .text_xs()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(line)
                }))
                .when(hidden > 0, |d| {
                    d.child(
                        div()
                            .pl_2()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(format!("ほか {hidden} 件")),
                    )
                }),
        );
    }
    block
}

impl EventAutoPinApp {
    /// 同期を始め、成功したら自動確認（ポーリング）を開始する。失敗は画面に出す。
    fn begin_sync(&mut self, direction: Direction, cx: &mut Context<Self>) {
        match self.state.start_single_event_sync(direction) {
            Ok(_) => {
                self.state.set_info(format!(
                    "同期を開始しました（Port {UPLOAD_PORT}/{DOWNLOAD_PORT}）。端末で QR を読み取ってください"
                ));
                self.schedule_sync_poll(cx);
            }
            Err(e) => self.state.set_error(format!("同期を開始できません: {e:#}")),
        }
        cx.notify();
    }

    /// ローカルのイベント ZIP をファイルダイアログで選択し、安全にバックアップ付きで取り込む。
    fn prompt_import_local_zip(&mut self, cx: &mut Context<Self>) {
        if self.state.dirty {
            self.state
                .set_error("未保存の変更があります。保存してから ZIP インポートを実行してください");
            cx.notify();
            return;
        }
        if self.state.current_event.is_none() {
            self.state
                .set_error("インポート先のイベントをサイドバーで選択してください");
            cx.notify();
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("インポートするイベント ZIP を選択".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                app.import_local_zip(&path, cx);
            });
        })
        .detach();
    }

    fn import_local_zip(&mut self, zip_path: &std::path::Path, cx: &mut Context<Self>) {
        let result = (|| -> anyhow::Result<PathBuf> {
            anyhow::ensure!(!self.state.dirty, "未保存の変更を保存してください");
            let ev = self
                .state
                .current_event
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("対象イベントを選択してください"))?;
            let dir_name = ev.entry.dir_name.clone();
            let uid = first_event_identifier(&ev.document.to_value()).ok_or_else(|| {
                anyhow::anyhow!(
                    "対象イベントに event_uid が未設定です。先にモバイル送信または同期を開始して UID を確定してください"
                )
            })?;
            let meta = fs::metadata(zip_path)?;
            anyhow::ensure!(
                meta.len() <= MAX_UPLOAD as u64,
                "ZIP ファイルが大きすぎます（上限 256MB）"
            );
            let bytes = fs::read(zip_path)?;
            let scratch = tempfile::tempdir()?;
            let staged = stage(&bytes, &uid, scratch.path())?;
            let preview = Preview::new(&self.state.root, &staged)?;
            let backup = preview.publish(&self.state.root, &staged)?;
            self.state.reload_events();
            self.state.select_event_by_dir(&dir_name)?;
            Ok(backup)
        })();

        match result {
            Ok(backup) => {
                self.sync_event_meta_inputs(cx);
                self.sync_circle_inputs(cx);
                self.state.set_info(format!(
                    "ZIP をインポートしました（バックアップ: {}）",
                    backup.display()
                ));
            }
            Err(e) => {
                self.state
                    .set_error(format!("ZIP インポートに失敗しました: {e:#}"));
            }
        }
        cx.notify();
    }
}
