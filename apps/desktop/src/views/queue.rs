//! タブ 1: クロール実行（旧 UI の Step 1〜4 パネル構成＋永続 SQLite キュー＋色分けログ表示）。

use std::path::Path;
use std::sync::atomic::Ordering;

use chrono::{Duration, Utc};
use eap_core::llm_settings::{ROLES, role_label};
use eap_core::reprocess_history::ReprocessState;
use eap_pipeline::crawl::{
    CrawlForm, CrawlOptions, DEFAULT_DAYS_AFTER, DEFAULT_DAYS_BEFORE, MAX_DAYS, parse_event_date,
    parse_urls,
};
use eap_pipeline::queue::Kind;
use gpui::{Context, Div, IntoElement, Stateful, Window, div, prelude::*, px, rgb};
use serde_json::json;

use crate::app::EventAutoPinApp;
use crate::state::ActiveTab;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger,
    btn_primary, job_state_color, panel, toggle_chip,
};

const HELP_CRAWL_OVERVIEW: &str = "イベントサイトからサークル情報・おしながき・マップを収集し、解析します。「実行開始」または Ctrl+Enter で巡回・解析をすぐ開始します。";
const HELP_CRAWL_SOURCES: &str = "巡回URLは空白・改行・カンマ区切りで複数指定できます。選択イベントに保存済みのマップURL・追加プロンプトは実行時に自動で引き継ぎます。";
const HELP_CRAWL_OPTIONS: &str = "おしながき取得・サークル画像取得・Twitter/X収集・Grok検索のON/OFFと、開催日前後の検索対象期間を設定します。";
const HELP_CRAWL_COOKIE: &str = "プロジェクトの cookies/ フォルダに Netscape 形式の .txt（最大2MB）を置くと、X 収集時に自動検出します。詳細は「設定」タブで確認できます。";
const HELP_CRAWL_OUTPUT: &str =
    "データは選択イベントのフォルダに保存します。保存先は左のイベント選択に連動します。";
const HELP_CRAWL_MODELS: &str = "処理ごとに使用する主モデルとフォールバックの現在設定です。プロバイダー・モデル・推論 effort の変更は「設定」タブで行えます。";
const HELP_CRAWL_REPROCESS: &str = "選択中サークルの X 投稿URL またはローカル画像から、おしながき情報を個別に再解析してキューへ登録します。";

fn help_trigger(
    id: &'static str,
    help_text: &'static str,
    cx: &mut Context<EventAutoPinApp>,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(20.0))
        .h(px(20.0))
        .flex_none()
        .rounded_full()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(TEXT_SECONDARY))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(BG_HOVER))
                .border_color(rgb(ACCENT))
                .text_color(rgb(TEXT_PRIMARY))
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_help_popover(help_text, cx);
        }))
        .child("?")
}

fn step_heading(
    step: &'static str,
    title: &'static str,
    help: Option<(&'static str, &'static str)>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(20.0))
                .h(px(20.0))
                .flex_none()
                .rounded_full()
                .bg(rgb(ACCENT))
                .text_xs()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(rgb(0xffffff))
                .flex()
                .items_center()
                .justify_center()
                .child(step),
        )
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT_PRIMARY))
                .child(title),
        )
        .when_some(help, |el, (id, text)| el.child(help_trigger(id, text, cx)))
}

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
        .w(px(76.0))
        .flex_none()
        .text_xs()
        .text_color(rgb(TEXT_SECONDARY))
        .child(text)
}

fn parse_days_input(raw: &str, default: u32) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(default);
    }
    let digits = trimmed.strip_prefix('+').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|days| *days <= MAX_DAYS)
}

