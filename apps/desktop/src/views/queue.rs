//! タブ 4: 収集・解析の永続 SQLite キュー、巡回・解析フォーム、X URL / 画像再処理、再試行、並列実行、ログ表示。

use std::sync::atomic::Ordering;

use eap_pipeline::crawl::CrawlOptions;
use gpui::{Context, Div, IntoElement, Stateful, Window, div, prelude::*, px, rgb};
use serde_json::json;

use crate::app::EventAutoPinApp;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_SUBTLE, DANGER,
    SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger,
    btn_primary, job_state_color, toggle_chip,
};
use eap_core::reprocess_history::ReprocessState;
use eap_pipeline::queue::Kind;

fn toggle_button(
    cx: &mut Context<EventAutoPinApp>,
    id: &'static str,
    label: &str,
    on: bool,
    flip: fn(&mut CrawlOptions),
) -> Stateful<Div> {
    toggle_chip(id, label, on).on_click(cx.listener(move |this, _, _, cx| {
        flip(&mut this.state.crawl_options);
        cx.notify();
    }))
}

fn field_label(text: &'static str) -> Div {
    div()
        .w(px(72.0))
        .flex_none()
        .text_xs()
        .text_color(rgb(TEXT_SECONDARY))
        .child(text)
}

/// サイト解析のプレビュー: HTML の取得と抽出だけを行い（画像は保存せず、`event.json` も変えない）、
/// 抽出されたサークルを一覧で確認する。違っていれば修正指示を付けて再解析できる。
fn preview_panel(
    preview: Option<eap_pipeline::site_preview::SitePreview>,
    feedback_input: gpui::Entity<crate::text_input::TextInput>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    const SHOWN: usize = 12;
    let panel = div()
        .p_2()
        .rounded_md()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(
                            "サイト解析の下見（取得と抽出のみ・画像と event.json は変更しません）",
                        ),
                )
                .child(btn("btn-q-preview", "巡回URLを下見").on_click(cx.listener(
                    |this, _, _, cx| {
                        let raw = this.crawl_url_input.read(cx).text().to_string();
                        let url = eap_pipeline::crawl::parse_urls(&raw)
                            .0
                            .into_iter()
                            .next()
                            .unwrap_or_default();
                        let job = this.state.enqueue_site_preview(&url);
                        this.after_enqueue("サイト解析の下見", job, cx);
                    },
                ))),
        );
    let Some(preview) = preview else {
        return panel.child(
            div()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .child("まだ下見の結果はありません。上の巡回URLの先頭 1 件を、設定済みの AI で 1 回だけ解析します。"),
        );
    };
    let rows = preview.rows();
    let total = rows.len();
    panel
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(badge(format!("{total} 件を抽出"), rgb(SUCCESS)))
                .child(badge(
                    if preview.adapter.is_empty() {
                        "アダプター不明".to_string()
                    } else {
                        preview.adapter.clone()
                    },
                    rgb(ACCENT),
                ))
                .when(preview.rounds > 0, |d| {
                    d.child(badge(format!("修正 {} 回", preview.rounds), rgb(WARNING)))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(preview.source_url.clone()),
                ),
        )
        .child(
            div()
                .id("preview-rows")
                .max_h(px(160.0))
                .overflow_y_scroll()
                .p_2()
                .rounded_sm()
                .bg(rgb(BG_BASE))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(rows.into_iter().take(SHOWN).map(|row| {
                    div()
                        .flex()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(
                            div()
                                .w(px(70.0))
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(row.space),
                        )
                        .child(div().flex_1().child(row.name))
                        .child(
                            div()
                                .w(px(120.0))
                                .text_color(rgb(TEXT_MUTED))
                                .child(row.penname),
                        )
                }))
                .when(total > SHOWN, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(format!("ほか {} 件", total - SHOWN)),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(feedback_input))
                .child(
                    btn("btn-q-reparse", "修正指示で再解析").on_click(cx.listener(
                        |this, _, _, cx| {
                            let feedback = this.preview_feedback_input.read(cx).text().to_string();
                            let job = this.state.enqueue_reparse(&feedback);
                            this.after_enqueue("修正指示つきの再解析", job, cx);
                        },
                    )),
                ),
        )
}

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let running = app.state.worker_running.load(Ordering::SeqCst);
    let concurrency = app.worker_concurrency;
    let jobs = app.state.queue_jobs.clone();
    let logs = app.state.queue_logs.clone();
    let selected_job = app.state.selected_job_id;
    let history_lines = app.state.reprocess_history_lines(80);

    // 入力欄の現在値から、実行できるかをその場で示す（送信時にも同じ検査を再実行する）。
    let form = app.crawl_form(cx);
    let check = form.check();
    let options = form.options.clone();
    let event_label = app
        .state
        .current_event
        .as_ref()
        .map(|loaded| loaded.entry.dir_name.clone());
    let run_ready = check.is_ok();
    let preview = app.state.extras.preview.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            // 上部コントロール: 巡回・解析フォーム + パイプライン投入 + ワーカー並列制御。
            // 入力エラーが増えても下のジョブ一覧・ログを押し潰さないよう、高さを抑えてスクロールさせる。
            div()
                .id("queue-form-scroll")
                .max_h(px(420.0))
                .flex_none()
                .overflow_y_scroll()
                .p_4()
                .bg(rgb(BG_SURFACE))
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("巡回・解析の設定"),
                        )
                        .child(match event_label {
                            Some(name) => badge(format!("対象イベント: {name}"), rgb(ACCENT)),
                            None => badge("イベント未選択", rgb(WARNING)),
                        })
                        .child(btn("btn-q-reset-form", "選択イベントの値に戻す").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.reset_crawl_form(cx);
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(field_label("巡回URL"))
                        .child(div().flex_1().child(app.crawl_url_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(field_label("出力先"))
                        .child(div().flex_1().child(app.crawl_output_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(field_label("開催日"))
                        .child(div().w(px(170.0)).child(app.crawl_date_input.clone()))
                        .child(field_label("前日数"))
                        .child(div().w(px(90.0)).child(app.crawl_days_before_input.clone()))
                        .child(field_label("後日数"))
                        .child(div().w(px(90.0)).child(app.crawl_days_after_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(toggle_button(
                            cx,
                            "opt-collect-catalogs",
                            "おしながき収集",
                            options.collect_catalogs,
                            |o| o.collect_catalogs = !o.collect_catalogs,
                        ))
                        .child(toggle_button(
                            cx,
                            "opt-twitter",
                            "X検索",
                            options.enable_twitter_catalog,
                            |o| o.enable_twitter_catalog = !o.enable_twitter_catalog,
                        ))
                        .child(toggle_button(
                            cx,
                            "opt-grok",
                            "Grok検索",
                            options.use_grok_search,
                            |o| o.use_grok_search = !o.use_grok_search,
                        ))
                        .child(
                            btn(
                                "opt-grok-mode",
                                format!("Grok方式: {}", options.grok_search_mode),
                            )
                            .text_xs()
                            .when(!options.use_grok_search, |b| b.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.crawl_options.cycle_grok_mode();
                                cx.notify();
                            })),
                        )
                        .child(toggle_button(
                            cx,
                            "opt-backup",
                            "実行前バックアップ",
                            options.backup,
                            |o| o.backup = !o.backup,
                        ))
                        .child(toggle_button(
                            cx,
                            "opt-reprocess",
                            "再処理",
                            options.reprocess,
                            |o| o.reprocess = !o.reprocess,
                        ))
                        .child(toggle_button(
                            cx,
                            "opt-coordinates",
                            "座標再生成",
                            options.regenerate_coordinates,
                            |o| o.regenerate_coordinates = !o.regenerate_coordinates,
                        ))
                        .child(toggle_button(
                            cx,
                            "opt-skip-images",
                            "サークル画像を省略",
                            options.skip_circle_images,
                            |o| o.skip_circle_images = !o.skip_circle_images,
                        ))
                        .child(toggle_button(
                            cx,
                            "opt-verbose",
                            "詳細ログ",
                            options.verbose,
                            |o| o.verbose = !o.verbose,
                        )),
                )
                .child(
                    // 入力チェックの結果。エラーは常に表示し、実行可能のときだけ緑にする。
                    div()
                        .id("crawl-check")
                        .p_2()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(if run_ready { SUCCESS } else { DANGER }))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .when(run_ready, |d| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(SUCCESS))
                                    .child("入力チェック: 実行可能"),
                            )
                        })
                        .children(check.errors.iter().map(|error| {
                            div()
                                .text_xs()
                                .text_color(rgb(DANGER))
                                .child(format!("入力エラー: {error}"))
                        }))
                        .children(check.warnings.iter().map(|warning| {
                            div()
                                .text_xs()
                                .text_color(rgb(WARNING))
                                .child(format!("注意: {warning}"))
                        })),
                )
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
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    btn("btn-q-validate", "入力検証を予約")
                                        .when(!run_ready, |b| b.opacity(0.5))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let form = this.crawl_form(cx);
                                            match this.state.enqueue_validate_crawl(&form) {
                                                Ok(id) => this.state.set_info(format!(
                                                    "入力検証ジョブ #{id} を登録しました"
                                                )),
                                                Err(e) => this.state.set_error(format!(
                                                    "入力検証を登録できません: {e}"
                                                )),
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    btn_primary("btn-q-crawl", "巡回・解析を実行予約")
                                        .when(!run_ready, |b| b.opacity(0.5))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let form = this.crawl_form(cx);
                                            match this.state.enqueue_run_pipeline(&form) {
                                                Ok(id) => this.state.set_info(format!(
                                                    "巡回・解析ジョブ #{id} を登録しました"
                                                )),
                                                Err(e) => this.state.set_error(format!(
                                                    "巡回・解析を登録できません: {e}"
                                                )),
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(btn("btn-q-x-catalog", "X おしながき収集予約").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let form = this.crawl_form(cx);
                                        match this.state.enqueue_extract_catalogs(&form) {
                                            Ok(id) => this.state.set_info(format!(
                                                "X おしながき収集 #{id} を登録しました"
                                            )),
                                            Err(e) => this.state.set_error(format!(
                                                "X おしながき収集を登録できません: {e}"
                                            )),
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(btn("btn-q-ping", "疎通テスト (Ping)").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        match this.state.enqueue_job(Kind::Ping, json!({}), 1) {
                                            Ok(id) => this
                                                .state
                                                .set_info(format!("Ping ジョブ #{id} を登録しました")),
                                            Err(e) => this.state.set_error(format!("{e}")),
                                        }
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(format!("並列数: {concurrency}")),
                                )
                                .child(btn("btn-q-conc-dec", "−").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.worker_concurrency =
                                            this.worker_concurrency.saturating_sub(1).max(1);
                                        cx.notify();
                                    },
                                )))
                                .child(btn("btn-q-conc-inc", "+").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.worker_concurrency = (this.worker_concurrency + 1).min(8);
                                        cx.notify();
                                    },
                                )))
                                .child(if running {
                                    badge("ワーカー実行中...", rgb(ACCENT)).into_any_element()
                                } else {
                                    btn_primary("btn-q-drain", "キュー処理を開始")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let w = this.worker_concurrency;
                                            match this.state.start_queue_worker(w) {
                                                Ok(true) => {
                                                    this.state.set_info(format!(
                                                        "バックグラウンドワーカー（{w} 並列）を開始しました"
                                                    ));
                                                    this.schedule_worker_poll(cx);
                                                }
                                                Ok(false) => {
                                                    this.state.set_info("ワーカーはすでに実行中です")
                                                }
                                                Err(e) => this.state.set_error(format!("{e}")),
                                            }
                                            cx.notify();
                                        }))
                                        .into_any_element()
                                })
                                .child(btn("btn-q-refresh", "更新").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.refresh_queue();
                                        cx.notify();
                                    },
                                ))),
                        ),
                )
                .child(
                    // X URL / 画像再処理投入バー
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().child(app.reprocess_url_input.clone()))
                        .child(btn("btn-q-reprocess-url", "X URL 再処理予約").on_click(
                            cx.listener(|this, _, _, cx| {
                                let url = this.reprocess_url_input.read(cx).text().to_string();
                                match this.state.enqueue_reprocess_x_url(&url) {
                                    Ok(id) => this
                                        .state
                                        .set_info(format!("X URL 再処理 #{id} をキューへ登録しました")),
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            }),
                        ))
                        .child(div().flex_1().child(app.reprocess_image_input.clone()))
                        .child(btn("btn-q-reprocess-img", "画像再解析予約").on_click(
                            cx.listener(|this, _, _, cx| {
                                let img = this.reprocess_image_input.read(cx).text().to_string();
                                match this.state.enqueue_reprocess_image(&img) {
                                    Ok(id) => this
                                        .state
                                        .set_info(format!("画像再解析 #{id} をキューへ登録しました")),
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            }),
                        )),
                )
                .child(preview_panel(
                    preview,
                    app.preview_feedback_input.clone(),
                    cx,
                )),
        )
        .child(
            // 下部 2ペイン: 左=ジョブ一覧 / 右=選択ジョブの SQLite ログ + 再処理履歴（logs/eventtrail_studio.log）
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    div()
                        .id("queue-jobs-scroll")
                        .flex_1()
                        .h_full()
                        .overflow_y_scroll()
                        .p_3()
                        .bg(rgb(BG_BASE))
                        .border_r_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(format!(
                                            "永続キュージョブ ({} 件) - {}",
                                            jobs.len(),
                                            app.state.queue_path.display()
                                        )),
                                )
                                .child(btn("btn-q-all-logs", "全ログ表示").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.selected_job_id = None;
                                        this.state.refresh_queue();
                                        cx.notify();
                                    },
                                ))),
                        )
                        .when(jobs.is_empty(), |el| {
                            el.child(
                                div()
                                    .p_4()
                                    .text_sm()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("登録済みジョブはありません"),
                            )
                        })
                        .children(jobs.into_iter().map(|job| {
                            let job_id = job.id;
                            let is_sel = selected_job == Some(job_id);
                            let can_cancel = matches!(job.state.as_str(), "queued" | "retry");
                            let unsuccessful = matches!(job.state.as_str(), "failed" | "cancelled");
                            let requires_new_input = unsuccessful && job.requires_new_input();
                            let can_retry = unsuccessful && !requires_new_input;
                            div()
                                .id(("job-row", job_id as usize))
                                .p_2()
                                .rounded_md()
                                .bg(if is_sel {
                                    rgb(BG_SELECTED)
                                } else {
                                    rgb(BG_SURFACE)
                                })
                                .border_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.selected_job_id = Some(job_id);
                                    this.state.refresh_queue();
                                    cx.notify();
                                }))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(gpui::FontWeight::BOLD)
                                                        .text_color(rgb(TEXT_PRIMARY))
                                                        .child(format!("#{job_id} {}", job.kind)),
                                                )
                                                .child(badge(
                                                    job.state.clone(),
                                                    job_state_color(&job.state),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_MUTED))
                                                .child(format!(
                                                    "試行 {}/{} | 対象: {}",
                                                    job.attempt, job.max_attempts, job.resource
                                                )),
                                        )
                                        .when(requires_new_input, |d| {
                                            d.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(WARNING))
                                                    .child("外部処理の結果を確認してから、入力欄で改めて予約してください"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .when(can_retry, |d| {
                                            d.child(
                                                btn_primary(("btn-retry", job_id as usize), "再試行")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        match this.state.retry_job(job_id) {
                                                            Ok(true) => this.state.set_info(format!(
                                                                "ジョブ #{job_id} を再試行待ちにしました"
                                                            )),
                                                            Ok(false) => this
                                                                .state
                                                                .set_info("再試行できませんでした"),
                                                            Err(e) => {
                                                                this.state.set_error(format!("{e}"))
                                                            }
                                                        }
                                                        cx.notify();
                                                    })),
                                            )
                                        })
                                        .when(can_cancel, |d| {
                                            d.child(
                                                btn_danger(("btn-cancel", job_id as usize), "取消")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        match this.state.cancel_job(job_id) {
                                                            Ok(true) => this.state.set_info(format!(
                                                                "ジョブ #{job_id} をキャンセルしました"
                                                            )),
                                                            Ok(false) => this
                                                                .state
                                                                .set_info("キャンセルできませんでした"),
                                                            Err(e) => {
                                                                this.state.set_error(format!("{e}"))
                                                            }
                                                        }
                                                        cx.notify();
                                                    })),
                                            )
                                        }),
                                )
                        })),
                )
                .child(
                    div()
                        .id("queue-logs-scroll")
                        .w(px(460.0))
                        .flex_none()
                        .h_full()
                        .overflow_y_scroll()
                        .p_3()
                        .bg(rgb(BG_SURFACE))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(match selected_job {
                                    Some(id) => format!("実行ログ（ジョブ #{id}）"),
                                    None => format!("実行ログ（全ジョブ: {} 件）", logs.len()),
                                }),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .when(logs.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(TEXT_MUTED))
                                            .child("ログはまだありません"),
                                    )
                                })
                                .children(logs.into_iter().rev().take(120).map(
                                    |(jid, _at, level, msg)| {
                                        let lvl_color = match level.as_str() {
                                            "error" => rgb(DANGER),
                                            "warn" => rgb(WARNING),
                                            _ => rgb(SUCCESS),
                                        };
                                        div()
                                            .text_xs()
                                            .flex()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_color(lvl_color)
                                                    .child(format!("[#{jid} {level}]")),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_color(rgb(TEXT_PRIMARY))
                                                    .child(msg),
                                            )
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("X URL 再処理の履歴（logs/eventtrail_studio.log・直近80件）"),
                                )
                                .child(
                                    div()
                                        .id("reprocess-history")
                                        .p_2()
                                        .rounded_md()
                                        .bg(rgb(BG_BASE))
                                        .border_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .when(history_lines.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .child("保存された再処理履歴はありません。"),
                                            )
                                        })
                                        .children(history_lines.into_iter().map(|(state, line)| {
                                            let color = match state {
                                                ReprocessState::Succeeded => rgb(SUCCESS),
                                                ReprocessState::Failed => rgb(DANGER),
                                                ReprocessState::Running => rgb(ACCENT),
                                                ReprocessState::Accepted => rgb(WARNING),
                                            };
                                            div().text_xs().text_color(color).child(line)
                                        })),
                                ),
                        )
                ),
        )
        .into_any_element()
}
