//! タブ 1: サークルリスト（`uniform_list` 仮想化）・購入管理・詳細編集・X URL 再処理。

use eap_core::purchase::PurchaseStatus;
use eap_core::row_theme::{PRIORITY_OPTIONS, Scheme, priority_option, row_theme, status_colors};
use gpui::{Context, IntoElement, Window, div, img, prelude::*, px, rgb, uniform_list};

use crate::app::EventAutoPinApp;
use crate::state::CircleFilter;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger,
    btn_primary, choice_chip, priority_color_rgb, row_gradient, status_color,
};

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    if app.state.current_event.is_none() {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(TEXT_SECONDARY))
            .child("左のサイドバーからイベントを選択するか、「+ 新規」で作成してください")
            .into_any_element();
    }

    let query = app.circle_search_input.read(cx).text().to_string();
    let filtered_indices = app.state.filtered_circle_indices(&query);
    let total_circles = app
        .state
        .current_event
        .as_ref()
        .map_or(0, |ev| ev.document.circles().len());
    let summary = app
        .state
        .current_event
        .as_ref()
        .map(|ev| ev.document.summary())
        .unwrap_or_default();
    let budget = app.state.budget_summary();

    // 仮想化リスト表示用の行キャッシュ
    let list_indices = filtered_indices.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            // フィルタ・集計ヘッダー
            div()
                .px_4()
                .py_2()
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
                        .child(div().flex_1().child(app.circle_search_input.clone()))
                        .child(btn_primary("btn-toggle-add-circle", "+ サークル追加").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.show_add_circle_form = !this.show_add_circle_form;
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .children(CircleFilter::ALL.into_iter().map(|filter| {
                                    let active = app.state.circle_filter == filter;
                                    div()
                                        .id(("cfilter", filter as usize))
                                        .px_2()
                                        .py(px(3.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
                                        .bg(if active {
                                            rgb(ACCENT)
                                        } else {
                                            rgb(BG_ELEVATED)
                                        })
                                        .text_color(if active {
                                            rgb(0xffffff)
                                        } else {
                                            rgb(TEXT_SECONDARY)
                                        })
                                        .hover(|s| s.bg(rgb(BG_HOVER)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.circle_filter = filter;
                                            cx.notify();
                                        }))
                                        .child(filter.label())
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!(
                                    "表示 {}/{} 件 | ピン {} | 買えた {} / 未 {} | 予算 ¥{} (残 ¥{})",
                                    filtered_indices.len(),
                                    total_circles,
                                    summary.pins,
                                    summary.circle_status.get(PurchaseStatus::Bought),
                                    summary.circle_status.get(PurchaseStatus::NotYet),
                                    budget.planned_yen,
                                    budget.remaining_yen
                                )),
                        ),
                )
                .when(app.show_add_circle_form, |el| {
                    el.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(BG_ELEVATED))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(app.add_circle_name.clone()))
                            .child(div().w(px(150.0)).child(app.add_circle_penname.clone()))
                            .child(div().w(px(110.0)).child(app.add_circle_space.clone()))
                            .child(btn_primary("btn-add-circle-submit", "追加").on_click(
                                cx.listener(|this, _, _, cx| {
                                    let name = this.add_circle_name.read(cx).text().to_string();
                                    let pen = this.add_circle_penname.read(cx).text().to_string();
                                    let sp = this.add_circle_space.read(cx).text().to_string();
                                    match this.state.add_circle(&name, &pen, &sp) {
                                        Ok(_) => {
                                            this.show_add_circle_form = false;
                                            this.add_circle_name.update(cx, |i, cx| i.clear(cx));
                                            this.add_circle_penname
                                                .update(cx, |i, cx| i.clear(cx));
                                            this.add_circle_space.update(cx, |i, cx| i.clear(cx));
                                            this.sync_circle_inputs(cx);
                                            this.state
                                                .set_info("サークルを追加しました（Ctrl+S で保存）");
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                }),
                            )),
                    )
                }),
        )
        .child(
            // メイン 2ペイン（左: uniform_list 仮想化サークル一覧 / 右: 選択サークル詳細・頒布物）
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(360.0))
                        .h_full()
                        .border_r_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .bg(rgb(BG_BASE))
                        .child(if list_indices.is_empty() {
                            div()
                                .p_6()
                                .text_sm()
                                .text_color(rgb(TEXT_MUTED))
                                .child("条件に一致するサークルがありません")
                                .into_any_element()
                        } else {
                            uniform_list(
                                "circles-virtual-list",
                                list_indices.len(),
                                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                    let mut rows = Vec::with_capacity(range.len());
                                    for row_pos in range {
                                        let Some(&circle_idx) = list_indices.get(row_pos) else {
                                            continue;
                                        };
                                        let Some(circle) = this
                                            .state
                                            .current_event
                                            .as_ref()
                                            .and_then(|ev| ev.document.circles().get(circle_idx))
                                        else {
                                            continue;
                                        };
                                        let selected =
                                            this.state.selected_circle_index == Some(circle_idx);
                                        let status = circle.status();
                                        let prio = circle.effective_priority();
                                        let absent = circle.is_absent();
                                        // 行の配色は優先度色のグラデーション。欠席は優先度に関係なく灰色。
                                        let theme = row_theme(
                                            eap_core::row_theme::priority_color(prio),
                                            Scheme::Dark,
                                            absent,
                                        );
                                        let priority_label = priority_option(prio)
                                            .map_or_else(|| format!("優先度{prio}"), |o| o.label.to_string());
                                        let status_style =
                                            status_colors(status.code(), Scheme::Dark);
                                        let pinned = circle.pin().is_some();
                                        let item_count = circle.item_count();
                                        let space = circle.space().to_string();
                                        let name = circle.name().to_string();
                                        let penname = circle.penname().to_string();
                                        let thumb = this
                                            .state
                                            .circle_cut_path(circle_idx)
                                            .and_then(|p| this.request_image(&p, 96, cx));

                                        rows.push(
                                            div()
                                                .id(("circle-row", circle_idx))
                                                .h(px(62.0))
                                                .w_full()
                                                .px_3()
                                                .py_1()
                                                .border_b_1()
                                                .border_color(rgb(if selected {
                                                    ACCENT
                                                } else {
                                                    BORDER_SUBTLE
                                                }))
                                                .bg(if selected {
                                                    row_gradient(theme.hover_start, theme.hover_end)
                                                } else {
                                                    row_gradient(theme.start, theme.end)
                                                })
                                                .hover(|s| {
                                                    s.bg(row_gradient(
                                                        theme.hover_start,
                                                        theme.hover_end,
                                                    ))
                                                })
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_circle_index(circle_idx, cx);
                                                }))
                                                .flex()
                                                .items_center()
                                                .gap_3()
                                                .child(
                                                    // 優先色の識別線（左端 4px）
                                                    div()
                                                        .w(px(4.0))
                                                        .h(px(42.0))
                                                        .flex_none()
                                                        .rounded_sm()
                                                        .bg(rgb(theme.accent)),
                                                )
                                                .child(
                                                    // サークルカットサムネイル（Rust デコード）
                                                    div()
                                                        .w(px(44.0))
                                                        .h(px(44.0))
                                                        .flex_none()
                                                        .rounded_sm()
                                                        .bg(rgb(BG_ELEVATED))
                                                        .border_1()
                                                        .border_color(rgb(BORDER_SUBTLE))
                                                        .overflow_hidden()
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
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
                                                    // 名前・スペース・ペンネーム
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
                                                                        .font_weight(
                                                                            gpui::FontWeight::BOLD,
                                                                        )
                                                                        .text_color(rgb(theme.ink))
                                                                        .child(if space.is_empty() {
                                                                            "未配置".to_string()
                                                                        } else {
                                                                            space
                                                                        }),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_sm()
                                                                        .font_weight(
                                                                            gpui::FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(rgb(
                                                                            theme.text,
                                                                        ))
                                                                        .overflow_hidden()
                                                                        .child(name),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(rgb(theme.ink))
                                                                        .child(priority_label),
                                                                )
                                                                .when(absent, |d| {
                                                                    d.child(badge("欠席", rgb(DANGER)))
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(rgb(theme.secondary))
                                                                .child(format!(
                                                                    "{} | 頒布物 {} 件 | {}",
                                                                    if penname.is_empty() {
                                                                        "-"
                                                                    } else {
                                                                        &penname
                                                                    },
                                                                    item_count,
                                                                    if pinned {
                                                                        "ピン済"
                                                                    } else {
                                                                        "ピン無"
                                                                    }
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    // ワンクリック購入状態切替バッジ
                                                    div()
                                                        .id(("circle-status-btn", circle_idx))
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.state
                                                                    .cycle_circle_status(circle_idx);
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(
                                                            // 購入状態は不透明な背景色・文字色。行全体の
                                                            // 不透明度は下げない。
                                                            div()
                                                                .px_2()
                                                                .py(px(2.0))
                                                                .rounded_sm()
                                                                .bg(rgb(status_style.background))
                                                                .text_color(rgb(status_style.foreground))
                                                                .text_xs()
                                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                .child(status.label()),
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
                .child(render_detail_panel(app, cx)),
        )
        .into_any_element()
}

fn render_detail_panel(
    app: &mut EventAutoPinApp,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let Some(circle_idx) = app.state.selected_circle_index else {
        return div()
            .w(px(460.0))
            .h_full()
            .p_4()
            .bg(rgb(BG_SURFACE))
            .text_sm()
            .text_color(rgb(TEXT_MUTED))
            .child("左の一覧からサークルを選択してください")
            .into_any_element();
    };
    let Some(circle) = app.state.selected_circle().cloned() else {
        return div().w(px(460.0)).into_any_element();
    };
    // サークルマスター（お気に入り・ジャンル）は、サークル名ごとに共通。
    app.state.ensure_circle_master();
    let favorite = app
        .state
        .circle_master_flags(circle.name(), circle.penname())
        .0;

    let status = circle.status();
    let absent = circle.is_absent();
    let prio = circle.effective_priority();
    let pin_label = match (circle.pin(), circle.map_number()) {
        (Some(p), Some(m)) => format!("Map #{m} ({:.3}, {:.3})", p.x, p.y),
        (Some(p), None) => format!("Map #1 ({:.3}, {:.3})", p.x, p.y),
        _ => "未配置".to_string(),
    };

    let images = app.state.circle_images(circle_idx);
    let preview_img = images
        .first()
        .and_then(|im| app.request_image(&im.path, 320, cx));

    let item_total = circle.item_count();
    let known_purchased = app.state.known_purchased_items(circle_idx);
    let selected_item = app
        .state
        .selected_item_index
        .filter(|index| *index < item_total);
    let items: Vec<(usize, String, Option<i64>, String, PurchaseStatus)> = circle
        .items()
        .map(|it| {
            let item_type = it
                .raw()
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            (
                it.index,
                it.name().to_string(),
                it.price(),
                item_type,
                circle.item_status(&it),
            )
        })
        .collect();

    div()
        .id("circle-detail-scroll")
        .w(px(480.0))
        .flex_none()
        .h_full()
        .overflow_y_scroll()
        .p_4()
        .bg(rgb(BG_SURFACE))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            // 画像プレビュー + ステータス操作
            div()
                .flex()
                .gap_3()
                .child(
                    div()
                        .id("detail-cut-preview")
                        .w(px(120.0))
                        .h(px(140.0))
                        .flex_none()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .overflow_hidden()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_circle_viewer(circle_idx, 0, cx);
                        }))
                        .child(if let Some(decoded) = preview_img {
                            img(decoded.render).size_full().into_any_element()
                        } else {
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child("画像なし")
                                .into_any_element()
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .children(PurchaseStatus::ALL.into_iter().map(|st| {
                                    let active = st == status;
                                    div()
                                        .id(("set-c-status", st.code() as usize))
                                        .px_2()
                                        .py(px(3.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
                                        .bg(if active {
                                            status_color(st)
                                        } else {
                                            rgb(BG_ELEVATED)
                                        })
                                        .text_color(if active {
                                            rgb(0xffffff)
                                        } else {
                                            rgb(TEXT_SECONDARY)
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.set_circle_status(circle_idx, st);
                                            cx.notify();
                                        }))
                                        .child(st.label())
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    btn(
                                        "btn-toggle-absent",
                                        if absent { "欠席解除" } else { "欠席にする" },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.toggle_circle_absent(circle_idx);
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    btn(
                                        "btn-open-gallery",
                                        format!("画像 ({}枚)", images.len()),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_circle_viewer(circle_idx, 0, cx);
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_MUTED)).child("優先:"))
                                .children(PRIORITY_OPTIONS.iter().map(|option| {
                                    let (value, label) = (option.value, option.label);
                                    div()
                                        .id(("prio-btn", value as usize))
                                        .px_2()
                                        .h(px(20.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .bg(priority_color_rgb(value))
                                        .border_1()
                                        .border_color(if prio == value {
                                            rgb(0xffffff)
                                        } else {
                                            rgb(BG_SURFACE)
                                        })
                                        .text_color(rgb(0xffffff))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.set_circle_priority(circle_idx, value);
                                            cx.notify();
                                        }))
                                        .child(label)
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!("ピン: {pin_label}"))
                                .child(btn("btn-reg-default-cut", "標準カット登録").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        match this.state.register_selected_default_cut() {
                                            Ok(true) => this
                                                .state
                                                .set_info("標準サークルカットに登録しました"),
                                            Ok(false) => this
                                                .state
                                                .set_info("既に同じカットが登録済みです"),
                                            Err(e) => {
                                                this.state.set_error(format!("登録失敗: {e}"))
                                            }
                                        }
                                        cx.notify();
                                    }),
                                )),
                        ),
                ),
        )
        .child(
            // サークル基本情報編集フォーム
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .border_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_SECONDARY))
                        .child("サークル情報"),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1().child(app.circle_name_input.clone()))
                        .child(div().w(px(160.0)).child(app.circle_penname_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().w(px(140.0)).child(app.circle_space_input.clone()))
                        .child(div().flex_1().child(app.circle_hall_input.clone())),
                )
                .child(app.circle_twitter_input.clone())
                .child(app.circle_website_input.clone())
                .child(app.circle_memo_input.clone())
                .child(
                    // サークルマスター（circle_master.json）のお気に入りとジャンル。イベントを超えて共通で、
                    // 押した時点で保存する（event.json の保存とは別）。
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            choice_chip(
                                "btn-toggle-favorite",
                                if favorite { "★ お気に入り" } else { "☆ お気に入り" },
                                favorite,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_favorite(circle_idx, cx);
                            })),
                        )
                        .child(div().flex_1().child(app.circle_genre_input.clone()))
                        .child(btn("btn-save-genre", "ジャンル保存").on_click(cx.listener(
                            |this, _, _, cx| this.save_genre_from_input(cx),
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(btn_primary("btn-apply-circle", "変更を反映").on_click(
                            cx.listener(move |this, _, _, cx| {
                                let name = this.circle_name_input.read(cx).text().to_string();
                                let pen = this.circle_penname_input.read(cx).text().to_string();
                                let space = this.circle_space_input.read(cx).text().to_string();
                                let hall = this.circle_hall_input.read(cx).text().to_string();
                                let tw = this.circle_twitter_input.read(cx).text().to_string();
                                let web = this.circle_website_input.read(cx).text().to_string();
                                let memo = this.circle_memo_input.read(cx).text().to_string();
                                match this.state.update_circle_fields(
                                    circle_idx, &name, &pen, &space, &hall, &tw, &web, &memo,
                                ) {
                                    Ok(()) => this
                                        .state
                                        .set_info("サークル情報を反映しました（Ctrl+S で保存）"),
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            }),
                        ))
                        .child(if app.state.confirm_delete_circle {
                            div()
                                .flex()
                                .gap_1()
                                .child(btn_danger("btn-confirm-del-c", "本当に削除").on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        match this.state.delete_circle(circle_idx) {
                                            Ok(name) => {
                                                this.sync_circle_inputs(cx);
                                                this.state
                                                    .set_info(format!("サークルを削除: {name}"));
                                            }
                                            Err(e) => this.state.set_error(format!("{e}")),
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(btn("btn-cancel-del-c", "取消").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.confirm_delete_circle = false;
                                        cx.notify();
                                    },
                                )))
                        } else {
                            div().child(btn_danger("btn-del-c", "削除").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.state.confirm_delete_circle = true;
                                    cx.notify();
                                },
                            )))
                        }),
                ),
        )
        .child(
            // 頒布物・購入管理
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .border_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(format!("頒布物・購入管理 ({} 件)", items.len())),
                )
                .children(items.into_iter().map(|(item_idx, name, price, itype, st)| {
                    let item_count = item_total;
                    let known = known_purchased.contains(&item_idx);
                    let is_selected = selected_item == Some(item_idx);
                    div()
                        .id(("item-row", item_idx))
                        .p_2()
                        .rounded_sm()
                        .bg(rgb(if is_selected { BG_SELECTED } else { BG_SURFACE }))
                        .border_1()
                        .border_color(rgb(if is_selected { ACCENT } else { BORDER_SUBTLE }))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            // 行を押すと編集対象にする。
                            div()
                                .id(("item-select", item_idx))
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.selected_item_index = Some(item_idx);
                                    this.sync_item_inputs(cx);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child(name),
                                        )
                                        .when(known, |d| {
                                            d.child(badge("他のイベントで購入済み", rgb(SUCCESS)))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(format!(
                                            "{}{}",
                                            price.map_or("価格未定".to_string(), |p| format!("¥{p}")),
                                            if itype.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" / {itype}")
                                            }
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    // 並び替え（1 つ上へ）
                                    btn(("item-up-btn", item_idx), "▲")
                                        .px_2()
                                        .when(item_idx == 0, |d| d.opacity(0.4))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Err(e) =
                                                this.state.move_item(circle_idx, item_idx, true)
                                            {
                                                this.state.set_error(format!("{e}"));
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    // 並び替え（1 つ下へ）
                                    btn(("item-down-btn", item_idx), "▼")
                                        .px_2()
                                        .when(item_idx + 1 >= item_count, |d| d.opacity(0.4))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Err(e) =
                                                this.state.move_item(circle_idx, item_idx, false)
                                            {
                                                this.state.set_error(format!("{e}"));
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    // Foam の感想ノートへ、この頒布物の見出しを足して開く。
                                    btn(("item-review-btn", item_idx), "感想")
                                        .px_2()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_item_review(circle_idx, item_idx, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id(("item-status-btn", item_idx))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Err(e) =
                                                this.state.cycle_item_status(circle_idx, item_idx)
                                            {
                                                this.state.set_error(format!("{e}"));
                                            }
                                            cx.notify();
                                        }))
                                        .child(badge(st.label(), status_color(st))),
                                )
                                .child(
                                    div()
                                        .id(("item-del-btn", item_idx))
                                        .px_1()
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(DANGER))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Err(e) =
                                                this.state.delete_item(circle_idx, item_idx)
                                            {
                                                this.state.set_error(format!("{e}"));
                                            }
                                            this.sync_item_inputs(cx);
                                            cx.notify();
                                        }))
                                        .child("✕"),
                                ),
                        )
                }))
                .when_some(selected_item, |el, item_idx| {
                    el.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(BG_BASE))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(ACCENT))
                                    .child(format!("選択中の頒布物を編集（{} 番目）", item_idx + 1)),
                            )
                            .child(app.item_edit_name.clone())
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .child(div().w(px(150.0)).child(app.item_edit_price.clone()))
                                    .child(div().flex_1().child(app.item_edit_type.clone())),
                            )
                            .child(app.item_edit_description.clone())
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(btn_primary("btn-apply-item", "頒布物の変更を反映").on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.apply_item_edit(cx);
                                        }),
                                    ))
                                    .child(btn("btn-close-item-edit", "編集を閉じる").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.state.selected_item_index = None;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(div().flex_1().child(app.new_item_name.clone()))
                        .child(div().w(px(80.0)).child(app.new_item_price.clone()))
                        .child(div().w(px(90.0)).child(app.new_item_type.clone()))
                        .child(btn_primary("btn-add-item", "+追加").on_click(cx.listener(
                            move |this, _, _, cx| {
                                let name = this.new_item_name.read(cx).text().to_string();
                                let price = this.new_item_price.read(cx).text().to_string();
                                let itype = this.new_item_type.read(cx).text().to_string();
                                match this.state.add_item(circle_idx, &name, &price, &itype) {
                                    Ok(()) => {
                                        this.new_item_name.update(cx, |i, cx| i.clear(cx));
                                        this.new_item_price.update(cx, |i, cx| i.clear(cx));
                                        this.new_item_type.update(cx, |i, cx| i.clear(cx));
                                    }
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            },
                        ))),
                ),
        )
        .child(
            // X URL 再処理クイック投入
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .border_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(WARNING))
                        .child("X URL 再処理（永続キューへ投入）"),
                )
                .child(app.reprocess_url_input.clone())
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(btn_primary("btn-enqueue-x-reprocess", "URL 再処理を予約").on_click(
                            cx.listener(|this, _, _, cx| {
                                let url = this.reprocess_url_input.read(cx).text().to_string();
                                match this.state.enqueue_reprocess_x_url(&url) {
                                    Ok(id) => this.state.set_info(format!(
                                        "X URL 再処理ジョブ #{id} をキューへ登録しました（収集・解析キュータブで実行可能）"
                                    )),
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            }),
                        ))
                        .child(btn("btn-jump-queue", "キュー画面を開く").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.state.active_tab = crate::state::ActiveTab::Queue;
                                this.state.refresh_queue();
                                cx.notify();
                            }),
                        )),
                ),
        )
        .into_any_element()
}