/// 開催日と前後日数から、旧 UI と同じ検索対象期間表示（`YYYY-MM-DD 〜 YYYY-MM-DD`）を組み立てる。
fn compute_date_range_display(form: &CrawlForm) -> (String, u32) {
    let Some(before) = parse_days_input(&form.days_before, DEFAULT_DAYS_BEFORE) else {
        return (
            "検索対象期間: 前後日数を 0〜3650 の整数で指定してください".into(),
            DANGER,
        );
    };
    let Some(after) = parse_days_input(&form.days_after, DEFAULT_DAYS_AFTER) else {
        return (
            "検索対象期間: 前後日数を 0〜3650 の整数で指定してください".into(),
            DANGER,
        );
    };
    if form.event_date.trim().is_empty() {
        return (
            "検索対象期間: イベントを選択（または開催日を入力）してください".into(),
            TEXT_MUTED,
        );
    }
    let Some(base) = parse_event_date(&form.event_date) else {
        return (
            "検索対象期間: 開催日（YYYY-MM-DD）を確認してください".into(),
            DANGER,
        );
    };
    let from = base - Duration::days(i64::from(before));
    let to = base + Duration::days(i64::from(after));
    let today_utc = Utc::now().date_naive();
    let future_only =
        from > today_utc && form.options.collect_catalogs && form.options.enable_twitter_catalog;
    if future_only {
        (
            format!(
                "検索対象期間: {} 〜 {}（両端を含む・UTC）※開始日が未来のため X 検索結果が空になる可能性があります",
                from.format("%Y-%m-%d"),
                to.format("%Y-%m-%d"),
            ),
            WARNING,
        )
    } else {
        (
            format!(
                "検索対象期間: {} 〜 {}（両端を含む・UTC）",
                from.format("%Y-%m-%d"),
                to.format("%Y-%m-%d"),
            ),
            TEXT_SECONDARY,
        )
    }
}

fn open_folder_in_os(dir: &str) -> Result<(), String> {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return Err("出力先フォルダが指定されていません".into());
    }
    let path = Path::new(trimmed);
    if !path.exists() {
        return Err(format!("出力先フォルダが存在しません: {trimmed}"));
    }
    #[cfg(target_os = "windows")]
    let spawn_result = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let spawn_result = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let spawn_result = std::process::Command::new("xdg-open").arg(path).spawn();

    spawn_result
        .map(|_| ())
        .map_err(|e| format!("フォルダを開けません: {e}"))
}

