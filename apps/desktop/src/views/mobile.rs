//! タブ 5: モバイル同期（Axum+Tokio LAN 同期サーバー / Rust ネイティブ ZIP / APK 配布）。

use std::path::PathBuf;

use eap_pipeline::sync::{DOWNLOAD_PORT, Direction, UPLOAD_PORT};
use gpui::{ClipboardItem, Context, Div, IntoElement, Window, div, prelude::*, rgb};

use crate::app::EventAutoPinApp;
use crate::legacy_sync::{LegacySync, LegacySyncStatus};
use crate::mobile_sync::{PreviewState, QrMatrix, diff_sections, qr_view, status_label};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_SURFACE, BORDER_SUBTLE, DANGER, SUCCESS, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger, btn_primary, panel,
};

/// 1 分類あたり画面に出す差分の行数。残りは件数だけ示す。
const DIFF_LINES: usize = 8;

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let dist = app.state.distribution_server.clone();

    div()
        .id("mobile-tab-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .bg(rgb(BG_BASE))
        .flex()
        .flex_col()
        .gap_4()
        .child(sync_section(app, cx))
        .child(legacy_sync_section(app, cx))
        .child(
            // セクション 2: Rust ネイティブ モバイル ZIP エクスポート
            panel()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child("モバイル用 ZIP 生成（Rust ネイティブ）"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            btn_primary("btn-zip-single", "選択イベントを ZIP 生成").on_click(
                                cx.listener(|this, _, _, cx| {
                                    match this.state.export_current_event_zip(false) {
                                        Ok(p) => this.state.set_info(format!(
                                            "モバイル ZIP を出力しました: {}",
                                            p.display()
                                        )),
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            btn("btn-zip-single-shared", "選択イベント + 共通設定(標準カット) ZIP")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    match this.state.export_current_event_zip(true) {
                                        Ok(p) => this.state.set_info(format!(
                                            "共通設定付き ZIP を出力しました: {}",
                                            p.display()
                                        )),
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            btn_primary("btn-zip-full", "全イベント一括同期 ZIP 生成").on_click(
                                cx.listener(|this, _, _, cx| {
                                    match this.state.export_full_sync_zip() {
                                        Ok(p) => {
                                            let path_str = p.to_string_lossy().into_owned();
                                            this.dist_file_input
                                                .update(cx, |i, cx| i.set_text(path_str, cx));
                                            this.state.set_info(format!(
                                                "全イベント一括 ZIP を出力しました: {}",
                                                p.display()
                                            ));
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .when_some(app.state.last_export_report.clone(), |el, report| {
                    el.child(
                        div()
                            .p_2()
                            .rounded_sm()
                            .bg(rgb(BG_ELEVATED))
                            .text_xs()
                            .text_color(rgb(SUCCESS))
                            .child(report),
                    )
                }),
        )
        .child(
            // セクション 3: APK / 一括ZIP LAN 配布サーバー
            panel()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(format!(
                            "APK / 一括ZIP LAN 配布サーバー（ポート {DOWNLOAD_PORT}）"
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().child(app.dist_file_input.clone()))
                        .child(btn_primary("btn-dist-start", "配布開始").on_click(cx.listener(
                            |this, _, _, cx| {
                                let raw = this.dist_file_input.read(cx).text().trim().to_string();
                                if raw.is_empty() {
                                    this.state.set_error("配布するファイルパスを入力してください");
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
                        )))
                        .when(dist.is_some(), |d| {
                            d.child(btn_danger("btn-dist-stop", "配布停止").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.state.stop_file_distribution();
                                    this.state.set_info("LAN 配布サーバーを停止しました");
                                    cx.notify();
                                },
                            )))
                        }),
                )
                .when_some(dist, |el, handle| {
                    let copy_url = handle.url.clone();
                    let qr = QrMatrix::encode(&handle.url).ok().map(std::sync::Arc::new);
                    el.child(
                        div()
                            .p_2()
                            .rounded_sm()
                            .bg(rgb(BG_ELEVATED))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(SUCCESS))
                                    .child(format!("配布中 ({}): {}", handle.file_name, handle.url)),
                            )
                            .child(btn("btn-copy-dist-url", "URL コピー").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_url.clone(),
                                    ));
                                    this.state.set_info("配布 URL をコピーしました");
                                    cx.notify();
                                },
                            ))),
                    )
                    .when_some(qr, |el, matrix| el.child(qr_view(matrix)))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child("※ LAN 内の端末（プライベート IP / ループバック）からのみダウンロード可能です。"),
                ),
        )
        .into_any_element()
}

fn legacy_sync_section(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let mut section = panel().p_4().flex().flex_col().gap_3().child(
        div()
            .text_sm()
            .text_color(rgb(TEXT_PRIMARY))
            .child("旧 Android アプリから受信"),
    );
    let Some(session) = &app.state.legacy_sync else {
        return section.child(
            btn("legacy-sync-start", "旧 APK 用の受信 QR を表示").on_click(cx.listener(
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
                        let event =
                            this.state.current_event.as_ref().ok_or_else(|| {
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
        );
    };
    section = section
        .child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_SECONDARY))
                .child("信頼できる LAN で使ってください。端末の共通設定は取り込まず、対象イベントだけを反映します。"),
        )
        .child(
            btn_danger("legacy-sync-stop", "受信セッションを閉じる").on_click(cx.listener(
                |this, _, _, cx| {
                    this.state.legacy_sync = None;
                    cx.notify();
                },
            )),
        );
    match &session.status {
        LegacySyncStatus::Waiting => section
            .child(qr_view(session.qr.clone()))
            .child(format!("受信待ち（残り {} 秒）", session.remaining().as_secs())),
        LegacySyncStatus::Ready(ready) => section
            .child(sync_diff_lines(&ready.diff, Direction::Receive))
            .child(btn_primary("legacy-sync-confirm", "この内容で PC に反映する").on_click(
                cx.listener(|this, _, _, cx| {
                    let result = (|| {
                        anyhow::ensure!(!this.state.dirty, "未保存の編集を保存してください");
                        let session = this.state.legacy_sync.as_mut().ok_or_else(|| {
                            anyhow::anyhow!("旧 APK の受信セッションがありません")
                        })?;
                        let dir = session.event_dir_name.clone();
                        anyhow::ensure!(
                            this.state.current_event.as_ref().is_some_and(|event| event.entry.dir_name == dir),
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
            )),
        LegacySyncStatus::Applied(backup) => {
            section
                .child(format!("受信内容を反映しました。バックアップ: {}", backup.display()))
                .when(session.delivery_unconfirmed, |d| {
                    d.child("端末が完了通知を受け取ったか確認できません。再送する前に PC の反映結果を確認してください。")
                })
        }
        LegacySyncStatus::Failed(error) => section.child(format!("受信に失敗しました: {error}")),
        LegacySyncStatus::Expired => section.child("受信の有効期限が切れました。"),
    }
}

fn sync_diff_lines(diff: &eap_pipeline::diff::SyncDiff, direction: Direction) -> Div {
    let mut block = div().flex().flex_col().gap_2();
    if diff.is_empty() {
        return block.child("差分はありません（内容は同じです）");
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

/// 単一イベントの Android 同期（QR・自動確認・差分プレビュー・確定）。
fn sync_section(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let sync = app.state.sync_session.clone();
    let local_ip = app.state.local_ip;
    let status = app.state.sync_ui.status;
    let finished = matches!(status, "mobile-applied" | "cancelled" | "expired" | "error");

    let mut section = panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(format!(
                            "Android LAN 双方向同期（ポート {UPLOAD_PORT} / {DOWNLOAD_PORT}）"
                        )),
                )
                .child(badge(
                    format!("LAN IP: {local_ip}"),
                    if local_ip.is_loopback() { rgb(WARNING) } else { rgb(ACCENT) },
                )),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_SECONDARY))
                .child("Android アプリ（shopping-app / EventTrail）と選択中のイベントを同期します。端末から届いた内容は、差分を確認して「反映する」を押すまで PC のデータに触れません。"),
        )
        .when(local_ip.is_loopback(), |d| {
            d.child(
                div()
                    .text_xs()
                    .text_color(rgb(WARNING))
                    .child("LAN の IP アドレスを検出できません。端末から接続できない可能性があります。"),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(btn_primary("btn-sync-send", "PC → Android 送信開始").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.begin_sync(Direction::Send, cx);
                    }),
                ))
                .child(btn_primary("btn-sync-recv", "Android → PC 受信開始").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.begin_sync(Direction::Receive, cx);
                    }),
                ))
                .when(sync.is_some(), |d| {
                    let label = if finished {
                        "セッションを閉じる"
                    } else {
                        "同期を中止（反映しない）"
                    };
                    d.child(btn_danger("btn-sync-stop", label).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.state.stop_single_event_sync();
                            this.state.set_info(if finished {
                                "同期セッションを閉じました"
                            } else {
                                "同期を中止しました"
                            });
                            cx.notify();
                        },
                    )))
                }),
        );

    let Some(handle) = sync else {
        return section;
    };
    let remaining_min = handle.session.remaining().as_secs().div_ceil(60);
    let status_color = match status {
        "mobile-applied" => SUCCESS,
        "cancelled" | "expired" | "error" => DANGER,
        "pending" => WARNING,
        _ => ACCENT,
    };
    let url_for_copy = handle.qr_url.clone();
    let direction = handle.direction;

    let mut card = div()
        .p_3()
        .rounded_md()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_col()
        .gap_3()
        .when(status == "mobile-applied", |d| {
            d.child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_SECONDARY))
                    .child("端末に完了が表示されてからセッションを閉じてください。"),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(badge(handle.direction_label(), rgb(ACCENT)))
                .child(badge(
                    format!("状態: {}", status_label(status, direction)),
                    rgb(status_color),
                ))
                .when(!finished, |d| {
                    d.child(badge(
                        format!("残り {remaining_min} 分"),
                        rgb(TEXT_SECONDARY),
                    ))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(format!(
                            "イベント: {} (UID: {})",
                            handle.event_dir_name, handle.event_uid
                        )),
                ),
        );

    if !finished {
        card = card.child(
            div()
                .flex()
                .gap_4()
                .child(qr_view(handle.qr.clone()))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("端末のアプリでこの QR を読み取ってください。"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child("QR にはこの同期専用の合言葉が含まれます。画面を他人に見せないでください。有効期限は開始から 20 分です。"),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(rgb(BG_SURFACE))
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child(handle.qr_url.clone()),
                        )
                        .child(
                            div().child(btn("btn-copy-sync-url", "URL コピー").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        url_for_copy.clone(),
                                    ));
                                    this.state.set_info("同期 URL をクリップボードへコピーしました");
                                    cx.notify();
                                }),
                            )),
                        ),
                ),
        );
    }

    card = match app.state.sync_ui.preview.as_ref().map(|p| &p.state) {
        None if !finished => card.child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .child("端末からの送信を自動で確認しています…"),
        ),
        None => card,
        Some(PreviewState::Computing) => card.child(
            div()
                .text_sm()
                .text_color(rgb(WARNING))
                .child("受信したデータを検証し、差分を計算しています…"),
        ),
        Some(PreviewState::Failed(reason)) => card.child(
            div()
                .text_sm()
                .text_color(rgb(DANGER))
                .child(format!("受信した内容を確認できません（PC のデータは変更していません）: {reason}")),
        ),
        Some(PreviewState::Applied { backup }) => card.child(
            div()
                .text_sm()
                .text_color(rgb(SUCCESS))
                .child(format!(
                    "PC へ反映しました。反映前の内容は {} に保存してあります（元に戻すときはこのフォルダーの内容でイベントフォルダーを置き換えます）。",
                    backup.display()
                )),
        ),
        Some(PreviewState::Ready(ready)) => {
            let diff = &ready.diff;
            let (heading, confirm_label) = match direction {
                Direction::Receive => (
                    "反映すると PC のこのイベントが次のように変わります",
                    "この内容で PC に反映する",
                ),
                Direction::Send => (
                    "送信すると端末のこのイベントが次のように変わります",
                    "この内容で端末へ送信する",
                ),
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
                .when(direction == Direction::Receive, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("反映前の内容は自動でバックアップされます。未保存の編集がある場合は先に保存してください。"),
                    )
                })
                .child(
                    div().child(btn_primary("btn-sync-confirm", confirm_label).on_click(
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
                    )),
                )
        }
    };
    section = section.child(card);
    section
}

impl EventAutoPinApp {
    /// 同期を始め、成功したら自動確認（ポーリング）を開始する。失敗は画面に出す。
    fn begin_sync(&mut self, direction: Direction, cx: &mut Context<Self>) {
        match self.state.start_single_event_sync(direction) {
            Ok(_) => {
                self.state.set_info(format!(
                    "同期を開始しました（ポート {UPLOAD_PORT}/{DOWNLOAD_PORT}）。端末で QR を読み取ってください"
                ));
                self.schedule_sync_poll(cx);
            }
            Err(e) => self.state.set_error(format!("同期を開始できません: {e:#}")),
        }
        cx.notify();
    }
}
