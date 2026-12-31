//! タブ 2: サークルリスト編集（可変行高の 仮想化・優先度カラー行・直接編集＋自動保存・頒布物展開パネル）。

#[path = "circle_grid.rs"]
mod grid;
pub use grid::GridFields;
pub(super) use grid::primary_link;

use crate::theme::rgb;
use eap_core::purchase::PurchaseStatus;
use eap_core::row_theme::{priority_option, row_theme, status_colors};
use gpui::{
    ClickEvent, Context, Focusable, IntoElement, MouseButton, MouseDownEvent, Window, div, img,
    prelude::*, px,
};
use serde_json::Value;

use crate::app::EventAutoPinApp;
use crate::state::{CatalogFilter, CircleFilter, ContextMenuAction, ContextMenuItem};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE, DANGER, SKIPPED,
    SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger,
    btn_primary, choice_chip, priority_color_rgb, row_gradient,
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

pub fn configure_inputs(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    for field in [
        &app.circle_hall_input,
        &app.circle_space_input,
        &app.circle_name_input,
        &app.circle_genre_input,
        &app.circle_penname_input,
        &app.circle_memo_input,
        &app.circle_extra.link,
        &app.circle_extra.tags,
    ] {
        field.update(cx, |input, _| input.compact_cell());
    }
    for field in [
        &app.item_edit_name,
        &app.item_edit_price,
        &app.item_edit_description,
    ] {
        field.update(cx, |input, _| input.item_cell());
    }
}

const ITEM_HEADER: f32 = 52.5;
// 旧アイテム表：行高20、入力とセルの上下余白各2、入力枠2本と罫線1本。
fn item_rule(window: &Window) -> f32 {
    f32::from(crate::theme::css_border(window)) * 16. / f32::from(window.rem_size())
}

const ITEM_CONTENT: f32 = 28.;
const ITEM_THUMB: f32 = 36.;

fn item_height(raw: &Value, dir: &std::path::Path, rule: f32) -> f32 {
    if raw
        .get("image")
        .and_then(Value::as_str)
        .is_some_and(|v| !v.is_empty() && dir.join(v).is_file())
    {
        ITEM_THUMB + 4. + rule
    } else {
        ITEM_CONTENT + 3. * rule
    }
}
const ITEM_FOOTER: f32 = 42.5;

fn css(n: f32) -> gpui::Rems {
    gpui::rems(n / 16.)
}

fn field_face(value: String) -> gpui::Div {
    div()
        .w_full()
        .h(css(22.))
        .rounded(css(4.))
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .text_sm()
        .text_color(rgb(TEXT_PRIMARY))
        .overflow_hidden()
        .whitespace_nowrap()
        .child(value.replace(['\n', '\r'], " "))
}

fn filter_menu(
    id: impl Into<gpui::SharedString>,
    label: String,
    options: Vec<String>,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
    choose: impl Fn(&mut EventAutoPinApp, usize, &mut Context<EventAutoPinApp>) + 'static,
) -> impl IntoElement {
    let id = id.into();
    let compact = id.starts_with("row-genre-") || id.starts_with("item-category-");
    let selected = options.iter().position(|v| v == &label).unwrap_or(0);
    let genre = id.starts_with("row-genre-");
    let field = div()
        .id(id.clone())
        .flex_none()
        .flex()
        .items_center()
        .text_xs()
        .justify_between()
        .when(!compact, |d| {
            d.min_w(css(if id.as_ref() == "genre-select" {
                81.
            } else {
                141.
            }))
            .gap_2()
        })
        .pl(css(if compact { 7. } else { 9. }))
        .pr_1()
        .py(css(2.))
        .line_height(css(if genre { 19.2 } else { 18. }))
        .rounded(css(4.))
        .bg(rgb(BG_ELEVATED))
        .border(crate::theme::css_border(window))
        .border_color(rgb(BORDER_STRONG))
        .cursor_pointer()
        .when(compact, |d| d.w_full().gap(css(6.)))
        .when(genre, |d| d.text_size(css(12.8)))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(label),
        )
        .child(super::select::arrow());
    super::select::field(field, options, selected, cx, choose)
}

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
            (
                15,
                "最優先",
                crate::theme::priority_color(&app.state.desktop_config, 15),
                0,
                0,
            ),
            (
                10,
                "高",
                crate::theme::priority_color(&app.state.desktop_config, 10),
                0,
                0,
            ),
            (
                11,
                "中",
                crate::theme::priority_color(&app.state.desktop_config, 11),
                0,
                0,
            ),
            (
                5,
                "低",
                crate::theme::priority_color(&app.state.desktop_config, 5),
                0,
                0,
            ),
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

pub(crate) fn open_image(
    app: &mut EventAutoPinApp,
    idx: usize,
    catalog: bool,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) {
    app.select_circle_index(idx, cx);
    crate::image_paste::select(app, idx, catalog, window, cx);
    let cut = app.state.circle_cut_path(idx);
    if catalog {
        let first = usize::from(cut.is_some());
        if app.state.circle_images(idx).len() > first {
            app.open_circle_viewer(idx, first, cx);
            return;
        }
    } else if let Some(path) = cut {
        app.open_single_image_viewer("サークルカット".into(), path, cx);
        return;
    }
    crate::image_paste::pick(app, cx);
}

struct ImageFan {
    start: std::time::Instant,
    from: f32,
    target: f32,
}

impl ImageFan {
    fn progress(&self) -> f32 {
        let elapsed = self.start.elapsed().as_secs_f32() / 0.18;
        if elapsed >= 1. || self.target == self.from {
            return self.target;
        }
        // CSS ease = cubic-bezier(.25, .1, .25, 1)
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..12 {
            let t = (lo + hi) * 0.5;
            if t * (0.75 + t * (-0.75 + t)) < elapsed {
                lo = t;
            } else {
                hi = t;
            }
        }
        self.from + (self.target - self.from) * lo * (0.3 + lo * (2.4 - 1.7 * lo))
    }
}

struct RotatedLayer {
    original: std::sync::Arc<gpui::RenderImage>,
    degrees: f32,
    rotated: (std::sync::Arc<gpui::RenderImage>, f32, f32),
}