fn preview_panel(
    preview: Option<eap_pipeline::site_preview::SitePreview>,
    feedback_input: gpui::Entity<crate::text_input::TextInput>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    const SHOWN: usize = 10;
    let Some(preview) = preview else {
        return div();
    };
    let rows = preview.rows();
    let total = rows.len();
    div()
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
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(badge(format!("下見抽出: {total} 件"), rgb(SUCCESS)))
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
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(preview.source_url.clone()),
                ),
        )
        .child(
            div()
                .id("preview-rows")
                .max_h(px(120.0))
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
                                .w(px(64.0))
                                .flex_none()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(row.space),
                        )
                        .child(div().flex_1().min_w_0().child(row.name))
                        .child(
                            div()
                                .w(px(110.0))
                                .flex_none()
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
                .child(div().flex_1().min_w_0().child(feedback_input))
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

fn short_provider(provider: &str) -> &str {
    provider
        .strip_prefix("api:")
        .or_else(|| provider.strip_prefix("cli:"))
        .unwrap_or(provider)
}

fn model_summary_table(app: &EventAutoPinApp) -> Div {
    let mut table = div()
        .rounded_sm()
        .bg(rgb(BG_BASE))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_col()
        .child(
            div()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .bg(rgb(BG_ELEVATED))
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT_SECONDARY))
                .child(div().w(px(92.0)).flex_none().child("処理"))
                .child(div().flex_1().min_w_0().child("主モデル"))
                .child(div().w(px(108.0)).flex_none().child("フォールバック")),
        );

    for (idx, role) in ROLES.iter().enumerate() {
        let draft = app.state.settings.roles.get(idx);
        let primary_text = draft.map_or_else(
            || "未設定".to_string(),
            |d| {
                let model = if d.primary.model.is_empty() {
                    "未設定"
                } else {
                    d.primary.model.as_str()
                };
                let prov = short_provider(&d.primary.provider);
                if d.primary.effort.is_empty() || d.primary.effort == "none" {
                    format!("{prov}: {model}")
                } else {
                    format!("{prov}: {model} ({})", d.primary.effort)
                }
            },
        );
        let fallback_text = draft.map_or_else(
            || "—".to_string(),
            |d| {
                if !d.fallback_enabled || d.fallback.model.is_empty() {
                    "無効".to_string()
                } else {
                    format!(
                        "{}: {}",
                        short_provider(&d.fallback.provider),
                        d.fallback.model
                    )
                }
            },
        );

        table = table.child(
            div()
                .px_2()
                .py(px(4.0))
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .w(px(92.0))
                        .flex_none()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(role_label(*role)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(primary_text),
                )
                .child(
                    div()
                        .w(px(108.0))
                        .flex_none()
                        .overflow_hidden()
                        .text_color(rgb(TEXT_MUTED))
                        .child(fallback_text),
                ),
        );
    }
    table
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
    let pending_job_ids: Vec<i64> = jobs
        .iter()
        .filter(|j| matches!(j.state.as_str(), "queued" | "retry"))
        .map(|j| j.id)
        .collect();
    let pending_count = pending_job_ids.len();

    let form = app.crawl_form(cx);
    let check = form.check();
    let options = form.options.clone();
    let (valid_urls, _) = parse_urls(&form.urls);
    let (date_range_text, date_range_color) = compute_date_range_display(&form);
    let event_display = app.state.current_event.as_ref().map(|loaded| {
        let name = loaded.document.event_name();
        let date = loaded.document.event_date();
        if name.trim().is_empty() {
            loaded.entry.dir_name.clone()
        } else if date.trim().is_empty() {
            name.to_string()
        } else {
            format!("{name} ({date})")
        }
    });
    let run_ready = check.is_ok();
    let preview = app.state.extras.preview.clone();
    let cookie_summary = match &app.state.settings.cookie {
        Some(Ok(report)) => (
            format!("Cookie: {}/{} 件有効", report.valid, report.total),
            if report.valid > 0 { SUCCESS } else { WARNING },
        ),
        Some(Err(_)) => ("Cookie: 確認エラー".into(), DANGER),
        None => ("Cookie: 未確認".into(), TEXT_MUTED),
    };

    // Step 1: 収集対象（イベントソース）
    let step1_panel = panel()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(step_heading(
                    "1",
                    "収集対象（イベントソース）",
                    Some(("help-crawl-sources", HELP_CRAWL_SOURCES)),
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(badge(
                            format!("{} URL", valid_urls.len()),
                            if valid_urls.is_empty() {
                                rgb(TEXT_MUTED)
                            } else {
                                rgb(ACCENT)
                            },
                        ))
                        .child(btn("btn-q-preview", "巡回URLを下見").text_xs().on_click(
                            cx.listener(|this, _, _, cx| {
                                let raw = this.crawl_url_input.read(cx).text().to_string();
                                let url = parse_urls(&raw).0.into_iter().next().unwrap_or_default();
                                let job = this.state.enqueue_site_preview(&url);
                                this.after_enqueue("サイト解析の下見", job, cx);
                            }),
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_label("巡回URL"))
                .child(div().flex_1().min_w_0().child(app.crawl_url_input.clone())),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_label("開催日"))
                .child(div().w(px(160.0)).child(app.crawl_date_input.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child("YYYY-MM-DD"),
                ),
        )
        .when(preview.is_some(), |el| {
            el.child(preview_panel(
                preview,
                app.preview_feedback_input.clone(),
                cx,
            ))
        });

    // Step 2: 収集オプション（期間計算表示含む）
    let step2_panel = panel()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(step_heading(
            "2",
            "収集オプション",
            Some(("help-crawl-options", HELP_CRAWL_OPTIONS)),
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(toggle_button(
                    cx,
                    "opt-collect-catalogs",
                    "おしながき取得",
                    options.collect_catalogs,
                    |o| o.collect_catalogs = !o.collect_catalogs,
                ))
                .child(toggle_button(
                    cx,
                    "opt-skip-images",
                    "サークル画像を取得",
                    !options.skip_circle_images,
                    |o| o.skip_circle_images = !o.skip_circle_images,
                ))
                .child(toggle_button(
                    cx,
                    "opt-twitter",
                    "Twitter / X 収集",
                    options.enable_twitter_catalog,
                    |o| o.enable_twitter_catalog = !o.enable_twitter_catalog,
                )),
        )
        .child(
            div()
                .p_2()
                .rounded_sm()
                .bg(rgb(BG_ELEVATED))
                .border_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child("検索期間（開催日の前後）: 前"),
                        )
                        .child(div().w(px(68.0)).child(app.crawl_days_before_input.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child("日 〜 後"),
                        )
                        .child(div().w(px(68.0)).child(app.crawl_days_after_input.clone()))
                        .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("日")),
                )
                .child(
                    div()
                        .id("crawl-date-range")
                        .text_xs()
                        .text_color(rgb(date_range_color))
                        .child(date_range_text),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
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
                        .child(badge(cookie_summary.0, rgb(cookie_summary.1)))
                        .child(help_trigger("help-crawl-cookie", HELP_CRAWL_COOKIE, cx)),
                ),
        );

    // Step 3: その他の設定＋出力先
    let step3_panel = panel()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(step_heading("3", "その他の設定", None, cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(toggle_button(
                    cx,
                    "opt-backup",
                    "バックアップ",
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
                    "opt-verbose",
                    "詳細ログ",
                    options.verbose,
                    |o| o.verbose = !o.verbose,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_label("保存先"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(app.crawl_output_input.clone()),
                )
                .child(
                    btn("btn-q-open-output", "出力フォルダを開く")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let dir = this.crawl_output_input.read(cx).text().to_string();
                            if let Err(err) = open_folder_in_os(&dir) {
                                this.state.set_error(err);
                                cx.notify();
                            }
                        })),
                )
                .child(help_trigger("help-crawl-output", HELP_CRAWL_OUTPUT, cx)),
        );

    // Step 4: AIモデル設定＋個別再処理キュー
    let step4_panel = panel()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(step_heading(
                    "4",
                    "AIモデル設定",
                    Some(("help-crawl-models", HELP_CRAWL_MODELS)),
                    cx,
                ))
                .child(
                    btn("btn-q-open-settings", "モデル詳細設定")
                        .text_xs()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.switch_tab(ActiveTab::Settings, window, cx);
                        })),
                ),
        )
        .child(model_summary_table(app));

    let reprocess_panel =
        panel()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().items_center().justify_between().gap_2().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("再処理キュー（X URL / 画像）"),
                        )
                        .child(help_trigger(
                            "help-crawl-reprocess",
                            HELP_CRAWL_REPROCESS,
                            cx,
                        )),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(app.reprocess_url_input.clone()),
                    )
                    .child(
                        btn("btn-q-reprocess-url", "X URL 再処理")
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let url = this.reprocess_url_input.read(cx).text().to_string();
                                let job = this.state.enqueue_reprocess_x_url(&url);
                                this.after_enqueue("X URL 再処理", job, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(app.reprocess_image_input.clone()),
                    )
                    .child(btn("btn-q-reprocess-img", "画像再解析").text_xs().on_click(
                        cx.listener(|this, _, _, cx| {
                            let img = this.reprocess_image_input.read(cx).text().to_string();
                            let job = this.state.enqueue_reprocess_image(&img);
                            this.after_enqueue("画像再解析", job, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        btn("btn-q-validate", "入力検証")
                            .text_xs()
                            .when(!run_ready, |b| b.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let form = this.crawl_form(cx);
                                let job = this.state.enqueue_validate_crawl(&form);
                                this.after_enqueue("入力検証", job, cx);
                            })),
                    )
                    .child(
                        btn("btn-q-x-catalog", "Xおしながきのみ収集")
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let form = this.crawl_form(cx);
                                let job = this.state.enqueue_extract_catalogs(&form);
                                this.after_enqueue("X おしながき収集", job, cx);
                            })),
                    )
                    .child(
                        btn("btn-q-ping", "疎通テスト (Ping)")
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let job = this.state.enqueue_job(Kind::Ping, json!({}), 1);
                                this.after_enqueue("Ping", job, cx);
                            })),
                    ),
            );

    // 実行バー（旧 UI の crawl-run-bar 再現）
    let check_badge = if run_ready {
        if check.warnings.is_empty() {
            badge("実行可能", rgb(SUCCESS))
        } else {
            badge(
                format!("実行可能（注意 {} 件）", check.warnings.len()),
                rgb(WARNING),
            )
        }
    } else {
        badge(
            check
                .errors
                .first()
                .cloned()
                .unwrap_or_else(|| "設定を確認してください".into()),
            rgb(DANGER),
        )
    };

    let run_bar = div()
        .px_4()
        .py_2()
        .bg(rgb(BG_SURFACE))
        .border_b_1()
        .border_color(rgb(BORDER_SUBTLE))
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
                .child(if running {
                    badge("ワーカー実行中...", rgb(ACCENT))
                } else if run_ready {
                    badge("実行準備完了", rgb(SUCCESS))
                } else {
                    badge("実行準備", rgb(WARNING))
                })
                .child(match &event_display {
                    Some(name) => badge(name.clone(), rgb(ACCENT)),
                    None => badge("イベント未選択", rgb(WARNING)),
                })
                .child(check_badge),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!("並列:{concurrency}")),
                        )
                        .child(
                            btn("btn-q-conc-dec", "−")
                                .px_2()
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.worker_concurrency =
                                        this.worker_concurrency.saturating_sub(1).max(1);
                                    cx.notify();
                                })),
                        )
                        .child(
                            btn("btn-q-conc-inc", "+")
                                .px_2()
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.worker_concurrency = (this.worker_concurrency + 1).min(8);
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    btn_primary("btn-q-crawl", "▶ 実行開始")
                        .when(!run_ready, |b| b.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            let form = this.crawl_form(cx);
                            let check = form.check();
                            if !check.is_ok() {
                                if let Some(first_err) = check.errors.first() {
                                    this.state.set_error(format!(
                                        "巡回・解析を開始できません: {first_err}"
                                    ));
                                }
                                cx.notify();
                                return;
                            }
                            let job = this.state.enqueue_run_pipeline(&form);
                            this.after_enqueue("巡回・解析", job, cx);
                        })),
                )
                .when(!running && pending_count > 0, |el| {
                    el.child(
                        btn("btn-q-drain", format!("待機キュー開始 ({pending_count})"))
                            .text_xs()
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
                            })),
                    )
                })
                .when(running || pending_count > 0, |el| {
                    let ids = pending_job_ids.clone();
                    el.child(btn_danger("btn-q-cancel-all", "キャンセル").on_click(
                        cx.listener(move |this, _, _, cx| {
                            let mut cancelled = 0usize;
                            for id in &ids {
                                if matches!(this.state.cancel_job(*id), Ok(true)) {
                                    cancelled += 1;
                                }
                            }
                            if cancelled > 0 {
                                this.state.set_info(format!(
                                    "待機中のジョブ {cancelled} 件をキャンセルしました"
                                ));
                            } else if this.state.worker_running.load(Ordering::SeqCst) {
                                this.state.set_info(
                                    "実行中のジョブが完了次第ワーカーは停止します（待機ジョブはありません）",
                                );
                            }
                            cx.notify();
                        }),
                    ))
                })
                .child(
                    btn("btn-q-refresh", "更新")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.refresh_queue();
                            cx.notify();
                        })),
                ),
        );

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(BG_BASE))
        // ヘッダーバー
        .child(
            div()
                .px_4()
                .py_2()
                .bg(rgb(BG_SURFACE))
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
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
                                .text_base()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("▶ クロール実行"),
                        )
                        .child(help_trigger(
                            "help-crawl-overview",
                            HELP_CRAWL_OVERVIEW,
                            cx,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            btn("btn-q-reset-form", "選択イベントの値に戻す")
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reset_crawl_form(cx);
                                    cx.notify();
                                })),
                        ),
                ),
        )
        // 上部フォーム（Step 1〜4 を 2 カラムで整理、縦スクロール可能）
        .child(
            div()
                .id("queue-form-scroll")
                .flex_1()
                .min_h(px(260.0))
                .overflow_y_scroll()
                .p_3()
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(step1_panel)
                                .child(step2_panel)
                                .child(step3_panel),
                        )
                        .child(
                            div()
                                .w(px(370.0))
                                .flex_none()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(step4_panel)
                                .child(reprocess_panel),
                        ),
                )
                .when(!check.errors.is_empty() || !check.warnings.is_empty(), |el| {
                    el.child(
                        div()
                            .id("crawl-check")
                            .p_2()
                            .rounded_md()
                            .bg(rgb(BG_ELEVATED))
                            .border_1()
                            .border_color(rgb(if run_ready { WARNING } else { DANGER }))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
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
                }),
        )
        // 実行バー
        .child(run_bar)
        // 下部 2 ペイン: 左=永続キュージョブ一覧 / 右=色分け実行ログ＋再処理履歴（隠さず維持）
        .child(
            div()
                .h(px(210.0))
                .flex_none()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    div()
                        .id("queue-jobs-scroll")
                        .flex_1()
                        .min_w_0()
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
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(format!("キュージョブ ({} 件)", jobs.len())),
                                )
                                .child(
                                    btn("btn-q-all-logs", "全ログ表示")
                                        .text_xs()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.selected_job_id = None;
                                            this.state.refresh_queue();
                                            cx.notify();
                                        })),
                                ),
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
                            let unsuccessful =
                                matches!(job.state.as_str(), "failed" | "cancelled");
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
                                .border_color(rgb(if is_sel { ACCENT } else { BORDER_SUBTLE }))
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
                                                .overflow_hidden()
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
                                                    .text_xs()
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
                                                    .text_xs()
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
                                                    .flex_none()
                                                    .text_color(lvl_color)
                                                    .child(format!("[#{jid} {level}]")),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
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
                                        .child("X URL 再処理履歴（直近 80 件）"),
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
                                                    .child("保存された再処理履歴はありません"),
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
                        ),
                ),
        )
        .into_any_element()
}
