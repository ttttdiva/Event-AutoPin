//! タブ 2: サークルリスト編集（`uniform_list` 仮想化・優先度カラー行・直接編集＋自動保存・頒布物展開パネル）。

use std::path::PathBuf;

use eap_core::purchase::PurchaseStatus;
use eap_core::row_theme::{PRIORITY_OPTIONS, Scheme, priority_option, row_theme, status_colors};
use gpui::{
    ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, Window, div, img, prelude::*,
    px, rgb, uniform_list,
};
use serde_json::Value;

use crate::app::EventAutoPinApp;
use crate::state::{
    ActiveTab, CatalogFilter, CircleFilter, ContextMenuAction, ContextMenuItem, MapMode,
};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, SKIPPED, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn,
    btn_danger, btn_primary, choice_chip, priority_color_rgb, row_gradient, status_color,
};

const CIRCLE_GENRES: [&str; 8] = [
    "",
    "漫画",
    "イラスト",
    "音楽",
    "小説",
    "雑誌",
    "グッズ",
    "その他",
];

const ITEM_CATEGORIES: [&str; 8] = [
    "新刊(漫画)",
    "新刊(イラスト)",
    "小説",
    "合同誌",
    "雑誌",
    "音楽",
    "グッズ",
    "その他",
];

const CIRCLES_HELP_TEXT: &str = "↑/↓: サークル移動 / Enter: 詳細・頒布物パネルを開閉 / 優先度クリック→1〜4: 即時変更 / 行を右クリック: 挿入・欠席・要再確認・マップ配置・削除 / 入力内容は自動で保存されます（Ctrl+S で即時保存）。";