fn image_cell(
    app: &EventAutoPinApp,
    idx: usize,
    catalog_missing: Option<usize>,
    window: &mut Window,
    (width, height): (f32, f32),
    image_edge: u32,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let catalog = catalog_missing.is_some();
    let missing = catalog_missing.unwrap_or_default();
    let cut = app.state.circle_cut_path(idx);
    let paths = if catalog {
        app.state
            .circle_images(idx)
            .into_iter()
            .skip(usize::from(cut.is_some()))
            .map(|im| im.path)
            .collect::<Vec<_>>()
    } else {
        cut.into_iter().collect()
    };
    let empty = paths.is_empty() && missing == 0;
    let stacked = paths.len() + missing > 1;
    let height = if empty {
        40.
    } else if paths.is_empty() {
        0.
    } else {
        height
    };
    let depth = paths.len() + missing;
    let box_width = (width - if stacked { 12. } else { 0. }).min(height * 1.6);
    let fan = stacked.then(|| {
        window.use_keyed_state(("image-fan", idx), cx, |_, _| ImageFan {
            start: std::time::Instant::now(),
            from: 0.,
            target: 0.,
        })
    });
    let progress = fan.as_ref().map_or(0., |f| {
        let state = f.read(cx);
        if cx.reduce_motion() {
            return state.target;
        }
        let t = state.progress();
        if t != state.target {
            window.request_animation_frame();
        }
        t
    });
    let layers = paths
        .into_iter()
        .enumerate()
        .rev()
        .filter_map(|(i, path)| {
            let frame = app.request_image(&path, image_edge, cx)?;
            let offset = (depth - 1 - i).min(3) as f32;
            let ratio = frame.orig_width.max(1) as f32 / frame.orig_height.max(1) as f32;
            let w = box_width.min(height * ratio);
            let h = w / ratio;
            let angle = offset * (2. + 3. * progress);
            let (render, sx, sy) = if angle == 0. {
                (frame.render, 1., 1.)
            } else {
                let cached = window.use_keyed_state(
                    gpui::SharedString::from(format!("circle-layer-{idx}-{i}")),
                    cx,
                    |_, _| std::cell::RefCell::new(None::<RotatedLayer>),
                );
                let mut cache = cached.read(cx).borrow_mut();
                let layer = cache
                    .take()
                    .filter(|l| {
                        l.degrees == angle && std::sync::Arc::ptr_eq(&l.original, &frame.render)
                    })
                    .unwrap_or_else(|| RotatedLayer {
                        original: frame.render.clone(),
                        degrees: angle,
                        rotated: frame.rotated_thumbnail(angle),
                    });
                cache.insert(layer).rotated.clone()
            };
            let (w, h) = (w * sx, h * sy);
            Some(
                div()
                    .absolute()
                    .left(css((box_width - w) / 2. + angle))
                    .top(css((height - h) / 2. - offset * (1. + progress)))
                    .w(css(w))
                    .h(css(h))
                    .child(
                        img(render)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain)
                            .rounded_sm(),
                    ),
            )
        })
        .collect::<Vec<_>>();
    div()
        .id((if catalog { "row-catalog" } else { "row-cut" }, idx))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when_some(fan, |d, fan| {
            d.on_hover(cx.listener(move |_, &hovered, _, cx| {
                fan.update(cx, |f, _| {
                    f.from = f.progress();
                    f.target = if hovered { 1. } else { 0. };
                    f.start = std::time::Instant::now();
                });
                cx.notify();
            }))
        })
        .flex_col()
        .rounded_sm()
        .w(css(width))
        .h(css(height
            + missing as f32 * 64.
            + if stacked { 6. } else { 0. }))
        .hover(|s| s.border_2().border_color(rgb(0x3b82f6).opacity(0.5)))
        .on_click(cx.listener(move |app, _, window, cx| {
            cx.stop_propagation();
            open_image(app, idx, catalog, window, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |app, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                app.select_circle_index(idx, cx);
                crate::image_paste::select(app, idx, catalog, window, cx);
                let mut items = Vec::new();
                if !empty {
                    items.push(ContextMenuItem {
                        label: "拡大表示".into(),
                        action: ContextMenuAction::CircleImageOpen(idx, catalog),
                        danger: false,
                    });
                }
                items.push(ContextMenuItem {
                    label: "画像を差し替え".into(),
                    action: ContextMenuAction::CircleImagePick(idx, catalog),
                    danger: false,
                });
                if !empty {
                    items.push(ContextMenuItem {
                        label: "画像参照を削除（ファイルは保持）".into(),
                        action: ContextMenuAction::CircleImageRemove(idx, catalog),
                        danger: true,
                    });
                }
                app.open_context_menu((ev.position.x.into(), ev.position.y.into()), items, cx);
            }),
        )
        .when(empty, |d| {
            d.child(
                div()
                    .text_xs()
                    .text_center()
                    .line_height(css(16.))
                    .child("クリックで\n選択"),
            )
        })
        .when(!empty, |d| {
            d.child(
                div()
                    .relative()
                    .w(css(
                        (width - if stacked { 12. } else { 0. }).min(height * 1.6)
                    ))
                    .h(css(height))
                    .flex_none()
                    .children(layers),
            )
        })
        .children((0..missing).map(|_| {
            div()
                .flex_none()
                .text_center()
                .text_xs()
                .text_color(rgb(0xef4444))
                .line_height(css(16.))
                .h(css(64.))
                .child("読み込み\n失敗\nクリック\nで選択")
        }))
}

