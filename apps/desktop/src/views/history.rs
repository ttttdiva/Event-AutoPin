//! タブ 4: 過去出展検索（サークル単位グルーピング＋購入サマリー＋インライン頒布物展開）。

use std::collections::HashMap;
use std::path::PathBuf;

use eap_core::history_search::{HistorySearchItem, HistorySearchResult};
use eap_core::purchase::PurchaseStatus;
use gpui::{Context, Div, IntoElement, Stateful, Window, div, img, prelude::*, px, rgb};

use crate::app::EventAutoPinApp;
use crate::state::ActiveTab;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE, DANGER,
    SKIPPED, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_primary,
    panel,
};

const HELP_HISTORY_SEARCH: &str = "保存済みイベントから、本タイトルやサークル名を探します。空白・記号・全角半角・ひらがな/カタカナの違いや、少しの入力違いを吸収します。（記号・空白を除いて2文字以上入力してください）";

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

fn score_label_and_color(score: f64) -> (&'static str, u32) {
    if score >= 98.0 {
        ("完全一致", SUCCESS)
    } else if score >= 88.0 {
        ("部分一致", ACCENT)
    } else {
        ("近い候補", WARNING)
    }
}

fn match_kind_label(matched_by: &str) -> &'static str {
    if matched_by == "title" {
        "本タイトル一致"
    } else {
        "サークル一致"
    }
}

fn effective_item_status(item: &HistorySearchItem, circle_checked: Option<i64>) -> PurchaseStatus {
    item.checked
        .or(circle_checked)
        .map(PurchaseStatus::from_code)
        .unwrap_or(PurchaseStatus::NotYet)
}

fn item_status_symbol_and_color(status: PurchaseStatus) -> (&'static str, u32) {
    match status {
        PurchaseStatus::Bought => ("○ 購入済", SUCCESS),
        PurchaseStatus::CouldntBuy => ("× 買えなかった", DANGER),
        PurchaseStatus::Skipped => ("− 見送り", SKIPPED),
        PurchaseStatus::NotYet => ("未購入", ACCENT),
    }
}

struct PurchaseSummary {
    total: usize,
    bought: usize,
    couldnt_buy: usize,
    skipped: usize,
}

fn summarize_purchases(
    items: &[HistorySearchItem],
    circle_checked: Option<i64>,
) -> PurchaseSummary {
    let mut bought = 0usize;
    let mut couldnt_buy = 0usize;
    let mut skipped = 0usize;
    for item in items {
        match effective_item_status(item, circle_checked) {
            PurchaseStatus::Bought => bought += 1,
            PurchaseStatus::CouldntBuy => couldnt_buy += 1,
            PurchaseStatus::Skipped => skipped += 1,
            PurchaseStatus::NotYet => {}
        }
    }
    PurchaseSummary {
        total: items.len(),
        bought,
        couldnt_buy,
        skipped,
    }
}

fn render_purchase_summary(hit: &HistorySearchResult) -> Div {
    let summary = summarize_purchases(&hit.items, hit.circle_checked);
    if summary.total == 0 {
        return div()
            .text_xs()
            .text_color(rgb(TEXT_MUTED))
            .child("アイテム情報なし");
    }
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(SUCCESS))
                .child(format!("○ 購入済 {}/{}", summary.bought, summary.total)),
        )
        .when(summary.couldnt_buy > 0, |el| {
            el.child(
                div()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(DANGER))
                    .child(format!("× {}", summary.couldnt_buy)),
            )
        })
        .when(summary.skipped > 0, |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(rgb(SKIPPED))
                    .child(format!("− {}", summary.skipped)),
            )
        })
}

fn render_item_rows(hit: &HistorySearchResult) -> Div {
    if hit.items.is_empty() {
        return div()
            .px_3()
            .py_2()
            .text_xs()
            .text_color(rgb(TEXT_MUTED))
            .child("アイテム情報なし");
    }
    div()
        .px_3()
        .py_2()
        .bg(rgb(BG_BASE))
        .border_t_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_col()
        .gap_1()
        .children(hit.items.iter().map(|item| {
            let status = effective_item_status(item, hit.circle_checked);
            let (status_label, color) = item_status_symbol_and_color(status);
            let item_name = if item.name.trim().is_empty() {
                "名前なし".to_string()
            } else {
                item.name.clone()
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(item_name),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(color))
                        .child(status_label),
                )
        }))
}