#[derive(Default)]
struct DetailedBudget {
    list_total: i64,
    planned: i64,
    bought: i64,
    couldnt_buy: i64,
    skipped: i64,
    remaining: i64,
    /// (priority value, label, color, planned_yen, item_count)
    by_priority: [(i64, &'static str, u32, i64, usize); 4],
}

fn compute_detailed_budget(app: &EventAutoPinApp) -> DetailedBudget {
    let mut b = DetailedBudget {
        by_priority: [
            (15, "最優先", eap_core::row_theme::priority_color(15), 0, 0),
            (10, "高", eap_core::row_theme::priority_color(10), 0, 0),
            (11, "中", eap_core::row_theme::priority_color(11), 0, 0),
            (5, "低", eap_core::row_theme::priority_color(5), 0, 0),
        ],
        ..Default::default()
    };
    let Some(loaded) = &app.state.current_event else {
        return b;
    };
    for circle in loaded.document.circles() {
        let prio = circle.effective_priority();
        let prio_slot = match prio {
            15 => 0,
            10 => 1,
            11 => 2,
            _ => 3,
        };
        for item in circle.items() {
            let price = item.price().unwrap_or(0).max(0);
            b.list_total += price;
            match circle.item_status(&item) {
                PurchaseStatus::NotYet => {
                    b.planned += price;
                    b.remaining += price;
                    b.by_priority[prio_slot].3 += price;
                    b.by_priority[prio_slot].4 += 1;
                }
                PurchaseStatus::Bought => {
                    b.planned += price;
                    b.bought += price;
                    b.by_priority[prio_slot].3 += price;
                    b.by_priority[prio_slot].4 += 1;
                }
                PurchaseStatus::CouldntBuy => {
                    b.couldnt_buy += price;
                }
                PurchaseStatus::Skipped => {
                    b.skipped += price;
                }
            }
        }
    }
    b
}

/// サークルの最初のおしながき画像（`item_images` または頒布物の `image`）のパスを返す。
fn first_catalog_image_path(app: &EventAutoPinApp, circle_idx: usize) -> Option<(PathBuf, usize)> {
    let loaded = app.state.current_event.as_ref()?;
    let circle = loaded.document.circles().get(circle_idx)?;
    let has_cut = app.state.circle_cut_path(circle_idx).is_some();
    let mut count = 0usize;
    let mut first_path: Option<PathBuf> = None;

    if let Some(arr) = circle.array("item_images") {
        for val in arr {
            let rel = match val {
                Value::String(s) => s.as_str(),
                Value::Object(obj) => obj.get("path").and_then(Value::as_str).unwrap_or(""),
                _ => "",
            };
            if !rel.is_empty() {
                let p = loaded.entry.dir.join(rel);
                if p.is_file() {
                    if first_path.is_none() {
                        first_path = Some(p);
                    }
                    count += 1;
                }
            }
        }
    }
    if first_path.is_none() {
        for item in circle.items() {
            if let Some(rel) = item.raw().get("image").and_then(Value::as_str)
                && !rel.is_empty()
            {
                let p = loaded.entry.dir.join(rel);
                if p.is_file() {
                    first_path = Some(p);
                    count += 1;
                    break;
                }
            }
        }
    }
    let _ = has_cut;
    first_path.map(|p| (p, count))
}

fn format_yen(yen: i64) -> String {
    let neg = yen < 0;
    let s = yen.unsigned_abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 2);
    if neg {
        out.push('-');
    }
    out.push('¥');
    let len = s.len();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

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

    app.state.ensure_circle_master();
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
    let detailed_budget = compute_detailed_budget(app);

    // 現在のイベントに存在するジャンル一覧 + プリセット
    let mut genres: Vec<String> = CIRCLE_GENRES
        .iter()
        .filter(|g| !g.is_empty())
        .map(|g| (*g).to_string())
        .collect();
    if let Some(loaded) = &app.state.current_event {
        for c in loaded.document.circles() {
            let g = app
                .state
                .circle_master_flags(c.name(), c.penname())
                .1
                .trim()
                .to_string();
            if !g.is_empty() && !genres.contains(&g) {
                genres.push(g);
            }
        }
    }

    let (row_h, thumb_px) = match app.state.thumb_scale {
        0 => (54.0_f32, 36.0_f32),
        2 => (82.0_f32, 62.0_f32),
        _ => (66.0_f32, 46.0_f32),
    };

    let list_indices = filtered_indices.clone();
    let expanded_idx = app
        .state
        .expanded_circle_index
        .filter(|&i| i < total_circles);
    let exclude_skipped_active = app.state.check_filters == [true, true, true, false];
    let has_active_filter = !query.trim().is_empty()
        || app.state.circle_filter != CircleFilter::All
        || app.state.genre_filter.is_some()
        || app.state.catalog_filter != CatalogFilter::All
        || !app.state.priority_filters.iter().all(|&b| b)
        || !app.state.check_filters.iter().all(|&b| b);

    // 優先度フィルタの表示順（最優先 → 高 → 中 → 低）と AppState::priority_filters の添字対応
    let prio_filter_items: [(usize, i64, &'static str); 4] = [
        (3, 15, "最優先"),
        (2, 10, "高"),
        (1, 11, "中"),
        (0, 5, "低"),
    ];
    let check_filter_items: [(usize, PurchaseStatus); 4] = [
        (0, PurchaseStatus::NotYet),
        (1, PurchaseStatus::Bought),
        (2, PurchaseStatus::CouldntBuy),
        (3, PurchaseStatus::Skipped),
    ];

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(BG_BASE))
        .child(
            // 上部コントロール領域（イベントメモ・フィルタバー・予算パネル・新規追加フォーム）
            div()
                .flex_none()
                .px_3()
                .py_2()
                .bg(rgb(BG_SURFACE))
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    // 1行目: 検索・イベントメモ開閉・予算開閉・サイズ・お気に入り順・+追加・?ヘルプ
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.0))
                                .child(app.circle_search_input.clone()),
                        )
                        .child(
                            choice_chip(
                                "btn-toggle-event-memo",
                                if app.state.event_memo_expanded {
                                    "▼ イベントメモ"
                                } else {
                                    "▶ イベントメモ"
                                },
                                app.state.event_memo_expanded,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.event_memo_expanded = !this.state.event_memo_expanded;
                                cx.notify();
                            })),
                        )
                        .child(
                            choice_chip(
                                "btn-toggle-budget-panel",
                                format!(
                                    "{} 予算 {} (残 {})",
                                    if app.state.budget_panel_expanded {
                                        "▼"
                                    } else {
                                        "▶"
                                    },
                                    format_yen(detailed_budget.planned),
                                    format_yen(detailed_budget.remaining)
                                ),
                                app.state.budget_panel_expanded,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.budget_panel_expanded =
                                    !this.state.budget_panel_expanded;
                                cx.notify();
                            })),
                        )
                        .child(
                            choice_chip(
                                "btn-fav-sort",
                                if app.state.favorite_sort {
                                    "★ お気に入り順"
                                } else {
                                    "☆ お気に入り順"
                                },
                                app.state.favorite_sort,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.favorite_sort = !this.state.favorite_sort;
                                cx.notify();
                            })),
                        )
                        .child(
                            btn(
                                "btn-thumb-scale",
                                match app.state.thumb_scale {
                                    0 => "画像: 小",
                                    2 => "画像: 大",
                                    _ => "画像: 中",
                                },
                            )
                            .px_2()
                            .py(px(2.0))
                            .text_xs()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.thumb_scale = (this.state.thumb_scale + 1) % 3;
                                cx.notify();
                            })),
                        )
                        .child(
                            btn_primary("btn-toggle-add-circle", "+ サークル追加")
                                .px_2()
                                .py(px(3.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_add_circle_form = !this.show_add_circle_form;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("circles-help-trigger")
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded_full()
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(rgb(BORDER_STRONG))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(BG_HOVER)).text_color(rgb(TEXT_PRIMARY)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_help_popover(CIRCLES_HELP_TEXT, cx);
                                }))
                                .child("?"),
                        ),
                )
                .when(app.state.event_memo_expanded, |el| {
                    el.child(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(BG_ELEVATED))
                            .border_1()
                            .border_color(rgb(BORDER_SUBTLE))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child("イベントメモ"),
                            )
                            .child(div().flex_1().child(app.edit_event_memo.clone())),
                    )
                })
                .when(app.state.budget_panel_expanded, |el| {
                    el.child(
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
                                    .gap_4()
                                    .text_xs()
                                    .child(budget_stat(
                                        "リスト総額",
                                        format_yen(detailed_budget.list_total),
                                        TEXT_PRIMARY,
                                    ))
                                    .child(budget_stat(
                                        "予定",
                                        format_yen(detailed_budget.planned),
                                        ACCENT,
                                    ))
                                    .child(budget_stat(
                                        "購入済み",
                                        format_yen(detailed_budget.bought),
                                        SUCCESS,
                                    ))
                                    .child(budget_stat(
                                        "買えなかった",
                                        format_yen(detailed_budget.couldnt_buy),
                                        DANGER,
                                    ))
                                    .child(budget_stat(
                                        "見送り",
                                        format_yen(detailed_budget.skipped),
                                        SKIPPED,
                                    ))
                                    .child(budget_stat(
                                        "残り",
                                        format_yen(detailed_budget.remaining),
                                        WARNING,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_3()
                                    .text_xs()
                                    .children(detailed_budget.by_priority.into_iter().map(
                                        |(_, label, color, yen, cnt)| {
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .w(px(8.0))
                                                        .h(px(8.0))
                                                        .rounded_full()
                                                        .bg(rgb(color)),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(rgb(TEXT_SECONDARY))
                                                        .child(format!(
                                                            "{label}: {} ({cnt}件)",
                                                            format_yen(yen)
                                                        )),
                                                )
                                        },
                                    )),
                            ),
                    )
                })
                .child(
                    // 2行目: 優先度色フィルタ・状態フィルタ・カタログ/属性フィルタ・件数表示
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
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child("優先:"),
                                )
                                .children(prio_filter_items.into_iter().map(
                                    |(slot, prio_val, label)| {
                                        let active = app.state.priority_filters[slot];
                                        let pcolor = priority_color_rgb(prio_val);
                                        div()
                                            .id(("prio-filter", slot))
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .border_1()
                                            .border_color(if active {
                                                pcolor
                                            } else {
                                                rgb(BORDER_SUBTLE)
                                            })
                                            .bg(if active {
                                                pcolor.opacity(0.18)
                                            } else {
                                                rgb(BG_ELEVATED)
                                            })
                                            .opacity(if active { 1.0 } else { 0.45 })
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .text_xs()
                                            .text_color(rgb(TEXT_PRIMARY))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.state.priority_filters[slot] =
                                                    !this.state.priority_filters[slot];
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .w(px(7.0))
                                                    .h(px(7.0))
                                                    .rounded_full()
                                                    .bg(pcolor),
                                            )
                                            .child(label)
                                    },
                                ))
                                .child(
                                    div()
                                        .ml_2()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child("状態:"),
                                )
                                .child(
                                    choice_chip(
                                        "btn-check-except-skipped",
                                        "見送り以外",
                                        exclude_skipped_active,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.state.set_check_filters_except_skipped();
                                            cx.notify();
                                        },
                                    )),
                                )
                                .children(check_filter_items.into_iter().map(|(slot, st)| {
                                    let active = app.state.check_filters[slot];
                                    let scolor = status_color(st);
                                    div()
                                        .id(("check-filter", slot))
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(if active {
                                            scolor
                                        } else {
                                            rgb(BORDER_SUBTLE)
                                        })
                                        .bg(if active {
                                            scolor.opacity(0.18)
                                        } else {
                                            rgb(BG_ELEVATED)
                                        })
                                        .opacity(if active { 1.0 } else { 0.45 })
                                        .text_xs()
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.check_filters[slot] =
                                                !this.state.check_filters[slot];
                                            cx.notify();
                                        }))
                                        .child(st.label())
                                }))
                                .child(
                                    div()
                                        .ml_2()
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child("絞込:"),
                                )
                                .children(CatalogFilter::ALL.into_iter().map(|cf| {
                                    let active = app.state.catalog_filter == cf;
                                    choice_chip(("cat-filter", cf as usize), cf.label(), active)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.catalog_filter = cf;
                                            cx.notify();
                                        }))
                                }))
                                .child(
                                    choice_chip(
                                        "cfilter-unpinned",
                                        "ピン未配置",
                                        app.state.circle_filter == CircleFilter::Unpinned,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.circle_filter =
                                            if this.state.circle_filter == CircleFilter::Unpinned {
                                                CircleFilter::All
                                            } else {
                                                CircleFilter::Unpinned
                                            };
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    choice_chip(
                                        "cfilter-absent",
                                        "欠席のみ",
                                        app.state.circle_filter == CircleFilter::Absent,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.circle_filter =
                                            if this.state.circle_filter == CircleFilter::Absent {
                                                CircleFilter::All
                                            } else {
                                                CircleFilter::Absent
                                            };
                                        cx.notify();
                                    })),
                                )
                                .when(has_active_filter, |d| {
                                    d.child(
                                        btn("btn-reset-circle-filters", "条件クリア")
                                            .px_2()
                                            .py(px(1.0))
                                            .text_xs()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.state.circle_filter = CircleFilter::All;
                                                this.state.genre_filter = None;
                                                this.state.catalog_filter = CatalogFilter::All;
                                                this.state.priority_filters = [true; 4];
                                                this.state.check_filters = [true; 4];
                                                this.circle_search_input
                                                    .update(cx, |i, cx| i.clear(cx));
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!(
                                    "表示 {}/{} 件 | ピン {} | 買えた {} / 未 {}",
                                    filtered_indices.len(),
                                    total_circles,
                                    summary.pins,
                                    summary.circle_status.get(PurchaseStatus::Bought),
                                    summary.circle_status.get(PurchaseStatus::NotYet),
                                )),
                        ),
                )
                .child(
                    // 3行目: ジャンルフィルタチップ（横スクロールなしで折り返し）
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_MUTED))
                                .child("ジャンル:"),
                        )
                        .child(
                            choice_chip(
                                "genre-filter-all",
                                "すべて",
                                app.state.genre_filter.is_none(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.genre_filter = None;
                                cx.notify();
                            })),
                        )
                        .children(genres.into_iter().enumerate().map(|(gi, g)| {
                            let active = app.state.genre_filter.as_deref() == Some(g.as_str());
                            let g_for_click = g.clone();
                            choice_chip(("genre-filter", gi), g, active).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.state.genre_filter.as_deref()
                                        == Some(g_for_click.as_str())
                                    {
                                        this.state.genre_filter = None;
                                    } else {
                                        this.state.genre_filter = Some(g_for_click.clone());
                                    }
                                    cx.notify();
                                },
                            ))
                        })),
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
                                        Ok(idx) => {
                                            this.show_add_circle_form = false;
                                            this.add_circle_name.update(cx, |i, cx| i.clear(cx));
                                            this.add_circle_penname
                                                .update(cx, |i, cx| i.clear(cx));
                                            this.add_circle_space.update(cx, |i, cx| i.clear(cx));
                                            this.state.expanded_circle_index = Some(idx);
                                            this.sync_circle_inputs(cx);
                                            this.schedule_autosave(cx);
                                            this.state.set_info("サークルを追加しました");
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(btn("btn-add-circle-cancel", "閉じる").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.show_add_circle_form = false;
                                    cx.notify();
                                },
                            ))),
                    )
                }),
        )
        .child(
            // テーブル列ヘッダー（全幅・横スクロールなし）
            div()
                .flex_none()
                .w_full()
                .px_3()
                .py(px(5.0))
                .bg(rgb(BG_ELEVATED))
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT_SECONDARY))
                .child(div().w(px(4.0)).flex_none())
                .child(div().w(px(76.0)).flex_none().child("スペース"))
                .child(div().w(px(thumb_px)).flex_none().child("カット"))
                .child(div().w(px(thumb_px)).flex_none().child("お品書"))
                .child(div().flex_1().min_w_0().child("サークル名 / ペンネーム・メモ"))
                .child(div().w(px(72.0)).flex_none().child("ジャンル"))
                .child(div().w(px(78.0)).flex_none().child("優先度"))
                .child(div().w(px(86.0)).flex_none().child("チェック"))
                .child(
                    div()
                        .id("th-fav-sort")
                        .w(px(28.0))
                        .flex_none()
                        .cursor_pointer()
                        .text_color(if app.state.favorite_sort {
                            rgb(WARNING)
                        } else {
                            rgb(TEXT_SECONDARY)
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.favorite_sort = !this.state.favorite_sort;
                            cx.notify();
                        }))
                        .child(if app.state.favorite_sort { "★" } else { "☆" }),
                )
                .child(div().w(px(28.0)).flex_none().child("詳細")),
        )
        .child(
            // 仮想化サークルテーブル（全幅）
            div()
                .flex_1()
                .min_h(px(140.0))
                .w_full()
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
                                let is_expanded =
                                    this.state.expanded_circle_index == Some(circle_idx);
                                let status = circle.status();
                                let prio = circle.effective_priority();
                                let absent = circle.is_absent();
                                let theme = row_theme(
                                    eap_core::row_theme::priority_color(prio),
                                    Scheme::Dark,
                                    absent,
                                );
                                let priority_label = priority_option(prio)
                                    .map_or_else(|| format!("優先{prio}"), |o| o.label.to_string());
                                let status_style = status_colors(status.code(), Scheme::Dark);
                                let pinned = circle.pin().is_some();
                                let item_count = circle.item_count();
                                let hall = circle.hall().to_string();
                                let space = circle.space().to_string();
                                let full_space = if hall.is_empty() || space.starts_with(&hall) {
                                    space.clone()
                                } else {
                                    format!("{hall}{space}")
                                };
                                let name = circle.name().to_string();
                                let penname = circle.penname().to_string();
                                let memo_preview = circle
                                    .text("memo")
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let catalog_status = circle.text("catalog_status").to_string();
                                let is_needs_recheck = catalog_status == "needs_recheck";
                                let (favorite, genre) =
                                    this.state.circle_master_flags(&name, &penname);
                                let cut_path = this.state.circle_cut_path(circle_idx);
                                let has_cut = cut_path.is_some();
                                let thumb = cut_path
                                    .and_then(|p| this.request_image(&p, 128, cx));
                                let catalog_info = first_catalog_image_path(this, circle_idx);
                                let catalog_count = catalog_info.as_ref().map_or(0, |(_, c)| *c);
                                let catalog_thumb = catalog_info
                                    .and_then(|(p, _)| this.request_image(&p, 128, cx));
                                let catalog_viewer_idx = usize::from(has_cut);

                                rows.push(
                                    div()
                                        .id(("circle-row", circle_idx))
                                        .h(px(row_h))
                                        .w_full()
                                        .px_3()
                                        .py(px(4.0))
                                        .border_b_1()
                                        .border_color(rgb(if selected || is_expanded {
                                            ACCENT
                                        } else {
                                            BORDER_SUBTLE
                                        }))
                                        .bg(if selected || is_expanded {
                                            row_gradient(theme.hover_start, theme.hover_end)
                                        } else {
                                            row_gradient(theme.start, theme.end)
                                        })
                                        .hover(|s| {
                                            s.bg(row_gradient(theme.hover_start, theme.hover_end))
                                        })
                                        .cursor_pointer()
                                        .on_click(cx.listener(
                                            move |this, ev: &ClickEvent, _, cx| {
                                                let already_open =
                                                    this.state.expanded_circle_index.is_some();
                                                this.select_circle_index(circle_idx, cx);
                                                if ev.click_count() >= 2 {
                                                    this.state.expanded_circle_index =
                                                        if this.state.expanded_circle_index
                                                            == Some(circle_idx)
                                                        {
                                                            None
                                                        } else {
                                                            Some(circle_idx)
                                                        };
                                                } else if already_open {
                                                    this.state.expanded_circle_index =
                                                        Some(circle_idx);
                                                }
                                                cx.notify();
                                            },
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(
                                                move |this, event: &MouseDownEvent, _, cx| {
                                                    let pos = (
                                                        f32::from(event.position.x),
                                                        f32::from(event.position.y),
                                                    );
                                                    this.select_circle_index(circle_idx, cx);
                                                    this.open_context_menu(
                                                        pos,
                                                        vec![
                                                            ContextMenuItem {
                                                                label: if is_expanded {
                                                                    "詳細・頒布物パネルを閉じる (Enter)"
                                                                        .into()
                                                                } else {
                                                                    "詳細・頒布物パネルを開く (Enter)"
                                                                        .into()
                                                                },
                                                                action:
                                                                    ContextMenuAction::CircleExpandItems(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: "優先度を変更 (1〜4)".into(),
                                                                action:
                                                                    ContextMenuAction::CircleOpenPriority(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: if favorite {
                                                                    "お気に入りを解除".into()
                                                                } else {
                                                                    "お気に入りに登録".into()
                                                                },
                                                                action:
                                                                    ContextMenuAction::CircleToggleFavorite(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: if absent {
                                                                    "欠席フラグを解除".into()
                                                                } else {
                                                                    "欠席にする".into()
                                                                },
                                                                action:
                                                                    ContextMenuAction::CircleToggleAbsent(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: if is_needs_recheck {
                                                                    "要再確認を解除".into()
                                                                } else {
                                                                    "要再確認にする".into()
                                                                },
                                                                action:
                                                                    ContextMenuAction::CircleMarkNeedsRecheck(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: "マップでピン配置".into(),
                                                                action:
                                                                    ContextMenuAction::MapPlacePinFor(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: "下に空サークルを挿入"
                                                                    .into(),
                                                                action:
                                                                    ContextMenuAction::CircleInsertAfter(
                                                                        circle_idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: "サークルを削除".into(),
                                                                action:
                                                                    ContextMenuAction::CircleRequestDelete(
                                                                        circle_idx,
                                                                    ),
                                                                danger: true,
                                                            },
                                                        ],
                                                        cx,
                                                    );
                                                },
                                            ),
                                        )
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            // 左端 4px の優先色アクセントバー（現行の良い表示を維持）
                                            div()
                                                .w(px(4.0))
                                                .h(px((row_h - 14.0).max(28.0)))
                                                .flex_none()
                                                .rounded_sm()
                                                .bg(rgb(theme.accent)),
                                        )
                                        .child(
                                            // スペース列 + ピン済マーク
                                            div()
                                                .w(px(76.0))
                                                .flex_none()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(gpui::FontWeight::BOLD)
                                                        .text_color(rgb(theme.ink))
                                                        .truncate()
                                                        .child(if full_space.is_empty() {
                                                            "未設定".to_string()
                                                        } else {
                                                            full_space
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(if pinned {
                                                            rgb(SUCCESS)
                                                        } else {
                                                            rgb(TEXT_MUTED)
                                                        })
                                                        .child(if pinned {
                                                            "ピン済"
                                                        } else {
                                                            "未配置"
                                                        }),
                                                ),
                                        )
                                        .child(
                                            // サークルカットサムネイル（クリックで拡大ビューア）
                                            div()
                                                .id(("row-cut", circle_idx))
                                                .w(px(thumb_px))
                                                .h(px(thumb_px))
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
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.select_circle_index(circle_idx, cx);
                                                    this.open_circle_viewer(circle_idx, 0, cx);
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
                                            // おしながきサムネイル（クリックでおしながき画像を拡大）
                                            div()
                                                .id(("row-catalog", circle_idx))
                                                .relative()
                                                .w(px(thumb_px))
                                                .h(px(thumb_px))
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
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.select_circle_index(circle_idx, cx);
                                                    this.open_circle_viewer(
                                                        circle_idx,
                                                        catalog_viewer_idx,
                                                        cx,
                                                    );
                                                }))
                                                .child(if let Some(decoded) = catalog_thumb {
                                                    img(decoded.render)
                                                        .size_full()
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .child("-")
                                                        .into_any_element()
                                                })
                                                .when(catalog_count > 1, |el| {
                                                    el.child(
                                                        div()
                                                            .absolute()
                                                            .bottom(px(1.0))
                                                            .right(px(1.0))
                                                            .px(px(3.0))
                                                            .rounded_sm()
                                                            .bg(rgb(0x0b0d14).opacity(0.85))
                                                            .text_xs()
                                                            .text_color(rgb(0xffffff))
                                                            .child(format!("{catalog_count}")),
                                                    )
                                                }),
                                        )
                                        .child(
                                            // サークル名・バッジ・ペンネーム・メモ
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
                                                        .gap_1()
                                                        .min_w_0()
                                                        .child(
                                                            div()
                                                                .min_w_0()
                                                                .text_sm()
                                                                .font_weight(
                                                                    gpui::FontWeight::SEMIBOLD,
                                                                )
                                                                .text_color(rgb(theme.text))
                                                                .truncate()
                                                                .child(if name.is_empty() {
                                                                    "（無名サークル）".to_string()
                                                                } else {
                                                                    name.clone()
                                                                }),
                                                        )
                                                        .when(item_count > 0, |d| {
                                                            d.child(badge(
                                                                format!("{item_count}品"),
                                                                rgb(ACCENT),
                                                            ))
                                                        })
                                                        .when(catalog_status == "preview", |d| {
                                                            d.child(badge("予告", rgb(WARNING)))
                                                        })
                                                        .when(
                                                            catalog_status == "needs_recheck",
                                                            |d| {
                                                                d.child(badge(
                                                                    "要再確認",
                                                                    rgb(WARNING),
                                                                ))
                                                            },
                                                        )
                                                        .when(absent, |d| {
                                                            d.child(badge("欠席", rgb(DANGER)))
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(theme.secondary))
                                                        .truncate()
                                                        .child(if memo_preview.is_empty() {
                                                            if penname.is_empty() {
                                                                "-".to_string()
                                                            } else {
                                                                penname.clone()
                                                            }
                                                        } else if penname.is_empty() {
                                                            memo_preview
                                                        } else {
                                                            format!("{penname} ・ {memo_preview}")
                                                        }),
                                                ),
                                        )
                                        .child(
                                            // ジャンル列
                                            div()
                                                .w(px(72.0))
                                                .flex_none()
                                                .text_xs()
                                                .text_color(rgb(theme.secondary))
                                                .truncate()
                                                .child(if genre.is_empty() {
                                                    "-".to_string()
                                                } else {
                                                    genre
                                                }),
                                        )
                                        .child(
                                            // 優先度色ボタン（クリックでドロップダウン表示・1〜4キーで即選択）
                                            div()
                                                .id(("row-prio-btn", circle_idx))
                                                .w(px(78.0))
                                                .flex_none()
                                                .px(px(6.0))
                                                .py(px(3.0))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(rgb(theme.accent))
                                                .bg(rgb(BG_SURFACE).opacity(0.75))
                                                .when(!absent, |d| {
                                                    d.cursor_pointer()
                                                        .hover(|s| s.bg(rgb(BG_HOVER)))
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      _,
                                                                      cx| {
                                                                    cx.stop_propagation();
                                                                    this.select_circle_index(
                                                                        circle_idx, cx,
                                                                    );
                                                                    let x = f32::from(
                                                                        ev.position.x,
                                                                    )
                                                                    .min(1100.0);
                                                                    let y = f32::from(
                                                                        ev.position.y,
                                                                    )
                                                                    + 10.0;
                                                                    this.open_priority_dropdown(
                                                                        circle_idx,
                                                                        (x, y),
                                                                        cx,
                                                                    );
                                                                },
                                                            ),
                                                        )
                                                })
                                                .flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .child(
                                                    div()
                                                        .w(px(9.0))
                                                        .h(px(9.0))
                                                        .flex_none()
                                                        .rounded_full()
                                                        .bg(rgb(theme.accent)),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(theme.ink))
                                                        .truncate()
                                                        .child(priority_label),
                                                ),
                                        )
                                        .child(
                                            // ワンクリック購入状態切替（配下頒布物も連動＋自動保存）
                                            div()
                                                .id(("circle-status-btn", circle_idx))
                                                .w(px(86.0))
                                                .flex_none()
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    if this
                                                        .state
                                                        .cycle_circle_status_with_items(circle_idx)
                                                        .is_some()
                                                    {
                                                        this.schedule_autosave(cx);
                                                    }
                                                    cx.notify();
                                                }))
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .px_2()
                                                        .py(px(3.0))
                                                        .rounded_sm()
                                                        .bg(rgb(status_style.background))
                                                        .text_color(rgb(status_style.foreground))
                                                        .text_xs()
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .flex()
                                                        .justify_center()
                                                        .child(status.label()),
                                                ),
                                        )
                                        .child(
                                            // お気に入り★トグル
                                            div()
                                                .id(("row-fav-btn", circle_idx))
                                                .w(px(28.0))
                                                .flex_none()
                                                .h(px(26.0))
                                                .rounded_sm()
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_sm()
                                                .text_color(if favorite {
                                                    rgb(WARNING)
                                                } else {
                                                    rgb(TEXT_MUTED)
                                                })
                                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_favorite(circle_idx, cx);
                                                }))
                                                .child(if favorite { "★" } else { "☆" }),
                                        )
                                        .child(
                                            // 詳細・頒布物展開トグル
                                            div()
                                                .id(("row-expand-btn", circle_idx))
                                                .w(px(28.0))
                                                .flex_none()
                                                .h(px(26.0))
                                                .rounded_sm()
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_xs()
                                                .text_color(if is_expanded {
                                                    rgb(ACCENT)
                                                } else {
                                                    rgb(TEXT_SECONDARY)
                                                })
                                                .hover(|s| {
                                                    s.bg(rgb(BG_HOVER))
                                                        .text_color(rgb(TEXT_PRIMARY))
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.select_circle_index(circle_idx, cx);
                                                    this.state.expanded_circle_index =
                                                        if this.state.expanded_circle_index
                                                            == Some(circle_idx)
                                                        {
                                                            None
                                                        } else {
                                                            Some(circle_idx)
                                                        };
                                                    cx.notify();
                                                }))
                                                .child(if is_expanded { "▼" } else { "▶" }),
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
        .when_some(expanded_idx, |el, circle_idx| {
            el.child(render_expanded_circle_drawer(app, circle_idx, cx))
        })
        .into_any_element()
}