fn check_ink(status: i64) -> u32 {
    match status {
        1 => 0x2e7d32,
        2 => 0xc62828,
        3 => 0x6d4c41,
        _ => 0x757575,
    }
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
    window: &mut Window,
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

    let detailed_budget = compute_detailed_budget(app);

    let mut genres = Vec::new();
    if let Some(loaded) = &app.state.current_event {
        for circle in loaded.document.circles() {
            let genre = app.state.display_genre(circle);
            if !genre.is_empty() && !genres.contains(&genre) {
                genres.push(genre);
            }
        }
        genres.sort();
    }

    // 旧版の IMG_SIZE_VALUES と td の上下 4px・下罫線 1px。
    let scale = f32::from(1u8 << app.state.thumb_scale.min(2));
    // 旧版の横64px・縦40pxを物理画素で縮小。GPUI側で再度大幅に
    // 縮小すると細い線が欠けるので、表示先に近い縮小段を使う。
    let image_edge =
        (64. * scale * f32::from(window.rem_size()) / 16. * window.scale_factor()).ceil() as u32;
    let widths = grid::column_widths(app);
    let thumb_h = 40.0 * scale;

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
    let expanded_panel = expanded_idx.and_then(|idx| {
        list_indices
            .iter()
            .position(|&i| i == idx)
            .map(|pos| (pos + 1, idx))
    });
    let panel_items = expanded_panel
        .and_then(|(_, idx)| {
            app.state
                .current_event
                .as_ref()?
                .document
                .circles()
                .get(idx)
        })
        .map_or(0, |circle| circle.item_count().max(1));

    // 表示範囲だけ画像の実在を調べる。失敗した参照は旧版と同じく画像の下に残す。
    let unit = f32::from(window.rem_size()) / 16.;
    let body_top = app.circle_extra.body_top.clone();
    let scroll = app.circle_scroll.clone();
    let first = -f32::from(scroll.offset().y + body_top.get()) / unit;
    let last = first + f32::from(window.viewport_size().height) / unit;
    let mut total_height = 0.;
    let density = unit * window.scale_factor();
    let rule = f32::from(crate::theme::css_border(window)) / unit;
    let mut fractional = 0.;
    let mut visible = Vec::new();
    app.circle_extra.rows.clear();
    if let Some(event) = app.state.current_event.as_ref() {
        for (pos, &idx) in list_indices.iter().enumerate() {
            let circle = &event.document.circles()[idx];
            let mut paths = std::collections::HashSet::new();
            if let Some(images) = circle.array("item_images") {
                for im in images {
                    if let Some(path) = im.as_str().or_else(|| im.get("path")?.as_str()) {
                        paths.insert(path.to_owned());
                    }
                }
            }
            for item in circle.items() {
                if let Some(path) = item.raw().get("image").and_then(Value::as_str) {
                    paths.insert(path.to_owned());
                }
            }
            paths.remove("");
            let nearby = total_height >= first - 500. && total_height < last + 300.;
            let mut missing = 0;
            for path in &paths {
                let full = event.entry.dir.join(path);
                if nearby {
                    app.circle_extra
                        .missing
                        .insert(full.clone(), !full.is_file());
                }
                missing += usize::from(app.circle_extra.missing.get(&full) == Some(&true));
            }
            let stack = if paths.len() > 1 { 6. } else { 0. };
            let catalog_h = if paths.len() > missing { thumb_h } else { 0. };
            let cut_h = if circle.text("circle_cut_filename").is_empty() {
                0.
            } else {
                thumb_h
            };
            let content_height = (catalog_h + stack + missing as f32 * 64.)
                .max(cut_h)
                .max(41.);
            // 罫線は物理ピクセル単位。端数を次の行に繰り越さないと
            // 長いリストの下端で行位置とメニューの表示位置がずれる。
            let raw = (content_height + 8. + rule) * density + fractional;
            let height = raw.round() / density;
            fractional = raw - raw.round();
            app.circle_extra.rows.push((total_height, height));
            let panel = if expanded_panel == Some((pos + 1, idx)) {
                ITEM_HEADER
                    + ITEM_FOOTER
                    + circle
                        .items()
                        .map(|item| item_height(item.raw(), &event.entry.dir, rule))
                        .sum::<f32>()
                        .max(ITEM_CONTENT + 3. * rule)
            } else {
                0.
            };
            if total_height + height + panel >= first - 300. && total_height < last + 300. {
                visible.push((idx, total_height, height, missing, panel));
            }
            total_height += height + panel;
        }
    }

    let controls =
        div()
            .w_full()
            .min_h_full()
            .id("circle-pane-content")
            // スクロール本体と分け、GPUIの標準ホイール処理との二重加算を防ぐ。
            .on_scroll(cx.listener(|this, ev: &gpui::ScrollEvent, _, cx| {
                // 表の上にメモ・絞り込みがある場合も同じペインを動かす。
                if let gpui::ScrollDelta::Lines(lines) = ev.delta
                    && lines.y != 0.
                    && !ev.modifiers.control
                    && !ev.modifiers.shift
                {
                    let handle = &this.circle_scroll;
                    let mut offset = handle.offset();
                    offset.y = (offset.y + px(lines.y * 40.)).clamp(-handle.max_offset().y, px(0.));
                    handle.set_offset(offset);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .flex()
            .flex_col()
            .bg(rgb(BG_BASE))
            .p_4()
            // WebView のスクロールバーは15 CSS pxの幅を占める。
            .when(
                total_height * unit > f32::from(scroll.bounds().size.height - body_top.get()),
                |d| d.pr(css(31.)),
            )
            .child(
                div()
                    .flex_none()
                    .text_base()
                    .line_height(css(24.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .h(css(40.))
                    .flex()
                    .items_center()
                    .child("サークルリスト編集"),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .bg(rgb(BG_SURFACE))
                    .px_4()
                    .border_b_1()
                    .border_color(rgb(BORDER_STRONG))
                    .child(
                        div()
                            .id("toggle-event-memo")
                            .line_height(css(16.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .py_1()
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .cursor_pointer()
                            .child(if app.state.event_memo_expanded {
                                "▼ イベントメモ"
                            } else {
                                "▶ イベントメモ"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.event_memo_expanded = !this.state.event_memo_expanded;
                                cx.notify();
                            })),
                    )
                    .when(app.state.event_memo_expanded, |d| {
                        d.child(div().flex_none().mb_2().child(app.edit_event_memo.clone()))
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .mb_1()
                    .when(
                        app.state
                            .desktop_config
                            .extra
                            .get("globalSearchEnabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                            || !query.is_empty(),
                        |d| {
                            d.child(
                                div()
                                    .w(css(256.))
                                    .max_w(window.viewport_size().width * 0.36)
                                    .child(app.circle_search_input.clone()),
                            )
                        },
                    )
                    .child(filter_menu(
                        "genre-select",
                        app.state
                            .genre_filter
                            .clone()
                            .unwrap_or_else(|| "ジャンル".into()),
                        std::iter::once("ジャンル".to_string())
                            .chain(genres.clone())
                            .collect(),
                        window,
                        cx,
                        move |app, i, _| {
                            app.state.genre_filter =
                                i.checked_sub(1).and_then(|j| genres.get(j)).cloned();
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .mr_0p5()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("色"),
                            )
                            .children(prio_filter_items.into_iter().map(
                                |(slot, prio_val, label)| {
                                    let active = app.state.priority_filters[slot];
                                    let pcolor =
                                        priority_color_rgb(&app.state.desktop_config, prio_val);
                                    div()
                                        .id(("prio-filter", slot))
                                        .px_2()
                                        .w(px(
                                            (28. + 12. * label.chars().count() as f32) * unit + 2.
                                        ))
                                        .whitespace_nowrap()
                                        .flex_none()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .line_height(css(20.))
                                        .py(css(2.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(pcolor)
                                        .bg(if active {
                                            pcolor.opacity(0.18)
                                        } else {
                                            rgb(BG_ELEVATED)
                                        })
                                        .flex()
                                        .items_center()
                                        .gap(css(4.0))
                                        .text_xs()
                                        .text_color(pcolor)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.priority_filters[slot] =
                                                !this.state.priority_filters[slot];
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .flex_none()
                                                .size(css(8.))
                                                .rounded_full()
                                                .bg(pcolor),
                                        )
                                        .child(label)
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .mr_0p5()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("状態"),
                            )
                            .child(
                                choice_chip(
                                    "btn-check-except-skipped",
                                    "見送り以外",
                                    exclude_skipped_active,
                                )
                                .w(px((16. + 12. * 5.) * unit + 2.))
                                .whitespace_nowrap()
                                .flex_none()
                                .border_color(rgb(BORDER_STRONG))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .line_height(css(20.))
                                .when(exclude_skipped_active, |d| {
                                    d.border_color(rgb(BORDER_STRONG)).bg(rgb(BG_ELEVATED))
                                })
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.set_check_filters_except_skipped();
                                        cx.notify();
                                    },
                                )),
                            )
                            .children(check_filter_items.into_iter().map(|(slot, st)| {
                                let active = app.state.check_filters[slot];
                                let scolor = rgb(check_ink(st.code()));
                                div()
                                    .id(("check-filter", slot))
                                    .px_2()
                                    .w(px(
                                        (16. + 12. * st.label().chars().count() as f32) * unit + 2.
                                    ))
                                    .whitespace_nowrap()
                                    .flex_none()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .line_height(css(20.))
                                    .py(css(2.0))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .border_1()
                                    .border_color(scolor)
                                    .bg(if active {
                                        scolor.opacity(0.18)
                                    } else {
                                        rgb(BG_ELEVATED)
                                    })
                                    .text_xs()
                                    .text_color(scolor)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.check_filters[slot] =
                                            !this.state.check_filters[slot];
                                        cx.notify();
                                    }))
                                    .child(st.label())
                            })),
                    )
                    .child(filter_menu(
                        "catalog-select",
                        app.state.catalog_filter.label().into(),
                        CatalogFilter::ALL
                            .into_iter()
                            .map(|f| f.label().to_owned())
                            .chain(
                                ["ピン未配置", "欠席のみ", "条件クリア", "サークル追加"]
                                    .map(str::to_owned),
                            )
                            .collect(),
                        window,
                        cx,
                        |this, i, cx| match i {
                            0..=7 => {
                                this.state.catalog_filter = CatalogFilter::ALL[i];
                                this.state.circle_filter = CircleFilter::All;
                            }
                            8 => this.state.circle_filter = CircleFilter::Unpinned,
                            9 => this.state.circle_filter = CircleFilter::Absent,
                            10 => {
                                this.state.circle_filter = CircleFilter::All;
                                this.state.genre_filter = None;
                                this.state.catalog_filter = CatalogFilter::All;
                                this.state.priority_filters = [true; 4];
                                this.state.check_filters = [true; 4];
                                this.circle_search_input.update(cx, |i, cx| i.clear(cx));
                            }
                            _ => this.show_add_circle_form = true,
                        },
                    ))
                    .when(has_active_filter, |d| {
                        d.child(div().text_xs().child(format!(
                            "{}/{}",
                            filtered_indices.len(),
                            total_circles
                        )))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .when(!has_active_filter, |d| d.ml_2())
                            .line_height(css(16.))
                            .gap(css(2.))
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("画像:")
                            .children(["1x", "2x", "4x"].into_iter().enumerate().map(
                                |(i, label)| {
                                    let active = app.state.thumb_scale as usize == i;
                                    div()
                                        .id(("thumb-size", i))
                                        .px(css(6.))
                                        .py(css(2.))
                                        .rounded(css(4.))
                                        .bg(rgb(if active { 0x155dfc } else { 0x2a2f3e }))
                                        .text_color(rgb(if active {
                                            0xffffff
                                        } else {
                                            TEXT_SECONDARY
                                        }))
                                        .cursor_pointer()
                                        .child(label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            grid::set_scale(this, i as u8);
                                            cx.notify();
                                        }))
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .id("toggle-budget")
                    .flex_none()
                    .flex()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .mb_1()
                    .text_size(css(13.))
                    .line_height(css(13. * 20. / 14.))
                    .items_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(css(6.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(div().text_size(css(10.)).child(
                                if app.state.budget_panel_expanded {
                                    "▼"
                                } else {
                                    "▶"
                                },
                            ))
                            .child("予算"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_SECONDARY))
                            .child(format!(
                                "予定 {} (残 {})",
                                format_yen(detailed_budget.planned),
                                format_yen(detailed_budget.remaining)
                            )),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.budget_panel_expanded = !this.state.budget_panel_expanded;
                        cx.notify();
                    })),
            )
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
                                                    .w(css(8.0))
                                                    .h(css(8.0))
                                                    .rounded_full()
                                                    .bg(rgb(color)),
                                            )
                                            .child(div().text_color(rgb(TEXT_SECONDARY)).child(
                                                format!("{label}: {} ({cnt}件)", format_yen(yen)),
                                            ))
                                    },
                                )),
                        ),
                )
            })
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
                        .child(div().w(css(150.0)).child(app.add_circle_penname.clone()))
                        .child(div().w(css(110.0)).child(app.add_circle_space.clone()))
                        .child(
                            btn_primary("btn-add-circle-submit", "追加").on_click(cx.listener(
                                |this, _, _, cx| {
                                    let name = this.add_circle_name.read(cx).text().to_string();
                                    let pen = this.add_circle_penname.read(cx).text().to_string();
                                    let sp = this.add_circle_space.read(cx).text().to_string();
                                    match this.state.add_circle(&name, &pen, &sp) {
                                        Ok(idx) => {
                                            this.show_add_circle_form = false;
                                            this.add_circle_name.update(cx, |i, cx| i.clear(cx));
                                            this.add_circle_penname.update(cx, |i, cx| i.clear(cx));
                                            this.add_circle_space.update(cx, |i, cx| i.clear(cx));
                                            this.state.expanded_circle_index = Some(idx);
                                            this.sync_circle_inputs(cx);
                                            this.schedule_autosave(cx);
                                            this.state.set_info("サークルを追加しました");
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(btn("btn-add-circle-cancel", "閉じる").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.show_add_circle_form = false;
                                cx.notify();
                            },
                        ))),
                )
            });
    let header = div()
        .line_height(css(16.))
        .flex_none()
        .w_full()
        .py(css(6.))
        .bg(rgb(BG_ELEVATED))
        .border_b_1()
        .border_color(rgb(BORDER_STRONG))
        .flex()
        .items_center()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_SECONDARY))
        .children(
            widths
                .into_iter()
                .enumerate()
                .map(|(i, w)| grid::header_cell(i, w, cx)),
        )
        .child(
            div()
                .id("th-fav-sort")
                .w(css(36.))
                .text_center()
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
                .child(if app.state.favorite_sort {
                    "★"
                } else {
                    "☆"
                }),
        );
    let body = if list_indices.is_empty() {
        div()
            .p_6()
            .text_sm()
            .text_color(rgb(TEXT_MUTED))
            .child("条件に一致するサークルがありません")
            .into_any_element()
    } else {
        let mut rows = Vec::new();
        let this = &mut *app;
        for (circle_idx, top, row_h, missing, panel) in visible {
            if panel > 0. {
                let mut detail = div()
                    .absolute()
                    .top(css(top + row_h))
                    .w_full()
                    .flex()
                    .flex_col()
                    .h(css(panel))
                    .border_b_1()
                    .border_color(rgb(TEXT_PRIMARY).opacity(0.05))
                    .bg(rgb(
                        if crate::theme::scheme() == eap_core::row_theme::Scheme::Light {
                            0xf1f3f5
                        } else {
                            0x0e1421
                        },
                    ));
                for row in 0..panel_items + 2 {
                    detail = detail.child(item_panel_row(this, circle_idx, row, window, cx));
                }
                rows.push(detail.into_any_element());
            }
            let Some(circle) = this
                .state
                .current_event
                .as_ref()
                .and_then(|ev| ev.document.circles().get(circle_idx))
            else {
                continue;
            };
            let selected = this.state.selected_circle_index == Some(circle_idx);
            let is_expanded = this.state.expanded_circle_index == Some(circle_idx);
            let status = circle.status();
            let prio = circle.effective_priority();
            let absent = circle.is_absent();
            let theme = row_theme(
                crate::theme::priority_color(&this.state.desktop_config, prio),
                crate::theme::scheme(),
                absent,
            );
            let priority_label = priority_option(prio)
                .map_or_else(|| format!("優先{prio}"), |o| o.label.to_string());
            let status_style = status_colors(status.code(), crate::theme::scheme());

            let item_count = circle.item_count();
            let hall = circle.hall().to_string();
            let space = circle.space().to_string();
            let name = circle.name().to_string();
            let penname = circle.penname().to_string();
            let memo_preview = circle.text("memo").to_owned();
            let catalog_status = circle.text("catalog_status").to_string();
            let is_needs_recheck = catalog_status == "needs_recheck";
            let favorite = this.state.circle_master_flags(&name, &penname).0;
            let genre = this.state.display_genre(circle);
            // GPUI の描画とポインターは同じ論理座標。スクロール後も毎回実測する。
            let priority_anchor = std::rc::Rc::new(std::cell::Cell::new(None));
            let measured = priority_anchor.clone();
            let swatch_bg = crate::theme::priority_background(&this.state.desktop_config, prio);
            let focused_link = this
                .circle_extra
                .urls
                .iter()
                .position(|h| h.is_focused(window));
            let cell = |col: usize,
                        id: &'static str,
                        value: String,
                        input: gpui::Entity<crate::text_input::TextInput>,
                        cx: &mut Context<EventAutoPinApp>| {
                let left = std::rc::Rc::new(std::cell::Cell::new(px(0.)));
                let measured_left = left.clone();
                let url = grid::url(&value).map(str::to_owned);
                div()
                    .flex()
                    .flex_col()
                    .when_some(url, |d, url| {
                        d.child(
                            div()
                                .id((gpui::SharedString::from(format!("url-{id}")), circle_idx))
                                .when(selected, |d| d.track_focus(&this.circle_extra.urls[col]))
                                .when(selected && focused_link == Some(col), |d| {
                                    d.bg(rgb(BG_ELEVATED)).border_1().border_color(rgb(ACCENT))
                                })
                                .text_xs()
                                .line_height(css(18.))
                                .text_color(rgb(0x60a5fa))
                                .cursor_pointer()
                                .child("開く")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.open_url(&url);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id((id, circle_idx))
                            .w_full()
                            .cursor(gpui::CursorStyle::IBeam)
                            .on_click(cx.listener(move |_, _, _, cx| cx.stop_propagation()))
                            .child(if selected {
                                input.into_any_element()
                            } else {
                                field_face(value)
                                    .relative()
                                    .child(
                                        gpui::canvas(
                                            move |rect, _, _| measured_left.set(rect.left()),
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(
                                            move |this, ev: &MouseDownEvent, window, cx| {
                                                cx.stop_propagation();
                                                this.select_circle_index(circle_idx, cx);
                                                input.update(cx, |input, cx| {
                                                    input.click_cell(
                                                        ev.position.x - left.get(),
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            },
                                        ),
                                    )
                                    .into_any_element()
                            }),
                    )
            };
            rows.push(
                div()
                    .id(("circle-row", circle_idx))
                    .absolute()
                    .top(css(top))
                    .h(css(row_h))
                    .w_full()
                    .px_2()
                    .py(css(4.0))
                    .border_b(crate::theme::css_border(window))
                    .border_color(rgb(eap_core::row_theme::mix(
                        theme.ink,
                        0.28,
                        eap_core::row_theme::tokens(crate::theme::scheme()).base,
                    )))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(css(4.))
                            .bg(rgb(theme.ink)),
                    )
                    .bg(if selected && !is_expanded {
                        row_gradient(theme.hover_start, theme.hover_end)
                    } else {
                        row_gradient(
                            theme.start,
                            if is_expanded {
                                theme.hover_end
                            } else {
                                theme.end
                            },
                        )
                    })
                    .hover(|s| s.bg(row_gradient(theme.hover_start, theme.hover_end)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if let ClickEvent::Mouse(mouse) = ev {
                            let delta = mouse.up.position - mouse.down.position;
                            if delta.x.abs() > px(5.) || delta.y.abs() > px(5.) {
                                return;
                            }
                        }
                        this.select_circle_index(circle_idx, cx);
                        this.state.expanded_circle_index = (!is_expanded).then_some(circle_idx);
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            let pos = (f32::from(event.position.x), f32::from(event.position.y));
                            this.select_circle_index(circle_idx, cx);
                            this.open_context_menu(
                                pos,
                                vec![
                                    ContextMenuItem {
                                        label: if is_expanded {
                                            "詳細・頒布物パネルを閉じる (Enter)".into()
                                        } else {
                                            "詳細・頒布物パネルを開く (Enter)".into()
                                        },
                                        action: ContextMenuAction::CircleExpandItems(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: "優先度を変更 (1〜4)".into(),
                                        action: ContextMenuAction::CircleOpenPriority(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: if favorite {
                                            "お気に入りを解除".into()
                                        } else {
                                            "お気に入りに登録".into()
                                        },
                                        action: ContextMenuAction::CircleToggleFavorite(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: if absent {
                                            "欠席フラグを解除".into()
                                        } else {
                                            "欠席にする".into()
                                        },
                                        action: ContextMenuAction::CircleToggleAbsent(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: if is_needs_recheck {
                                            "要再確認を解除".into()
                                        } else {
                                            "要再確認にする".into()
                                        },
                                        action: ContextMenuAction::CircleMarkNeedsRecheck(
                                            circle_idx,
                                        ),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: "マップでピン配置".into(),
                                        action: ContextMenuAction::MapPlacePinFor(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: "下に空サークルを挿入".into(),
                                        action: ContextMenuAction::CircleInsertAfter(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: "標準カット登録".into(),
                                        action: ContextMenuAction::CircleRegisterCut(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: "X再処理".into(),
                                        action: ContextMenuAction::CircleReprocess(circle_idx),
                                        danger: false,
                                    },
                                    ContextMenuItem {
                                        label: "サークルを削除".into(),
                                        action: ContextMenuAction::CircleRequestDelete(circle_idx),
                                        danger: true,
                                    },
                                ],
                                cx,
                            );
                        }),
                    )
                    .flex()
                    .items_center()
                    .gap(css(16.))
                    .child(div().w(css(widths[0] - 16.)).flex_none().child(cell(
                        0,
                        "circle-hall",
                        hall,
                        this.circle_hall_input.clone(),
                        cx,
                    )))
                    .child(div().w(css(widths[1] - 16.)).flex_none().child(cell(
                        1,
                        "circle-space",
                        space,
                        this.circle_space_input.clone(),
                        cx,
                    )))
                    .child(image_cell(
                        this,
                        circle_idx,
                        None,
                        window,
                        (widths[2] - 16., thumb_h),
                        image_edge,
                        cx,
                    ))
                    .child(image_cell(
                        this,
                        circle_idx,
                        Some(missing),
                        window,
                        (widths[3] - 16., thumb_h),
                        image_edge,
                        cx,
                    ))
                    .child(
                        div()
                            .w(css(widths[4] - 16.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(css(2.))
                            .child(cell(
                                2,
                                "circle-name",
                                name,
                                this.circle_name_input.clone(),
                                cx,
                            ))
                            .when(
                                item_count > 0
                                    || absent
                                    || is_needs_recheck
                                    || catalog_status == "preview",
                                |d| {
                                    d.child(
                                        div()
                                            .flex()
                                            .gap_1()
                                            .when(item_count > 0, |d| {
                                                d.child(
                                                    div()
                                                        .px_1p5()
                                                        .ml_1()
                                                        .min_w_4()
                                                        .text_center()
                                                        .line_height(css(16.))
                                                        .rounded_full()
                                                        .text_size(css(10.))
                                                        .text_color(rgb(0xffffff))
                                                        .bg(rgb(0x2563eb))
                                                        .child(item_count.to_string()),
                                                )
                                            })
                                            .when(absent, |d| d.child(badge("欠席", rgb(DANGER))))
                                            .when(is_needs_recheck, |d| {
                                                d.child(badge("要再確認", rgb(WARNING)))
                                            })
                                            .when(catalog_status == "preview", |d| {
                                                d.child(badge("予告", rgb(WARNING)))
                                            }),
                                    )
                                },
                            ),
                    )
                    .child(
                        div().w(css(widths[5] - 16.)).flex_none().child(
                            if selected
                                && this
                                    .circle_genre_input
                                    .read(cx)
                                    .focus_handle(cx)
                                    .is_focused(window)
                            {
                                this.circle_genre_input.clone().into_any_element()
                            } else {
                                filter_menu(
                                    format!("row-genre-{circle_idx}"),
                                    if genre.is_empty() {
                                        "未設定".into()
                                    } else {
                                        genre
                                    },
                                    CIRCLE_GENRES
                                        .into_iter()
                                        .map(|g| {
                                            if g.is_empty() {
                                                "未設定".to_owned()
                                            } else {
                                                g.to_owned()
                                            }
                                        })
                                        .collect(),
                                    window,
                                    cx,
                                    move |this, i, cx| {
                                        let value = CIRCLE_GENRES[i];
                                        if let Err(e) =
                                            this.state.set_circle_genre(circle_idx, value)
                                        {
                                            this.state.set_error(e.to_string());
                                        } else if this.state.selected_circle_index
                                            == Some(circle_idx)
                                        {
                                            this.circle_genre_input
                                                .update(cx, |input, cx| input.set_text(value, cx));
                                        }
                                        if this.state.dirty {
                                            this.schedule_autosave(cx);
                                        }
                                    },
                                )
                                .into_any_element()
                            },
                        ),
                    )
                    .child(div().w(css(widths[6] - 16.)).flex_none().child(cell(
                        4,
                        "circle-twitter",
                        grid::primary_link(circle),
                        this.circle_extra.link.clone(),
                        cx,
                    )))
                    .child(div().w(css(widths[7] - 16.)).flex_none().child(cell(
                        5,
                        "circle-pen",
                        penname,
                        this.circle_penname_input.clone(),
                        cx,
                    )))
                    .child(div().w(css(widths[8] - 16.)).flex_none().child(cell(
                        6,
                        "circle-memo",
                        memo_preview,
                        this.circle_memo_input.clone(),
                        cx,
                    )))
                    .child(div().w(css(widths[9] - 16.)).flex_none().child(cell(
                        7,
                        "circle-tags",
                        grid::item_tags(circle),
                        this.circle_extra.tags.clone(),
                        cx,
                    )))
                    .child(
                        // 優先度色ボタン（クリックでドロップダウン表示・1〜4キーで即選択）
                        div()
                            .id(("row-prio-btn", circle_idx))
                            .w(css(widths[10] - 16.))
                            .relative()
                            .child(
                                gpui::canvas(
                                    move |bounds, _, _| {
                                        measured.set(Some((
                                            // 16px のスウォッチはホバーで中央から125%に拡大。
                                            f32::from(bounds.left()) - 2. * unit,
                                            f32::from(bounds.center().y) + (10. + 4.) * unit,
                                        )));
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            )
                            .flex_none()
                            .py(css(3.0))
                            .when(!absent, |d| {
                                d.cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |app, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            app.open_context_menu(
                                                (ev.position.x.into(), ev.position.y.into()),
                                                vec![ContextMenuItem {
                                                    label: "未設定に戻す".into(),
                                                    action: ContextMenuAction::CircleClearPriority(
                                                        circle_idx,
                                                    ),
                                                    danger: false,
                                                }],
                                                cx,
                                            );
                                        }),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.select_circle_index(circle_idx, cx);
                                            let (x, y) =
                                                priority_anchor.get().unwrap_or_else(|| {
                                                    (
                                                        f32::from(ev.position.x),
                                                        f32::from(ev.position.y),
                                                    )
                                                });
                                            this.open_priority_dropdown(circle_idx, (x, y), cx);
                                        }),
                                    )
                            })
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .flex_none()
                            .child(
                                div().size(css(16.)).relative().flex_none().child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .rounded_full()
                                        .border_2()
                                        .border_color(rgb(theme.ink))
                                        .bg(swatch_bg)
                                        .hover(|d| d.inset(css(-2.))),
                                ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(gpui::rems(0.7))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme.ink))
                                    .whitespace_nowrap()
                                    .child(priority_label),
                            ),
                    )
                    .child(
                        // ワンクリック購入状態切替（配下頒布物も連動＋自動保存）
                        div()
                            .id(("circle-status-btn", circle_idx))
                            .w(css(widths[11] - 16.))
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
                                    .py(css(2.0))
                                    .line_height(css(16.))
                                    .rounded_md()
                                    .border_2()
                                    .border_color(rgb(status_style.foreground))
                                    .bg(rgb(status_style.background))
                                    .text_color(rgb(status_style.foreground))
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .flex()
                                    .justify_center()
                                    .child(format!(
                                        "{} {}",
                                        ["○", "✓", "✗", "−"][status.code() as usize],
                                        status.label()
                                    )),
                            ),
                    )
                    .child(
                        // お気に入り★トグル
                        div()
                            .id(("row-fav-btn", circle_idx))
                            .w(css(20.))
                            .flex_none()
                            .h(css(26.0))
                            .rounded_sm()
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_base()
                            .line_height(gpui::rems(1.))
                            .text_color(rgb(if favorite { 0xf59e0b } else { theme.secondary }))
                            .hover(|s| s.text_color(rgb(0xfbbf24)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_favorite(circle_idx, cx);
                            }))
                            .child(if favorite { "★" } else { "☆" }),
                    )
                    .into_any_element(),
            );
        }
        div()
            .relative()
            .w_full()
            .h(css(total_height))
            .child(
                gpui::canvas(
                    move |bounds, _, _| {
                        // 折り畳み・折り返し後も表の先頭をペイン内の座標で保持する。
                        body_top.set(bounds.top() - scroll.bounds().top() - scroll.offset().y);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .children(rows)
            .into_any_element()
    };
    let horizontal = window.use_keyed_state("circle-columns-scroll", cx, |_, _| {
        gpui::ScrollHandle::new()
    });
    let horizontal = horizontal.read(cx).clone();
    let table = grid::table(cx)
        .id("circle-table-scroll")
        .track_scroll(&horizontal)
        .flex_none()
        .w_full()
        .overflow_x_scroll()
        .child(
            div()
                .w(css(widths.iter().sum::<f32>() + 36.))
                .flex()
                .flex_col()
                .child(header)
                .child(body),
        );
    div()
        .size_full()
        .id("circle-pane-scroll")
        .overflow_y_scroll()
        .track_scroll(&app.circle_scroll)
        .child(
            controls
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .w_full()
                        .child(table)
                        .child(crate::scrollbar::horizontal(horizontal)),
                )
                .when_some(
                    app.state
                        .selected_circle_index
                        .filter(|_| app.state.confirm_delete_circle),
                    |d, circle_idx| {
                        d.child(
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    btn_danger("btn-confirm-del-c", "本当に削除")
                                        .px_2()
                                        .py(css(2.0))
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
                                        .py(css(2.0))
                                        .text_xs()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.confirm_delete_circle = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                    },
                ),
        )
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

#[derive(Clone)]
struct ItemDrag {
    circle: usize,
    index: usize,
    label: String,
}

impl gpui::Render for ItemDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .bg(rgb(BG_ELEVATED))
            .text_color(rgb(TEXT_PRIMARY))
            .child(self.label.clone())
    }
}

/// 展開した行だけを仮想リストに挿入する。閉じても一覧のスクロールハンドルは維持する。
fn item_panel_row(
    app: &mut EventAutoPinApp,
    circle_idx: usize,
    row: usize,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> gpui::AnyElement {
    let Some(loaded) = app.state.current_event.as_ref() else {
        return div().into_any_element();
    };
    let Some(circle) = loaded.document.circles().get(circle_idx) else {
        return div().into_any_element();
    };
    let total = circle.item_count();
    let item = row
        .checked_sub(1)
        .filter(|&i| i < total)
        .and_then(|i| circle.items().nth(i));
    let rule = item_rule(window);
    let base = div()
        .px_4()
        .h(css(if row == 0 {
            ITEM_HEADER
        } else if row > total.max(1) {
            ITEM_FOOTER
        } else {
            item.as_ref().map_or(ITEM_CONTENT + 3. * rule, |i| {
                item_height(i.raw(), &loaded.entry.dir, rule)
            })
        }))
        .flex_none()
        .w_full()
        .flex()
        .items_center()
        .bg(rgb(
            if crate::theme::scheme() == eap_core::row_theme::Scheme::Light {
                0xf1f3f5
            } else {
                0x0e1421
            },
        ))
        .text_xs();
    if row == 0 {
        return base
            .pt_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .bg(rgb(BG_ELEVATED))
                    .text_color(rgb(TEXT_MUTED))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .line_height(css(16.))
                    .border_b_1()
                    .border_color(rgb(BORDER_STRONG))
                    .py(css(6.))
                    .children(
                        [
                            ("", 32.),
                            ("画像", 44.),
                            ("アイテム名", 184.),
                            ("単価", 90.),
                            ("メモ", 184.),
                            ("分類", 117.),
                            ("チェック", 100.),
                            ("感想", 38.),
                            ("", 60.),
                        ]
                        .into_iter()
                        .map(|(text, w)| div().w(css(w)).px_2().child(text)),
                    ),
            )
            .into_any_element();
    }
    if row > total.max(1) {
        return base
            .child(btn("btn-add-item", "+ アイテム追加").py_1().bg(rgb(0x364153)).text_color(rgb(TEXT_SECONDARY)).on_click(cx.listener(
                move |this, _, window, cx| {
                    let Some(circle) = this.state.current_event.as_mut()
                        .and_then(|ev| ev.document.circles_mut().get_mut(circle_idx)) else { return; };
                    let mut items = circle.array("items").cloned().unwrap_or_default();
                    let index = items.len();
                    items.push(serde_json::json!({"name":"","price":null,"type":"","description":"","checked":0}));
                    circle.set("items", items);
                    this.state.dirty = true;
                    this.select_circle_index(circle_idx, cx);
                    this.state.selected_item_index = Some(index);
                    this.sync_item_inputs(cx);
                    grid::focus(&this.item_edit_name, window, cx);
                    this.schedule_autosave(cx);
                    cx.notify();
                },
            )))
            .into_any_element();
    }
    let idx = row - 1;
    let Some(item) = item else {
        return base
            .text_color(rgb(0x9ca3af))
            .text_sm()
            .child(div().w(css(849.)).text_center().child("アイテムなし"))
            .into_any_element();
    };
    let name = item.name().to_owned();
    let price = item.price().map(|p| p.to_string()).unwrap_or_default();
    let desc = item
        .raw()
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let category = item
        .raw()
        .get("type")
        .or_else(|| item.raw().get("genre"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let status = circle.item_status(&item);
    let item_ink = check_ink(status.code());
    let path = item
        .raw()
        .get("image")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(|v| loaded.entry.dir.join(v))
        .filter(|p| p.is_file());
    let known = app.state.known_purchased_items(circle_idx).contains(&idx);
    let selected = app.state.selected_circle_index == Some(circle_idx)
        && app.state.selected_item_index == Some(idx);
    let edit = |id: &'static str,
                value: String,
                width: f32,
                input: gpui::Entity<crate::text_input::TextInput>,
                cx: &mut Context<EventAutoPinApp>| {
        div().w(css(width)).px_1().child(if selected {
            input.into_any_element()
        } else {
            field_face(if value.is_empty() {
                match id {
                    "edit-item-name" => "アイテム名",
                    "edit-item-price" => "0",
                    _ => "メモ",
                }
                .to_owned()
            } else {
                value.clone()
            })
            .h(css(24. + 2. * rule))
            .px_1p5()
            .py(css(2.))
            .line_height(css(20.))
            .when(value.is_empty(), |d| d.text_color(rgb(TEXT_MUTED)))
            .id((id, idx))
            .cursor(gpui::CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.select_circle_index(circle_idx, cx);
                    this.state.selected_item_index = Some(idx);
                    this.sync_item_inputs(cx);
                    grid::focus(&input, window, cx);
                }),
            )
            .into_any_element()
        })
    };
    let image = if let Some(path) = path {
        let decoded = app.request_image(&path, 96, cx);
        let title = name.clone();
        div()
            .id(("item-picture", idx))
            .cursor_pointer()
            .size(css(ITEM_THUMB))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_single_image_viewer(title.clone(), path.clone(), cx)
            }))
            .when_some(decoded, |d, image| {
                d.child(
                    img(image.render)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover)
                        .rounded(css(4.)),
                )
            })
            .into_any_element()
    } else {
        div()
            .id(("select-item-image", idx))
            .cursor_pointer()
            .on_click(cx.listener(move |app, _, _, cx| {
                crate::image_paste::pick_item(app, circle_idx, idx, cx)
            }))
            .text_color(rgb(TEXT_MUTED))
            .text_size(gpui::rems(0.65))
            .child("選択")
            .into_any_element()
    };
    base.id(("item-row", idx))
        .relative()
        .child(
            div()
                .absolute()
                .left_4()
                .bottom_0()
                .w(css(849.))
                .h(px(1.))
                .bg(rgb(TEXT_PRIMARY).opacity(0.05)),
        )
        .when(known, |d| {
            d.bg(rgb(0x142c22)).child(
                div()
                    .absolute()
                    .left_4()
                    .top_0()
                    .bottom_0()
                    .w(css(3.))
                    .bg(rgb(0x2e7d32)),
            )
        })
        .on_drop(cx.listener(move |this, drag: &ItemDrag, _, cx| {
            if drag.circle != circle_idx {
                return;
            }
            let mut current = drag.index;
            while current != idx {
                let up = idx < current;
                if let Err(e) = this.state.move_item(circle_idx, current, up) {
                    this.state.set_error(e.to_string());
                    break;
                }
                current = if up { current - 1 } else { current + 1 };
            }
            this.schedule_autosave(cx);
            cx.notify();
        }))
        .child(
            div()
                .id(("item-handle", idx))
                .w(css(32.))
                .px_1()
                .text_center()
                .text_size(css(14.))
                .cursor_pointer()
                .text_color(rgb(TEXT_MUTED))
                .child("⠿")
                .on_drag(
                    ItemDrag {
                        circle: circle_idx,
                        index: idx,
                        label: name.clone(),
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                ),
        )
        .child(div().w(css(44.)).flex().justify_center().child(image))
        .child(edit(
            "edit-item-name",
            name,
            184.,
            app.item_edit_name.clone(),
            cx,
        ))
        .child(edit(
            "edit-item-price",
            price,
            90.,
            app.item_edit_price.clone(),
            cx,
        ))
        .child(edit(
            "edit-item-desc",
            desc,
            184.,
            app.item_edit_description.clone(),
            cx,
        ))
        .child(div().w(css(117.)).px_1().child({
            let mut options = vec!["分類なし".to_owned()];
            options.extend(ITEM_CATEGORIES.map(str::to_owned));
            filter_menu(
                format!("item-category-{circle_idx}-{idx}"),
                if category.is_empty() {
                    "分類なし".into()
                } else {
                    category
                },
                options,
                window,
                cx,
                move |this, i, cx| {
                    if this.state.selected_circle_index != Some(circle_idx)
                        || this.state.selected_item_index != Some(idx)
                    {
                        this.select_circle_index(circle_idx, cx);
                        this.state.selected_item_index = Some(idx);
                        this.sync_item_inputs(cx);
                    }
                    let value = i
                        .checked_sub(1)
                        .and_then(|i| ITEM_CATEGORIES.get(i))
                        .copied()
                        .unwrap_or("");
                    this.item_edit_type
                        .update(cx, |input, cx| input.set_text(value, cx));
                    this.apply_item_edit(cx);
                    this.schedule_autosave(cx);
                },
            )
        }))
        .child(
            div()
                .id(("item-check", idx))
                .px_1()
                .h_full()
                .flex()
                .items_center()
                .bg(rgb(item_ink).opacity(if status.code() == 0 { 0. } else { 0.12 }))
                .w(css(100.))
                .cursor_pointer()
                .child(
                    div()
                        .min_w(css(70.))
                        .px_1p5()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .border_2()
                        .rounded_md()
                        .py(css(2.))
                        .text_center()
                        .border_color(rgb(item_ink))
                        .text_color(rgb(item_ink))
                        .line_height(css(12. * 20. / 14.))
                        .child(format!(
                            "{} {}",
                            ["○", "✓", "✗", "−"][status.code() as usize],
                            status.label()
                        )),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    match this.state.cycle_item_status(circle_idx, idx) {
                        Ok(_) => this.schedule_autosave(cx),
                        Err(e) => this.state.set_error(e.to_string()),
                    }
                    cx.notify();
                })),
        )
        .child(
            btn(("review", idx), "📝")
                .bg(rgb(0x581c87).opacity(0.3))
                .border_color(rgb(0x7e22ce).opacity(0.5))
                .mx_1()
                .w(css(30.))
                .border_1()
                .text_xs()
                .line_height(css(16.))
                .px_1()
                .py(css(2.))
                .on_click(
                    cx.listener(move |this, _, _, cx| this.open_item_review(circle_idx, idx, cx)),
                ),
        )
        .child(
            btn_danger(("delete-item", idx), "削除")
                .mx_1()
                .border_1()
                .line_height(css(16.))
                .bg(rgb(0x7f1d1d).opacity(0.3))
                .border_color(rgb(0xb91c1c).opacity(0.5))
                .text_color(rgb(0xf87171))
                .px_2()
                .py(css(2.))
                .text_xs()
                .on_click(cx.listener(move |this, _, _, cx| {
                    match this.state.delete_item(circle_idx, idx) {
                        Ok(()) => {
                            this.sync_item_inputs(cx);
                            this.schedule_autosave(cx);
                        }
                        Err(e) => this.state.set_error(e.to_string()),
                    }
                    cx.notify();
                })),
        )
        .into_any_element()
}