fn group_results(results: &[HistorySearchResult]) -> Vec<Vec<HistorySearchResult>> {
    let mut order: Vec<(String, String)> = Vec::new();
    let mut map: HashMap<(String, String), Vec<HistorySearchResult>> = HashMap::new();
    for hit in results {
        let key = (hit.circle_name.clone(), hit.penname.clone());
        if !map.contains_key(&key) {
            order.push(key.clone());
        }
        map.entry(key).or_default().push(hit.clone());
    }
    order
        .into_iter()
        .filter_map(|key| map.remove(&key))
        .collect()
}

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let results = app
        .state
        .history_result
        .as_ref()
        .map(|r| r.results.clone())
        .unwrap_or_default();
    let groups = group_results(&results);
    let group_count = groups.len();

    let summary_text = match (&app.state.history_result, &app.state.history_error) {
        (_, Some(err)) => format!("エラー: {err}"),
        (Some(resp), None) => format!(
            "一致 {} 件（{} サークル / 走査: イベント {} / サークル {} / 今後開催除外 {} / スキップ {}）{}",
            resp.total_matches,
            group_count,
            resp.scanned_events,
            resp.scanned_circles,
            resp.excluded_upcoming_events,
            resp.skipped_events,
            if resp.truncated { " ※上限到達" } else { "" }
        ),
        (None, None) => {
            "検索語を入力すると、events フォルダ内の履歴を横断します。（記号・空白を除いて2文字以上）"
                .into()
        }
    };

    let expanded_keys = app.state.expanded_history_keys.clone();
    let mut row_counter = 0usize;

    let group_cards: Vec<gpui::AnyElement> = groups
        .into_iter()
        .enumerate()
        .map(|(group_idx, hits)| {
            let best = hits.first().cloned();
            let (circle_title, penname, best_score) = best.map_or_else(
                || ("サークル名不明".to_string(), String::new(), 0.0),
                |b| {
                    let title = if b.circle_name.trim().is_empty() {
                        "サークル名不明".to_string()
                    } else {
                        b.circle_name
                    };
                    (title, b.penname, b.score)
                },
            );
            let (score_label, score_color) = score_label_and_color(best_score);
            let event_count = hits.len();

            let event_rows: Vec<gpui::AnyElement> = hits
                .into_iter()
                .map(|hit| {
                    let row_idx = row_counter;
                    row_counter += 1;

                    let expand_key = format!(
                        "{}\0{}\0{}\0{}",
                        hit.event_dir, hit.circle_name, hit.space, row_idx
                    );
                    let is_expanded = expanded_keys.contains(&expand_key);

                    let cut_path = (!hit.circle_cut_filename.is_empty())
                        .then(|| PathBuf::from(&hit.event_dir).join(&hit.circle_cut_filename))
                        .filter(|p| p.is_file());
                    let thumb = cut_path.as_ref().and_then(|p| app.request_image(p, 96, cx));

                    let dir_name = PathBuf::from(&hit.event_dir)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string();
                    let circle_name = hit.circle_name.clone();
                    let event_name = if hit.event_name.trim().is_empty() {
                        "イベント名不明".to_string()
                    } else {
                        hit.event_name.clone()
                    };
                    let event_date = if hit.event_date.trim().is_empty() {
                        "日付不明".to_string()
                    } else {
                        hit.event_date.clone()
                    };
                    let place = [hit.hall.trim(), hit.space.trim()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" / ");
                    let match_kind = match_kind_label(&hit.matched_by);
                    let matched_text = hit.matched_text.clone();
                    let matched_titles = hit.matched_titles.clone();

                    let dir_for_row = dir_name.clone();
                    let circle_for_row = circle_name.clone();
                    let expand_key_for_btn = expand_key.clone();

                    div()
                        .id(("hist-event-row", row_idx))
                        .border_t_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    // サムネイル（クリックで拡大ビューア連携を維持）
                                    div()
                                        .id(("hist-thumb", row_idx))
                                        .w(px(52.0))
                                        .h(px(52.0))
                                        .flex_none()
                                        .rounded_sm()
                                        .bg(rgb(BG_ELEVATED))
                                        .border_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(cx.listener({
                                            let title = circle_name.clone();
                                            let p = cut_path.clone();
                                            move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(path) = &p {
                                                    this.open_single_image_viewer(
                                                        title.clone(),
                                                        path.clone(),
                                                        cx,
                                                    );
                                                }
                                            }
                                        }))
                                        .child(if let Some(decoded) = thumb {
                                            img(decoded.render).size_full().into_any_element()
                                        } else {
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_MUTED))
                                                .child("無")
                                                .into_any_element()
                                        }),
                                )
                                .child(
                                    // イベント情報本体（クリックでイベントを開きサークル自動選択）
                                    div()
                                        .id(("hist-open-body", row_idx))
                                        .flex_1()
                                        .min_w_0()
                                        .cursor_pointer()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            open_history_circle(
                                                this,
                                                &dir_for_row,
                                                &circle_for_row,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .text_color(rgb(TEXT_PRIMARY))
                                                        .child(event_name),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_SECONDARY))
                                                        .child(event_date),
                                                )
                                                .when(!place.is_empty(), |el| {
                                                    el.child(badge(place, rgb(ACCENT)))
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_2()
                                                .child(badge(match_kind, rgb(TEXT_SECONDARY)))
                                                .when(!matched_text.is_empty(), |el| {
                                                    el.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(rgb(TEXT_PRIMARY))
                                                            .child(matched_text),
                                                    )
                                                }),
                                        )
                                        .child(render_purchase_summary(&hit))
                                        .when(!matched_titles.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1()
                                                    .children(matched_titles.into_iter().map(
                                                        |title| {
                                                            div()
                                                                .px_2()
                                                                .py(px(1.0))
                                                                .rounded_sm()
                                                                .bg(rgb(BG_ELEVATED))
                                                                .border_1()
                                                                .border_color(rgb(BORDER_SUBTLE))
                                                                .text_xs()
                                                                .text_color(rgb(TEXT_SECONDARY))
                                                                .child(title)
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                                .child(
                                    // 右側操作: インライン展開 ▶/▼ + イベントを開く
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            btn(
                                                ("hist-expand", row_idx),
                                                if is_expanded { "▼" } else { "▶" },
                                            )
                                            .px_2()
                                            .text_xs()
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    if !this
                                                        .state
                                                        .expanded_history_keys
                                                        .remove(&expand_key_for_btn)
                                                    {
                                                        this.state
                                                            .expanded_history_keys
                                                            .insert(expand_key_for_btn.clone());
                                                    }
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                        .child(
                                            btn(("hist-open", row_idx), "開く").text_xs().on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    open_history_circle(
                                                        this,
                                                        &dir_name,
                                                        &circle_name,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        ),
                                ),
                        )
                        .when(is_expanded, |el| el.child(render_item_rows(&hit)))
                        .into_any_element()
                })
                .collect();

            panel()
                .id(("hist-group", group_idx))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .bg(rgb(BG_ELEVATED))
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
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child(circle_title),
                                )
                                .when(!penname.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(TEXT_SECONDARY))
                                            .child(penname),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(badge(score_label, rgb(score_color)))
                                .child(badge(format!("{event_count}イベント"), rgb(ACCENT))),
                        ),
                )
                .children(event_rows)
                .into_any_element()
        })
        .collect();

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(BG_BASE))
        .child(
            div()
                .p_4()
                .bg(rgb(BG_SURFACE))
                .border_b_1()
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
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child("過去出展検索"),
                                )
                                .child(help_trigger(
                                    "help-history-search",
                                    HELP_HISTORY_SEARCH,
                                    cx,
                                )),
                        )
                        .child(badge("ローカル検索", rgb(ACCENT))),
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
                                .child("本タイトル / サークル名"),
                        )
                        .child(div().flex_1().min_w_0().child(app.history_search_input.clone()))
                        .child(btn_primary("btn-run-history-search", "検索").on_click(
                            cx.listener(|this, _, _, cx| {
                                let query = this.history_search_input.read(cx).text().to_string();
                                this.state.expanded_history_keys.clear();
                                this.state.run_history_search(&query);
                                cx.notify();
                            }),
                        ))
                        .child(btn("btn-clear-history", "クリア").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.history_search_input.update(cx, |i, cx| i.clear(cx));
                                this.state.history_result = None;
                                this.state.history_error = None;
                                this.state.expanded_history_keys.clear();
                                cx.notify();
                            },
                        ))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(if app.state.history_error.is_some() {
                            rgb(DANGER)
                        } else {
                            rgb(TEXT_SECONDARY)
                        })
                        .child(summary_text),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .bg(rgb(BG_BASE))
                .child(if group_cards.is_empty() {
                    div()
                        .p_6()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(if app.state.history_result.is_some() {
                                    "候補が見つかりませんでした"
                                } else {
                                    "検索語を入力して Enter または「検索」を押してください"
                                }),
                        )
                        .when(app.state.history_result.is_some(), |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("短い語にする、記号を外す、サークル名と本タイトルを入れ替える、などを試してください。"),
                            )
                        })
                        .into_any_element()
                } else {
                    div()
                        .id("history-results-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .children(group_cards)
                        .into_any_element()
                }),
        )
        .into_any_element()
}

fn open_history_circle(
    app: &mut EventAutoPinApp,
    dir_name: &str,
    circle_name: &str,
    cx: &mut Context<EventAutoPinApp>,
) {
    if dir_name.is_empty() {
        return;
    }
    if let Err(error) = app.state.select_event_by_dir(dir_name) {
        app.state.set_error(format!("イベント読込エラー: {error}"));
        cx.notify();
        return;
    }
    if let Some(ev) = &app.state.current_event
        && let Some(pos) = ev
            .document
            .circles()
            .iter()
            .position(|c| c.name() == circle_name)
    {
        app.state.selected_circle_index = Some(pos);
    }
    app.sync_event_meta_inputs(cx);
    app.sync_circle_inputs(cx);
    app.state.active_tab = ActiveTab::Circles;
    cx.notify();
}