fn budget_stat(label: &'static str, value: String, color: u32) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(div().text_color(rgb(TEXT_SECONDARY)).child(label))
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(value),
        )
}

/// 選択・展開中サークルの下部直接編集＋頒布物管理パネル（自動保存対応）。
fn render_expanded_circle_drawer(
    app: &mut EventAutoPinApp,
    circle_idx: usize,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let Some(circle) = app
        .state
        .current_event
        .as_ref()
        .and_then(|ev| ev.document.circles().get(circle_idx))
        .cloned()
    else {
        return div().into_any_element();
    };

    let (favorite, current_genre) = app
        .state
        .circle_master_flags(circle.name(), circle.penname());
    let status = circle.status();
    let absent = circle.is_absent();
    let prio = circle.effective_priority();
    let pin_label = match (circle.pin(), circle.map_number()) {
        (Some(p), Some(m)) => format!("Map #{m} ({:.3}, {:.3})", p.x, p.y),
        (Some(p), None) => format!("Map #1 ({:.3}, {:.3})", p.x, p.y),
        _ => "未配置".to_string(),
    };

    let images = app.state.circle_images(circle_idx);
    let image_thumbs: Vec<(usize, String, Option<crate::image_cache::DecodedImage>)> = images
        .iter()
        .enumerate()
        .take(6)
        .map(|(i, im)| (i, im.label.clone(), app.request_image(&im.path, 160, cx)))
        .collect();

    let item_total = circle.item_count();
    let known_purchased = app.state.known_purchased_items(circle_idx);
    let selected_item = app
        .state
        .selected_item_index
        .filter(|index| *index < item_total);
    let items: Vec<(usize, String, Option<i64>, String, String, PurchaseStatus)> = circle
        .items()
        .map(|it| {
            let item_type = it
                .raw()
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let desc = it
                .raw()
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (
                it.index,
                it.name().to_string(),
                it.price(),
                item_type,
                desc,
                circle.item_status(&it),
            )
        })
        .collect();

    div()
        .flex_none()
        .h(px(340.0))
        .w_full()
        .bg(rgb(BG_SURFACE))
        .border_t_2()
        .border_color(rgb(ACCENT))
        .flex()
        .flex_col()
        .child(
            // ドロワー上部バー（タイトル・優先度・状態・クイック操作・閉じる）
            div()
                .flex_none()
                .px_3()
                .py(px(6.0))
                .bg(rgb(BG_ELEVATED))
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
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!(
                                    "[{}] {}",
                                    if circle.space().is_empty() {
                                        "未配置"
                                    } else {
                                        circle.space()
                                    },
                                    if circle.name().is_empty() {
                                        "（無名サークル）"
                                    } else {
                                        circle.name()
                                    }
                                )),
                        )
                        .child(div().flex().items_center().gap(px(3.0)).children(
                            PurchaseStatus::ALL.into_iter().map(|st| {
                                let active = st == status;
                                div()
                                    .id(("set-c-status", st.code() as usize))
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_xs()
                                    .bg(if active {
                                        status_color(st)
                                    } else {
                                        rgb(BG_SURFACE)
                                    })
                                    .text_color(if active {
                                        rgb(0xffffff)
                                    } else {
                                        rgb(TEXT_SECONDARY)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.state.set_circle_status_with_items(circle_idx, st) {
                                            this.schedule_autosave(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(st.label())
                            }),
                        ))
                        .child(div().flex().items_center().gap(px(3.0)).children(
                            PRIORITY_OPTIONS.iter().map(|opt| {
                                let active = prio == opt.value;
                                let val = opt.value;
                                div()
                                    .id(("drawer-prio-btn", val as usize))
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_xs()
                                    .bg(priority_color_rgb(val))
                                    .border_1()
                                    .border_color(if active {
                                        rgb(0xffffff)
                                    } else {
                                        rgb(BG_ELEVATED)
                                    })
                                    .opacity(if active { 1.0 } else { 0.55 })
                                    .text_color(rgb(0xffffff))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.state.set_circle_priority(circle_idx, val) {
                                            this.schedule_autosave(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(opt.label)
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            choice_chip(
                                "btn-drawer-absent",
                                if absent { "欠席中" } else { "欠席" },
                                absent,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.state.toggle_circle_absent(circle_idx).is_some() {
                                        this.schedule_autosave(cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            btn("btn-drawer-map", format!("マップ ({pin_label})"))
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_circle_index(circle_idx, cx);
                                    if this
                                        .state
                                        .selected_circle()
                                        .is_some_and(|c| c.pin().is_none())
                                    {
                                        this.state.map_mode = MapMode::PlacePin;
                                    }
                                    this.switch_tab(ActiveTab::Map, window, cx);
                                })),
                        )
                        .child(
                            btn("btn-reg-default-cut", "標準カット登録")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    match this.state.register_selected_default_cut() {
                                        Ok(true) => {
                                            this.state.set_info("標準サークルカットに登録しました")
                                        }
                                        Ok(false) => {
                                            this.state.set_info("既に同じカットが登録済みです")
                                        }
                                        Err(e) => this.state.set_error(format!("登録失敗: {e}")),
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(if app.state.confirm_delete_circle {
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    btn_danger("btn-confirm-del-c", "本当に削除")
                                        .px_2()
                                        .py(px(2.0))
                                        .text_xs()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            match this.state.delete_circle(circle_idx) {
                                                Ok(name) => {
                                                    this.state.expanded_circle_index = None;
                                                    this.sync_circle_inputs(cx);
                                                    this.schedule_autosave(cx);
                                                    this.state.set_info(format!(
                                                        "サークルを削除: {name}"
                                                    ));
                                                }
                                                Err(e) => this.state.set_error(format!("{e}")),
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    btn("btn-cancel-del-c", "取消")
                                        .px_2()
                                        .py(px(2.0))
                                        .text_xs()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.confirm_delete_circle = false;
                                            cx.notify();
                                        })),
                                )
                        } else {
                            div().child(
                                btn_danger("btn-del-c", "削除")
                                    .px_2()
                                    .py(px(2.0))
                                    .text_xs()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.confirm_delete_circle = true;
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            btn("btn-close-circle-drawer", "✕ 閉じる")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.expanded_circle_index = None;
                                    this.state.confirm_delete_circle = false;
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .child(
            // ドロワー本体 2カラム（左: 直接編集フィールド＋画像＋再処理 / 右: 頒布物テーブル）
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    // 左カラム: サークル基本情報（ライブ自動保存）
                    div()
                        .id("circle-drawer-left")
                        .w(px(430.0))
                        .flex_none()
                        .h_full()
                        .overflow_y_scroll()
                        .p_3()
                        .pb_5()
                        .border_r_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().flex_1().child(app.circle_name_input.clone()))
                                .child(div().w(px(140.0)).child(app.circle_penname_input.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().w(px(130.0)).child(app.circle_space_input.clone()))
                                .child(div().flex_1().child(app.circle_hall_input.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().flex_1().child(app.circle_twitter_input.clone()))
                                .child(div().flex_1().child(app.circle_website_input.clone())),
                        )
                        .child(app.circle_memo_input.clone())
                        .child(
                            // サークルマスターのお気に入り・ジャンル
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            choice_chip(
                                                "btn-toggle-favorite",
                                                if favorite {
                                                    "★ お気に入り"
                                                } else {
                                                    "☆ お気に入り"
                                                },
                                                favorite,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.toggle_favorite(circle_idx, cx);
                                                }),
                                            ),
                                        )
                                        .child(div().flex_1().child(app.circle_genre_input.clone()))
                                        .child(
                                            btn("btn-save-genre", "保存")
                                                .px_2()
                                                .py(px(2.0))
                                                .text_xs()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_genre_from_input(cx);
                                                })),
                                        ),
                                )
                                .child(div().flex().flex_wrap().gap(px(3.0)).children(
                                    CIRCLE_GENRES.iter().enumerate().map(|(gi, &preset)| {
                                        let active = current_genre.trim() == preset;
                                        let label = if preset.is_empty() {
                                            "未設定"
                                        } else {
                                            preset
                                        };
                                        choice_chip(("genre-preset", gi), label, active).on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.circle_genre_input
                                                    .update(cx, |i, cx| i.set_text(preset, cx));
                                                this.save_genre_from_input(cx);
                                            }),
                                        )
                                    }),
                                )),
                        )
                        .when(!image_thumbs.is_empty(), |el| {
                            el.child(div().flex().flex_wrap().items_center().gap_1().children(
                                image_thumbs.into_iter().map(|(img_i, _label, decoded)| {
                                    div()
                                        .id(("drawer-img", img_i))
                                        .w(px(52.0))
                                        .h(px(52.0))
                                        .rounded_sm()
                                        .bg(rgb(BG_ELEVATED))
                                        .border_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .overflow_hidden()
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_circle_viewer(circle_idx, img_i, cx);
                                        }))
                                        .child(if let Some(d) = decoded {
                                            img(d.render).size_full().into_any_element()
                                        } else {
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_MUTED))
                                                .child("...")
                                                .into_any_element()
                                        })
                                }),
                            ))
                        })
                        .child(
                            // X URL 再処理クイック投入
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(div().flex_1().child(app.reprocess_url_input.clone()))
                                .child(
                                    btn_primary("btn-enqueue-x-reprocess", "X再処理")
                                        .px_2()
                                        .py(px(3.0))
                                        .text_xs()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let url = this
                                                .reprocess_url_input
                                                .read(cx)
                                                .text()
                                                .to_string();
                                            let job = this.state.enqueue_reprocess_x_url(&url);
                                            this.after_enqueue("X URL 再処理", job, cx);
                                        })),
                                ),
                        ),
                )
                .child(
                    // 右カラム: 頒布物テーブル（直接編集＋並び替え＋感想＋自動保存）
                    div()
                        .id("circle-drawer-right")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scroll()
                        .p_3()
                        .pb_5()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div().flex().items_center().justify_between().child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .child(format!(
                                        "頒布物 ({} 件) — 行をクリックで直接編集・自動保存",
                                        items.len()
                                    )),
                            ),
                        )
                        .when(items.is_empty(), |el| {
                            el.child(
                                div()
                                    .p_3()
                                    .rounded_sm()
                                    .bg(rgb(BG_ELEVATED))
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("アイテムなし（下の欄から追加できます）"),
                            )
                        })
                        .children(items.into_iter().map(
                            |(item_idx, name, price, itype, desc, st)| {
                                let known = known_purchased.contains(&item_idx);
                                let is_selected = selected_item == Some(item_idx);
                                div()
                                    .id(("item-row", item_idx))
                                    .px_2()
                                    .py(px(5.0))
                                    .rounded_sm()
                                    .bg(rgb(if is_selected {
                                        BG_SELECTED
                                    } else if known {
                                        0x1a2c22
                                    } else {
                                        BG_ELEVATED
                                    }))
                                    .border_1()
                                    .border_color(rgb(if is_selected {
                                        ACCENT
                                    } else {
                                        BORDER_SUBTLE
                                    }))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id(("item-select", item_idx))
                                            .flex_1()
                                            .min_w_0()
                                            .cursor_pointer()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                                            .text_color(rgb(TEXT_PRIMARY))
                                                            .truncate()
                                                            .child(name),
                                                    )
                                                    .when(!itype.is_empty(), |d| {
                                                        d.child(badge(itype, rgb(TEXT_SECONDARY)))
                                                    })
                                                    .when(known, |d| {
                                                        d.child(badge(
                                                            "他イベント購入済",
                                                            rgb(SUCCESS),
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .truncate()
                                                    .child(format!(
                                                        "{}{}",
                                                        price.map_or(
                                                            "価格未定".to_string(),
                                                            format_yen
                                                        ),
                                                        if desc.is_empty() {
                                                            String::new()
                                                        } else {
                                                            format!(" ・ {desc}")
                                                        }
                                                    )),
                                            ),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.state.selected_item_index == Some(item_idx) {
                                            this.state.selected_item_index = None;
                                        } else {
                                            this.state.selected_item_index = Some(item_idx);
                                            this.sync_item_inputs(cx);
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                btn(("item-up-btn", item_idx), "▲")
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .text_xs()
                                                    .when(item_idx == 0, |d| d.opacity(0.35))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if let Err(e) = this.state.move_item(
                                                                circle_idx, item_idx, true,
                                                            ) {
                                                                this.state
                                                                    .set_error(format!("{e}"));
                                                            } else {
                                                                this.schedule_autosave(cx);
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                btn(("item-down-btn", item_idx), "▼")
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .text_xs()
                                                    .when(item_idx + 1 >= item_total, |d| {
                                                        d.opacity(0.35)
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if let Err(e) = this.state.move_item(
                                                                circle_idx, item_idx, false,
                                                            ) {
                                                                this.state
                                                                    .set_error(format!("{e}"));
                                                            } else {
                                                                this.schedule_autosave(cx);
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                            .child(
                                                btn(("item-review-btn", item_idx), "感想")
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .text_xs()
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.open_item_review(
                                                                circle_idx, item_idx, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id(("item-status-btn", item_idx))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        if let Err(e) = this
                                                            .state
                                                            .cycle_item_status(circle_idx, item_idx)
                                                        {
                                                            this.state.set_error(format!("{e}"));
                                                        } else {
                                                            this.schedule_autosave(cx);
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
                                                        cx.stop_propagation();
                                                        if let Err(e) = this
                                                            .state
                                                            .delete_item(circle_idx, item_idx)
                                                        {
                                                            this.state.set_error(format!("{e}"));
                                                        } else {
                                                            this.sync_item_inputs(cx);
                                                            this.schedule_autosave(cx);
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .child("✕"),
                                            ),
                                    )
                            },
                        ))
                        .when_some(selected_item, |el, item_idx| {
                            el.child(
                                div()
                                    .p_2()
                                    .rounded_md()
                                    .bg(rgb(BG_BASE))
                                    .border_1()
                                    .border_color(rgb(ACCENT))
                                    .flex()
                                    .flex_col()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(rgb(ACCENT))
                                                    .child(format!(
                                                        "頒布物 #{} を直接編集（自動保存）",
                                                        item_idx + 1
                                                    )),
                                            )
                                            .child(
                                                btn("btn-close-item-edit", "閉じる")
                                                    .px_2()
                                                    .py(px(1.0))
                                                    .text_xs()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.state.selected_item_index = None;
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap_1()
                                            .child(div().flex_1().child(app.item_edit_name.clone()))
                                            .child(
                                                div()
                                                    .w(px(110.0))
                                                    .child(app.item_edit_price.clone()),
                                            )
                                            .child(
                                                div()
                                                    .w(px(120.0))
                                                    .child(app.item_edit_type.clone()),
                                            ),
                                    )
                                    .child(app.item_edit_description.clone())
                                    .child(div().flex().flex_wrap().gap(px(3.0)).children(
                                        ITEM_CATEGORIES.iter().enumerate().map(|(ci, &cat)| {
                                            choice_chip(
                                                ("item-cat-preset", ci),
                                                cat,
                                                app.item_edit_type.read(cx).text() == cat,
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.item_edit_type
                                                        .update(cx, |i, cx| i.set_text(cat, cx));
                                                    this.apply_item_edit(cx);
                                                    this.schedule_autosave(cx);
                                                }),
                                            )
                                        }),
                                    )),
                            )
                        })
                        .child(
                            // + アイテム追加行
                            div()
                                .pt_1()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(div().flex_1().child(app.new_item_name.clone()))
                                .child(div().w(px(80.0)).child(app.new_item_price.clone()))
                                .child(div().w(px(100.0)).child(app.new_item_type.clone()))
                                .child(
                                    btn_primary("btn-add-item", "+ アイテム追加")
                                        .px_2()
                                        .py(px(3.0))
                                        .text_xs()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let name =
                                                this.new_item_name.read(cx).text().to_string();
                                            let price =
                                                this.new_item_price.read(cx).text().to_string();
                                            let itype =
                                                this.new_item_type.read(cx).text().to_string();
                                            match this
                                                .state
                                                .add_item(circle_idx, &name, &price, &itype)
                                            {
                                                Ok(()) => {
                                                    this.new_item_name
                                                        .update(cx, |i, cx| i.clear(cx));
                                                    this.new_item_price
                                                        .update(cx, |i, cx| i.clear(cx));
                                                    this.new_item_type
                                                        .update(cx, |i, cx| i.clear(cx));
                                                    this.schedule_autosave(cx);
                                                }
                                                Err(e) => this.state.set_error(format!("{e}")),
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                ),
        )
        .into_any_element()
}
