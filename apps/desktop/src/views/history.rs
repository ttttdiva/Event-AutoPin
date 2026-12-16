//! タブ 3: 過去出展検索（`EventStore::search_history` + `uniform_list` 仮想化表示）。

use std::path::PathBuf;

use eap_core::purchase::PurchaseStatus;
use gpui::{Context, IntoElement, Window, div, img, prelude::*, px, rgb, uniform_list};

use crate::app::EventAutoPinApp;
use crate::state::ActiveTab;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SURFACE, BORDER_SUBTLE, DANGER, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, badge, btn, btn_primary, status_color,
};

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let summary_text = match (&app.state.history_result, &app.state.history_error) {
        (_, Some(err)) => format!("エラー: {err}"),
        (Some(resp), None) => format!(
            "一致 {} 件（走査: イベント {} / サークル {} / 今後開催除外 {} / スキップ {}）{}",
            resp.total_matches,
            resp.scanned_events,
            resp.scanned_circles,
            resp.excluded_upcoming_events,
            resp.skipped_events,
            if resp.truncated {
                " ※上限到達"
            } else {
                ""
            }
        ),
        (None, None) => {
            "過去の開催イベントからサークル名・ペンネーム・頒布物名を表記ゆれ込みで検索します"
                .into()
        }
    };

    let results = app
        .state
        .history_result
        .as_ref()
        .map(|r| r.results.clone())
        .unwrap_or_default();

    div()
        .size_full()
        .flex()
        .flex_col()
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
                        .gap_2()
                        .child(div().flex_1().child(app.history_search_input.clone()))
                        .child(btn_primary("btn-run-history-search", "検索").on_click(
                            cx.listener(|this, _, _, cx| {
                                let query = this.history_search_input.read(cx).text().to_string();
                                this.state.run_history_search(&query);
                                cx.notify();
                            }),
                        ))
                        .child(btn("btn-clear-history", "クリア").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.history_search_input.update(cx, |i, cx| i.clear(cx));
                                this.state.history_result = None;
                                this.state.history_error = None;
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
                .child(if results.is_empty() {
                    div()
                        .p_6()
                        .text_sm()
                        .text_color(rgb(TEXT_MUTED))
                        .child(if app.state.history_result.is_some() {
                            "一致する過去出展記録はありません"
                        } else {
                            "検索語を入力して Enter または「検索」を押してください"
                        })
                        .into_any_element()
                } else {
                    uniform_list(
                        "history-results-list",
                        results.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                            let mut rows = Vec::with_capacity(range.len());
                            for row_idx in range {
                                let Some(hit) = results.get(row_idx) else {
                                    continue;
                                };
                                let cut_path = (!hit.circle_cut_filename.is_empty())
                                    .then(|| PathBuf::from(&hit.event_dir).join(&hit.circle_cut_filename))
                                    .filter(|p| p.is_file());
                                let thumb = cut_path
                                    .as_ref()
                                    .and_then(|p| this.request_image(p, 96, cx));
                                let status = hit
                                    .circle_checked
                                    .map(PurchaseStatus::from_code)
                                    .unwrap_or(PurchaseStatus::NotYet);
                                let dir_name = PathBuf::from(&hit.event_dir)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("")
                                    .to_string();
                                let items_preview: String = hit
                                    .items
                                    .iter()
                                    .take(3)
                                    .map(|it| it.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" / ");
                                let circle_name = hit.circle_name.clone();
                                let event_title = format!("{} ({})", hit.event_name, hit.event_date);

                                rows.push(
                                    div()
                                        .id(("hist-row", row_idx))
                                        .h(px(76.0))
                                        .w_full()
                                        .px_4()
                                        .py_2()
                                        .border_b_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .hover(|s| s.bg(rgb(BG_HOVER)))
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .child(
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
                                                    img(decoded.render)
                                                        .size_full()
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .child("無")
                                                        .into_any_element()
                                                }),
                                        )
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
                                                                .text_sm()
                                                                .font_weight(
                                                                    gpui::FontWeight::SEMIBOLD,
                                                                )
                                                                .text_color(rgb(TEXT_PRIMARY))
                                                                .child(hit.circle_name.clone()),
                                                        )
                                                        .child(badge(
                                                            format!("{} {}", hit.hall, hit.space)
                                                                .trim()
                                                                .to_string(),
                                                            rgb(ACCENT),
                                                        ))
                                                        .child(badge(
                                                            status.label(),
                                                            status_color(status),
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_SECONDARY))
                                                        .child(format!(
                                                            "{event_title} | 作家: {} | 一致: {} ({:.0}pt)",
                                                            hit.penname, hit.matched_by, hit.score
                                                        )),
                                                )
                                                .when(!items_preview.is_empty(), |el| {
                                                    el.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(rgb(TEXT_MUTED))
                                                            .overflow_hidden()
                                                            .child(format!("頒布物: {items_preview}")),
                                                    )
                                                }),
                                        )
                                        .child(
                                            btn(("hist-open", row_idx), "イベントを開く").on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    if dir_name.is_empty() {
                                                        return;
                                                    }
                                                    if let Err(error) = this.state.select_event_by_dir(&dir_name) {
                                                        this.state.set_error(format!("イベント読込エラー: {error}"));
                                                        cx.notify();
                                                        return;
                                                    }
                                                    if let Some(ev) = &this.state.current_event
                                                        && let Some(pos) = ev
                                                            .document
                                                            .circles()
                                                            .iter()
                                                            .position(|c| {
                                                                c.name() == circle_name
                                                            })
                                                    {
                                                        this.state.selected_circle_index = Some(pos);
                                                    }
                                                    this.sync_event_meta_inputs(cx);
                                                    this.sync_circle_inputs(cx);
                                                    this.state.active_tab = ActiveTab::Circles;
                                                    cx.notify();
                                                }),
                                            ),
                                        ),
                                );
                            }
                            rows
                        }),
                    )
                    .h_full()
                    .into_any_element()
                }),
        )
        .into_any_element()
}
