//! タブ 3: マップ編集（ピン表示・ピン横ラベル/ホバーカード・クリック詳細・ドラッグ移動・右クリックメニュー・ピン追加モーダル・校正点管理）。

use eap_core::row_theme::{Scheme, priority_option, status_colors};
use gpui::{
    ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ScrollDelta, ScrollEvent, Window, canvas, div, img, point, prelude::*, px, rgb, rgba,
};
use serde_json::Value;

use crate::app::EventAutoPinApp;
use crate::state::{
    ActiveTab, ContextMenuAction, ContextMenuItem, MapCircleFilter, MapMode, MapPinDragState,
};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_OVERLAY_BACKDROP, BG_SELECTED, BG_SURFACE,
    BORDER_STRONG, BORDER_SUBTLE, DANGER, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
    WARNING, badge, btn, btn_danger, choice_chip, priority_color_rgb, status_color,
};

const MAP_INFO_HELP_TEXT: &str = "マップ上のピンをクリックするとサークル情報を表示します。ピンのドラッグで位置調整、右クリックでピン解除・校正点追加・編集画面へ移動できます。マップの空白をダブルクリックすると未配置サークルを選んでピンを追加できます（Ctrl+ホイールで拡大縮小、←/→でマップ切替）。";

/// 優先度値に対応する `map_color_filter` のスロット（0:最優先 15, 1:高 10, 2:中 11, 3:低 5, 4:未設定）。
fn map_color_slot(raw_prio: Option<i64>) -> usize {
    match raw_prio {
        Some(15) => 0,
        Some(10) => 1,
        Some(11) => 2,
        Some(5) => 3,
        _ => 4,
    }
}

fn priority_sort_rank(prio: i64) -> u8 {
    match prio {
        15 => 0,
        10 => 1,
        11 => 2,
        5 => 3,
        _ => 4,
    }
}

fn full_space_label(hall: &str, space: &str) -> String {
    if hall.is_empty() || space.starts_with(hall) {
        space.to_string()
    } else {
        format!("{hall}{space}")
    }
}

fn mouse_to_normalized(
    app: &EventAutoPinApp,
    pos: gpui::Point<gpui::Pixels>,
) -> Option<(f64, f64)> {
    let bounds = app.last_map_bounds.lock().ok().and_then(|g| *g)?;
    let bw: f32 = bounds.size.width.into();
    let bh: f32 = bounds.size.height.into();
    if bw <= 1.0 || bh <= 1.0 {
        return None;
    }
    let rx: f32 = (pos.x - bounds.left()).into();
    let ry: f32 = (pos.y - bounds.top()).into();
    Some((
        f64::from((rx / bw).clamp(0.0, 1.0)),
        f64::from((ry / bh).clamp(0.0, 1.0)),
    ))
}

struct PinRenderItem {
    idx: usize,
    px_norm: f32,
    py_norm: f32,
    full_space: String,
    name: String,
    penname: String,
    prio: i64,
    absent: bool,
    status: eap_core::purchase::PurchaseStatus,
    item_count: usize,
    cut_thumb: Option<crate::image_cache::DecodedImage>,
}

struct CalibrationRenderItem {
    index: usize,
    space: String,
    circle_name: String,
    x: f32,
    y: f32,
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
            .child("イベントを選択してください")
            .into_any_element();
    }

    let active_map = app.state.active_map().cloned();
    let active_map_number = active_map.as_ref().map_or(1, |m| m.map_number);
    let selected_circle_idx = app.state.selected_circle_index;
    let hovered_pin_idx = app.state.map_hovered_pin;
    let dragging_pin = app.state.map_dragging_pin;
    let show_labels = app.state.map_show_pin_labels;

    let selected_circle_label = app
        .state
        .selected_circle()
        .map(|c| format!("[{}] {}", c.space(), c.name()))
        .unwrap_or_else(|| "未選択".into());

    // マップ画像を Rust でデコード
    let decoded_map = active_map
        .as_ref()
        .and_then(|slot| app.request_image(&slot.abs_path, 2048, cx));
    let (base_w, base_h) = decoded_map
        .as_ref()
        .map(|d| (d.decoded_width as f32, d.decoded_height as f32))
        .unwrap_or((900.0, 640.0));
    let fit_scale = (820.0 / base_w.max(1.0))
        .min(620.0 / base_h.max(1.0))
        .min(1.5);
    let disp_w = (base_w * fit_scale * app.state.map_zoom).max(200.0);
    let disp_h = (base_h * fit_scale * app.state.map_zoom).max(200.0);

    // ピン一覧・校正点一覧を収集
    let mut pins_on_map: Vec<PinRenderItem> = Vec::new();
    let mut total_pins_on_map = 0usize;
    let mut cal_points_on_map: Vec<CalibrationRenderItem> = Vec::new();
    let mut total_cal_count = 0usize;

    let pin_snapshots: Vec<_> = if let Some(loaded) = &app.state.current_event {
        if let Some(arr) = loaded.document.event().array("map_calibration_points") {
            total_cal_count = arr.len();
            for (ci, val) in arr.iter().enumerate() {
                let map_num = val.get("map_number").and_then(Value::as_i64).unwrap_or(1);
                if map_num != active_map_number {
                    continue;
                }
                let x = val.get("pin_x").and_then(Value::as_f64).unwrap_or(-1.0);
                let y = val.get("pin_y").and_then(Value::as_f64).unwrap_or(-1.0);
                if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
                    cal_points_on_map.push(CalibrationRenderItem {
                        index: ci,
                        space: val
                            .get("space")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        circle_name: val
                            .get("circle_name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        x: x as f32,
                        y: y as f32,
                    });
                }
            }
        }

        loaded
            .document
            .circles()
            .iter()
            .enumerate()
            .filter_map(|(idx, circle)| {
                let pin = circle.pin()?;
                if circle.map_number().unwrap_or(1) != active_map_number {
                    return None;
                }
                total_pins_on_map += 1;
                let raw_prio = circle.get("priority_color").and_then(Value::as_i64);
                let slot = map_color_slot(raw_prio);
                if !app.state.map_color_filter[slot] {
                    return None;
                }
                let (px_norm, py_norm) = match dragging_pin {
                    Some(d) if d.circle_index == idx => (d.current_x as f32, d.current_y as f32),
                    _ => (pin.x as f32, pin.y as f32),
                };
                Some((
                    idx,
                    px_norm,
                    py_norm,
                    full_space_label(circle.hall(), circle.space()),
                    circle.name().to_string(),
                    circle.penname().to_string(),
                    circle.effective_priority(),
                    circle.is_absent(),
                    circle.status(),
                    circle.item_count(),
                ))
            })
            .collect()
    } else {
        Vec::new()
    };

    for (idx, px_norm, py_norm, full_space, name, penname, prio, absent, status, item_count) in
        pin_snapshots
    {
        let need_thumb = hovered_pin_idx == Some(idx);
        let cut_thumb = if need_thumb {
            app.state
                .circle_cut_path(idx)
                .and_then(|p| app.request_image(&p, 160, cx))
        } else {
            None
        };
        pins_on_map.push(PinRenderItem {
            idx,
            px_norm,
            py_norm,
            full_space,
            name,
            penname,
            prio,
            absent,
            status,
            item_count,
            cut_thumb,
        });
    }

    // 通常ピン → 選択中ピン → ホバー/ドラッグ中ピンの順に描画し、ラベル・ツールチップが常に最前面に出るようにする
    pins_on_map.sort_by_key(|p| {
        if dragging_pin.is_some_and(|d| d.circle_index == p.idx) || hovered_pin_idx == Some(p.idx) {
            2u8
        } else if selected_circle_idx == Some(p.idx) {
            1u8
        } else {
            0u8
        }
    });

    let bounds_slot = app.last_map_bounds.clone();
    let map_scroll = app.map_scroll.clone();
    let pin_add_modal = app.state.map_pin_add_modal;

    let color_filter_defs: [(usize, &'static str, u32); 5] = [
        (0, "最優先", eap_core::row_theme::priority_color(15)),
        (1, "高", eap_core::row_theme::priority_color(10)),
        (2, "中", eap_core::row_theme::priority_color(11)),
        (3, "低", eap_core::row_theme::priority_color(5)),
        (4, "未設定", TEXT_MUTED),
    ];

    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .child(
            // ツールバー（現行の良好なボタン配置を維持し、優先度フィルタ・ラベル表示を追加）
            div()
                .flex_none()
                .px_3()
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
                        .gap_1()
                        .children(app.state.map_slots.iter().enumerate().map(|(i, slot)| {
                            let active = i == app.state.active_map_index;
                            div()
                                .id(("map-tab", i))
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
                                .text_color(rgb(TEXT_PRIMARY))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.active_map_index = i;
                                    this.state.map_hovered_pin = None;
                                    this.state.map_dragging_pin = None;
                                    cx.notify();
                                }))
                                .child(format!("Map #{}", slot.map_number))
                        }))
                        .children(
                            [MapMode::PlacePin, MapMode::SelectPin, MapMode::AddCalibration]
                                .into_iter()
                                .map(|mode| {
                                    let active = app.state.map_mode == mode;
                                    div()
                                        .id(("map-mode", mode as usize))
                                        .px_2()
                                        .py(px(3.0))
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
                                        .font_weight(if active {
                                            gpui::FontWeight::SEMIBOLD
                                        } else {
                                            gpui::FontWeight::NORMAL
                                        })
                                        .bg(if active {
                                            rgb(WARNING)
                                        } else {
                                            rgb(BG_ELEVATED)
                                        })
                                        .text_color(if active {
                                            rgb(0x111111)
                                        } else {
                                            rgb(TEXT_SECONDARY)
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.map_mode = mode;
                                            cx.notify();
                                        }))
                                        .child(mode.label())
                                }),
                        )
                        .child(div().w(px(6.0)))
                        .children(color_filter_defs.into_iter().map(|(slot, label, color)| {
                            let active = app.state.map_color_filter[slot];
                            div()
                                .id(("map-cfilter", slot))
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded_sm()
                                .cursor_pointer()
                                .border_1()
                                .border_color(if active {
                                    rgb(color)
                                } else {
                                    rgb(BORDER_SUBTLE)
                                })
                                .bg(if active {
                                    rgb(color).opacity(0.18)
                                } else {
                                    rgb(BG_ELEVATED)
                                })
                                .opacity(if active { 1.0 } else { 0.4 })
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_xs()
                                .text_color(rgb(TEXT_PRIMARY))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.map_color_filter[slot] =
                                        !this.state.map_color_filter[slot];
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .rounded_full()
                                        .bg(rgb(color)),
                                )
                                .child(label)
                        }))
                        .child(
                            choice_chip("btn-map-pin-labels", "ラベル表示", show_labels).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.state.map_show_pin_labels =
                                        !this.state.map_show_pin_labels;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!(
                                    "対象: {selected_circle_label} | ピン {}/{total_pins_on_map} | 校正点 {total_cal_count}",
                                    pins_on_map.len(),
                                )),
                        )
                        .child(
                            btn("btn-zoom-out", "−")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.map_zoom = (this.state.map_zoom * 0.8).max(0.4);
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{}%", (app.state.map_zoom * 100.0).round() as i32)),
                        )
                        .child(
                            btn("btn-zoom-in", "+")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.map_zoom = (this.state.map_zoom * 1.25).min(4.0);
                                    cx.notify();
                                })),
                        )
                        .child(
                            btn("btn-zoom-reset", "100%")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.map_zoom = 1.0;
                                    this.map_scroll.set_offset(point(px(0.0), px(0.0)));
                                    cx.notify();
                                })),
                        )
                        .when_some(active_map.clone(), |d, slot| {
                            d.child(
                                btn("btn-map-viewer", "拡大ビューア")
                                    .px_2()
                                    .py(px(2.0))
                                    .text_xs()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_single_image_viewer(
                                            format!("Map #{}", slot.map_number),
                                            slot.abs_path.clone(),
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            btn("btn-map-auto-place", "OCRで自動配置")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let job = this.state.enqueue_auto_place(active_map_number);
                                    this.after_enqueue("マップのピン自動配置", job, cx);
                                })),
                        )
                        .child(
                            btn_danger("btn-clear-pin", "ピン解除")
                                .px_2()
                                .py(px(2.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    match this.state.clear_pin_for_selected() {
                                        Ok(()) => {
                                            this.schedule_autosave(cx);
                                            this.state
                                                .set_info("選択サークルのピンを解除しました");
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    // 中央マップキャンバス（スクロール＋Ctrlホイールズーム＋ドラッグ移動）
                    div()
                        .id("map-scroll-area")
                        .flex_1()
                        .h_full()
                        .overflow_scroll()
                        .track_scroll(&map_scroll)
                        .p_4()
                        .bg(rgb(BG_BASE))
                        .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                            if !ev.modifiers.control {
                                return;
                            }
                            cx.stop_propagation();
                            let delta_y = match ev.delta {
                                ScrollDelta::Lines(pt) => pt.y,
                                ScrollDelta::Pixels(pt) => f32::from(pt.y),
                            };
                            let factor = if delta_y > 0.0 { 1.15 } else { 1.0 / 1.15 };
                            this.state.map_zoom = (this.state.map_zoom * factor).clamp(0.4, 4.0);
                            cx.notify();
                        }))
                        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                            if this.state.map_dragging_pin.is_none() {
                                return;
                            }
                            if let Some((nx, ny)) = mouse_to_normalized(this, event.position)
                                && let Some(drag) = &mut this.state.map_dragging_pin
                            {
                                drag.current_x = nx;
                                drag.current_y = ny;
                                cx.notify();
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseUpEvent, _, cx| {
                                let Some(mut drag) = this.state.map_dragging_pin.take() else {
                                    return;
                                };
                                if let Some((nx, ny)) = mouse_to_normalized(this, event.position) {
                                    drag.current_x = nx;
                                    drag.current_y = ny;
                                }
                                let moved = (drag.current_x - drag.start_x)
                                    .hypot(drag.current_y - drag.start_y);
                                if moved > 0.002 {
                                    match this.state.place_pin_for_circle(
                                        drag.circle_index,
                                        drag.current_x,
                                        drag.current_y,
                                    ) {
                                        Ok(()) => {
                                            this.schedule_autosave(cx);
                                            this.state.set_info(format!(
                                                "ピンを移動しました ({:.3}, {:.3})",
                                                drag.current_x, drag.current_y
                                            ));
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                }
                                cx.notify();
                            }),
                        )
                        .child(if active_map.is_none() {
                            div()
                                .p_6()
                                .text_sm()
                                .text_color(rgb(TEXT_MUTED))
                                .child("このイベントにはマップ画像が登録されていません（maps/ に画像を配置してください）")
                                .into_any_element()
                        } else {
                            let cursor_placing = app.state.map_mode != MapMode::SelectPin;
                            div()
                                .id("map-canvas-container")
                                .relative()
                                .w(px(disp_w))
                                .h(px(disp_h))
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(if cursor_placing {
                                    rgb(WARNING)
                                } else {
                                    rgb(BORDER_SUBTLE)
                                })
                                .when(cursor_placing, |d| d.cursor_crosshair())
                                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                    if this.state.map_dragging_pin.is_some() {
                                        return;
                                    }
                                    let Some((nx, ny)) =
                                        mouse_to_normalized(this, event.position())
                                    else {
                                        return;
                                    };
                                    match this.state.map_mode {
                                        MapMode::PlacePin => {
                                            if this.state.selected_circle_index.is_some() {
                                                match this.state.place_pin_for_selected(nx, ny) {
                                                    Ok(()) => {
                                                        this.schedule_autosave(cx);
                                                        this.state.set_info(format!(
                                                            "ピンを配置しました ({nx:.3}, {ny:.3})"
                                                        ));
                                                    }
                                                    Err(e) => this.state.set_error(format!("{e}")),
                                                }
                                            } else {
                                                this.state.map_pin_add_modal = Some((nx, ny));
                                                this.map_pin_add_search_input
                                                    .update(cx, |i, cx| i.clear(cx));
                                            }
                                        }
                                        MapMode::SelectPin => {
                                            if event.click_count() >= 2 {
                                                this.state.map_pin_add_modal = Some((nx, ny));
                                                this.map_pin_add_search_input
                                                    .update(cx, |i, cx| i.clear(cx));
                                            } else if let Some(hit) =
                                                this.state.find_nearest_pin(nx, ny, 0.03)
                                            {
                                                this.select_circle_index(hit, cx);
                                            }
                                        }
                                        MapMode::AddCalibration => {
                                            match this.state.add_calibration_for_selected(nx, ny) {
                                                Ok(()) => {
                                                    this.schedule_autosave(cx);
                                                    this.state.set_info(format!(
                                                        "校正点を登録しました ({nx:.3}, {ny:.3})"
                                                    ));
                                                }
                                                Err(e) => this.state.set_error(format!("{e}")),
                                            }
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child(if let Some(decoded) = decoded_map {
                                    img(decoded.render).size_full().into_any_element()
                                } else {
                                    div()
                                        .size_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_sm()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child("マップ画像をデコード中...")
                                        .into_any_element()
                                })
                                .child(
                                    // 正確な画面座標取得用オーバーレイ canvas
                                    canvas(
                                        move |bounds, _, _| {
                                            if let Ok(mut guard) = bounds_slot.lock() {
                                                *guard = Some(bounds);
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                                // 校正点マーカー
                                .children(cal_points_on_map.iter().map(|cal| {
                                    let left = (cal.x * disp_w) - 7.0;
                                    let top = (cal.y * disp_h) - 7.0;
                                    div()
                                        .id(("cal-marker", cal.index))
                                        .absolute()
                                        .left(px(left))
                                        .top(px(top))
                                        .flex()
                                        .items_center()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .w(px(14.0))
                                                .h(px(14.0))
                                                .rounded_sm()
                                                .bg(rgb(WARNING).opacity(0.9))
                                                .border_1()
                                                .border_color(rgb(0x111111))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_xs()
                                                .text_color(rgb(0x111111))
                                                .child("+"),
                                        )
                                        .child(
                                            div()
                                                .px(px(4.0))
                                                .rounded_sm()
                                                .bg(rgb(0x1f1908).opacity(0.88))
                                                .border_1()
                                                .border_color(rgb(WARNING).opacity(0.7))
                                                .text_xs()
                                                .text_color(rgb(WARNING))
                                                .child(format!("校:{}", cal.space)),
                                        )
                                }))
                                // ピン描画（優先度カラー＋ピン横ラベル＋ホバーカード＋クリック選択＋ドラッグ移動＋右クリックメニュー）
                                .children(pins_on_map.into_iter().map(|pin| {
                                    let idx = pin.idx;
                                    let is_sel = selected_circle_idx == Some(idx);
                                    let is_hovered = hovered_pin_idx == Some(idx);
                                    let is_dragging =
                                        dragging_pin.is_some_and(|d| d.circle_index == idx);
                                    let pin_size = if is_sel || is_dragging {
                                        18.0
                                    } else if is_hovered {
                                        15.0
                                    } else {
                                        11.0
                                    };
                                    let left = (pin.px_norm * disp_w) - pin_size / 2.0;
                                    let top = (pin.py_norm * disp_h) - pin_size / 2.0;
                                    let pin_color = if pin.absent {
                                        rgb(TEXT_MUTED)
                                    } else {
                                        priority_color_rgb(pin.prio)
                                    };
                                    let status_style =
                                        status_colors(pin.status.code(), Scheme::Dark);
                                    let prio_label = priority_option(pin.prio)
                                        .map_or("低", |o| o.label);
                                    let show_side_label = show_labels || is_sel || is_hovered;
                                    let flip_left = pin.px_norm > 0.65;
                                    let flip_below = pin.py_norm < 0.28;
                                    let px_start = f64::from(pin.px_norm);
                                    let py_start = f64::from(pin.py_norm);

                                    div()
                                        .id(("map-pin", idx))
                                        .absolute()
                                        .left(px(left))
                                        .top(px(top))
                                        .cursor_pointer()
                                        .on_hover(cx.listener(move |this, &hovered, _, cx| {
                                            if hovered {
                                                this.state.map_hovered_pin = Some(idx);
                                            } else if this.state.map_hovered_pin == Some(idx) {
                                                this.state.map_hovered_pin = None;
                                            }
                                            cx.notify();
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.select_circle_index(idx, cx);
                                                this.state.map_dragging_pin =
                                                    Some(MapPinDragState {
                                                        circle_index: idx,
                                                        start_x: px_start,
                                                        start_y: py_start,
                                                        current_x: px_start,
                                                        current_y: py_start,
                                                    });
                                                cx.notify();
                                            }),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.select_circle_index(idx, cx);
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(
                                                move |this, event: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.select_circle_index(idx, cx);
                                                    let pos = (
                                                        f32::from(event.position.x),
                                                        f32::from(event.position.y),
                                                    );
                                                    this.open_context_menu(
                                                        pos,
                                                        vec![
                                                            ContextMenuItem {
                                                                label: "校正点に追加".into(),
                                                                action:
                                                                    ContextMenuAction::MapAddCalibrationFromPin(
                                                                        idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: "サークル編集へ移動".into(),
                                                                action:
                                                                    ContextMenuAction::MapJumpToCircle(
                                                                        idx,
                                                                    ),
                                                                danger: false,
                                                            },
                                                            ContextMenuItem {
                                                                label: "ピンを削除".into(),
                                                                action:
                                                                    ContextMenuAction::MapClearPinFor(
                                                                        idx,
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
                                        .gap(px(4.0))
                                        .child(
                                            // ピン本体（優先度カラー＋選択リング＋購入済みドット）
                                            div()
                                                .w(px(pin_size))
                                                .h(px(pin_size))
                                                .flex_none()
                                                .rounded_full()
                                                .bg(if is_sel || is_hovered || is_dragging {
                                                    pin_color
                                                } else {
                                                    pin_color.opacity(0.86)
                                                })
                                                .border_2()
                                                .border_color(if is_sel || is_dragging {
                                                    rgb(0xffffff)
                                                } else {
                                                    rgb(0x0b0d14)
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(
                                                    pin.status
                                                        != eap_core::purchase::PurchaseStatus::NotYet,
                                                    |d| {
                                                        d.child(
                                                            div()
                                                                .w(px(5.0))
                                                                .h(px(5.0))
                                                                .rounded_full()
                                                                .bg(rgb(status_style.background)),
                                                        )
                                                    },
                                                ),
                                        )
                                        // ピン横の常時/選択ラベル（スペース＋サークル名）
                                        .when(show_side_label && !is_hovered, |el| {
                                            el.child(
                                                div()
                                                    .max_w(px(160.0))
                                                    .px(px(5.0))
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(rgb(if is_sel {
                                                        0x1b2948
                                                    } else {
                                                        0x0d1018
                                                    })
                                                    .opacity(0.9))
                                                    .border_1()
                                                    .border_color(if is_sel {
                                                        rgb(ACCENT)
                                                    } else {
                                                        pin_color.opacity(0.75)
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_none()
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::BOLD)
                                                            .text_color(pin_color)
                                                            .child(pin.full_space.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .text_color(rgb(0xffffff))
                                                            .truncate()
                                                            .child(pin.name.clone()),
                                                    ),
                                            )
                                        })
                                        // ホバー時のリッチツールチップ（サークルカット＋スペース＋サークル名＋状態）
                                        .when(is_hovered && !is_dragging, |el| {
                                            el.child(
                                                div()
                                                    .absolute()
                                                    .when(flip_left, |d| d.right(px(22.0)))
                                                    .when(!flip_left, |d| d.left(px(22.0)))
                                                    .when(flip_below, |d| d.top(px(4.0)))
                                                    .when(!flip_below, |d| d.bottom(px(4.0)))
                                                    .w(px(220.0))
                                                    .p_2()
                                                    .rounded_md()
                                                    .bg(rgb(BG_ELEVATED))
                                                    .border_1()
                                                    .border_color(pin_color)
                                                    .flex()
                                                    .gap_2()
                                                    .when_some(pin.cut_thumb, |d, decoded| {
                                                        d.child(
                                                            div()
                                                                .w(px(52.0))
                                                                .h(px(52.0))
                                                                .flex_none()
                                                                .rounded_sm()
                                                                .overflow_hidden()
                                                                .bg(rgb(BG_SURFACE))
                                                                .child(
                                                                    img(decoded.render).size_full(),
                                                                ),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap(px(2.0))
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_weight(
                                                                        gpui::FontWeight::BOLD,
                                                                    )
                                                                    .text_color(pin_color)
                                                                    .truncate()
                                                                    .child(pin.full_space.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_weight(
                                                                        gpui::FontWeight::SEMIBOLD,
                                                                    )
                                                                    .text_color(rgb(TEXT_PRIMARY))
                                                                    .truncate()
                                                                    .child(pin.name.clone()),
                                                            )
                                                            .when(!pin.penname.is_empty(), |d| {
                                                                d.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(rgb(
                                                                            TEXT_SECONDARY,
                                                                        ))
                                                                        .truncate()
                                                                        .child(pin.penname.clone()),
                                                                )
                                                            })
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .flex_wrap()
                                                                    .items_center()
                                                                    .gap(px(4.0))
                                                                    .child(badge(
                                                                        prio_label,
                                                                        pin_color,
                                                                    ))
                                                                    .child(badge(
                                                                        pin.status.label(),
                                                                        status_color(pin.status),
                                                                    ))
                                                                    .when(pin.item_count > 0, |d| {
                                                                        d.child(
                                                                            div()
                                                                                .text_xs()
                                                                                .text_color(rgb(
                                                                                    TEXT_MUTED,
                                                                                ))
                                                                                .child(format!(
                                                                                    "{}品",
                                                                                    pin.item_count
                                                                                )),
                                                                        )
                                                                    }),
                                                            ),
                                                    ),
                                            )
                                        })
                                }))
                                .into_any_element()
                        }),
                )
                .child(render_map_sidebar(
                    app,
                    &cal_points_on_map,
                    disp_w,
                    disp_h,
                    cx,
                )),
        )
        .when_some(pin_add_modal, |el, (nx, ny)| {
            el.child(render_pin_add_modal(app, nx, ny, cx))
        })
        .into_any_element()
}

struct SidebarCircleItem {
    idx: usize,
    full_space: String,
    name: String,
    penname: String,
    prio: i64,
    absent: bool,
    pin_info: Option<(f64, f64, i64)>,
    thumb: Option<crate::image_cache::DecodedImage>,
}

/// 右サイドバー: 上段「サークル情報カード（mapInfoCard）」＋下段「サークル一覧（mapCircleList）」。
fn render_map_sidebar(
    app: &mut EventAutoPinApp,
    cal_points: &[CalibrationRenderItem],
    disp_w: f32,
    disp_h: f32,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let selected_idx = app.state.selected_circle_index;
    let selected_circle = app.state.selected_circle().cloned();
    let selected_cut = selected_idx
        .and_then(|idx| app.state.circle_cut_path(idx))
        .and_then(|p| app.request_image(&p, 220, cx));

    let search_q = app
        .map_circle_search_input
        .read(cx)
        .text()
        .trim()
        .to_lowercase();
    let filter_mode = app.state.map_circle_filter;
    let placing_active = app.state.map_mode == MapMode::PlacePin;

    // サイドバーの件数集計とサークル一覧（優先度順）
    let mut unplaced_total = 0usize;
    let mut placed_total = 0usize;
    let mut sidebar_items: Vec<SidebarCircleItem> = Vec::new();
    let raw_list: Vec<_> = if let Some(loaded) = &app.state.current_event {
        let mut v: Vec<_> = loaded
            .document
            .circles()
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| {
                let name = c.name().trim();
                if name.is_empty() {
                    return None;
                }
                let pin_info = c.pin().map(|p| (p.x, p.y, c.map_number().unwrap_or(1)));
                let placed = pin_info.is_some();
                if placed {
                    placed_total += 1;
                } else {
                    unplaced_total += 1;
                }
                match filter_mode {
                    MapCircleFilter::Unplaced if placed => return None,
                    MapCircleFilter::Placed if !placed => return None,
                    _ => {}
                }
                let full_space = full_space_label(c.hall(), c.space());
                let penname = c.penname().to_string();
                if !search_q.is_empty()
                    && !name.to_lowercase().contains(&search_q)
                    && !full_space.to_lowercase().contains(&search_q)
                    && !penname.to_lowercase().contains(&search_q)
                {
                    return None;
                }
                Some((
                    idx,
                    full_space,
                    name.to_string(),
                    penname,
                    c.effective_priority(),
                    c.is_absent(),
                    pin_info,
                ))
            })
            .collect();
        v.sort_by_key(|item| (priority_sort_rank(item.4), item.0));
        v
    } else {
        Vec::new()
    };

    for (idx, full_space, name, penname, prio, absent, pin_info) in raw_list {
        let thumb = app
            .state
            .circle_cut_path(idx)
            .and_then(|p| app.request_image(&p, 72, cx));
        sidebar_items.push(SidebarCircleItem {
            idx,
            full_space,
            name,
            penname,
            prio,
            absent,
            pin_info,
            thumb,
        });
    }

    div()
        .w(px(304.0))
        .flex_none()
        .h_full()
        .bg(rgb(BG_SURFACE))
        .border_l_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .flex_col()
        .child(
            // 上段: サークル情報カード（mapInfoCard 再現）
            div()
                .flex_none()
                .p_3()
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
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("サークル情報"),
                        )
                        .child(
                            div()
                                .id("map-info-help-trigger")
                                .w(px(20.0))
                                .h(px(20.0))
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
                                    this.toggle_help_popover(MAP_INFO_HELP_TEXT, cx);
                                }))
                                .child("?"),
                        ),
                )
                .child(if let (Some(idx), Some(circle)) = (selected_idx, selected_circle) {
                    let full_space = full_space_label(circle.hall(), circle.space());
                    let prio = circle.effective_priority();
                    let prio_opt = priority_option(prio);
                    let prio_label = prio_opt.map_or("低", |o| o.label);
                    let status = circle.status();
                    let absent = circle.is_absent();
                    let pin = circle.pin();
                    let coord_label = match (pin, circle.map_number()) {
                        (Some(p), Some(m)) => format!("Map #{m} ({:.4}, {:.4})", p.x, p.y),
                        (Some(p), None) => format!("Map #1 ({:.4}, {:.4})", p.x, p.y),
                        _ => "未配置".to_string(),
                    };
                    let memo = circle.text("memo").trim().to_string();
                    let item_count = circle.item_count();

                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .id("map-info-thumb")
                                        .w(px(64.0))
                                        .h(px(64.0))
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
                                            this.open_circle_viewer(idx, 0, cx);
                                        }))
                                        .child(if let Some(d) = selected_cut {
                                            img(d.render).size_full().into_any_element()
                                        } else {
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_MUTED))
                                                .child("画像無")
                                                .into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(gpui::FontWeight::BOLD)
                                                        .text_color(priority_color_rgb(prio))
                                                        .child(if full_space.is_empty() {
                                                            "未設定".to_string()
                                                        } else {
                                                            full_space
                                                        }),
                                                )
                                                .when(absent, |d| {
                                                    d.child(badge("欠席", rgb(DANGER)))
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .truncate()
                                                .child(circle.name().to_string()),
                                        )
                                        .when(!circle.penname().is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_SECONDARY))
                                                    .truncate()
                                                    .child(circle.penname().to_string()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(
                                                    div()
                                                        .id("map-info-prio")
                                                        .cursor_pointer()
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      _,
                                                                      cx| {
                                                                    let x = (f32::from(
                                                                        ev.position.x,
                                                                    ) - 100.0)
                                                                        .max(16.0);
                                                                    let y = f32::from(
                                                                        ev.position.y,
                                                                    ) + 12.0;
                                                                    this.open_priority_dropdown(
                                                                        idx,
                                                                        (x, y),
                                                                        cx,
                                                                    );
                                                                },
                                                            ),
                                                        )
                                                        .child(badge(
                                                            prio_label,
                                                            priority_color_rgb(prio),
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id("map-info-status")
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if this
                                                                    .state
                                                                    .cycle_circle_status_with_items(
                                                                        idx,
                                                                    )
                                                                    .is_some()
                                                                {
                                                                    this.schedule_autosave(cx);
                                                                }
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(badge(
                                                            status.label(),
                                                            status_color(status),
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .child(format!("頒布物 {item_count}件")),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!("座標: {coord_label}")),
                        )
                        .when(!memo.is_empty(), |d| {
                            d.child(
                                div()
                                    .p(px(6.0))
                                    .rounded_sm()
                                    .bg(rgb(BG_ELEVATED))
                                    .text_xs()
                                    .text_color(rgb(TEXT_SECONDARY))
                                    .truncate()
                                    .child(memo),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .when(pin.is_some(), |d| {
                                    d.child(
                                        btn("btn-map-add-cal", "校正点に追加")
                                            .px_2()
                                            .py(px(2.0))
                                            .text_xs()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                match this.state.add_calibration_from_pin(idx) {
                                                    Ok((sp, x, y)) => {
                                                        this.schedule_autosave(cx);
                                                        this.state.set_info(format!(
                                                            "校正点を追加しました: {sp} ({x:.4}, {y:.4})"
                                                        ));
                                                    }
                                                    Err(e) => this.state.set_error(format!("{e}")),
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        btn_danger("btn-map-info-clear", "ピン解除")
                                            .px_2()
                                            .py(px(2.0))
                                            .text_xs()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.state.clear_pin_for_circle(idx).is_ok() {
                                                    this.schedule_autosave(cx);
                                                    this.state.set_info("ピンを解除しました");
                                                }
                                                cx.notify();
                                            })),
                                    )
                                })
                                .child(
                                    btn("btn-map-jump-circles", "サークル編集へ")
                                        .px_2()
                                        .py(px(2.0))
                                        .text_xs()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.select_circle_index(idx, cx);
                                            this.state.expanded_circle_index = Some(idx);
                                            this.switch_tab(ActiveTab::Circles, window, cx);
                                        })),
                                ),
                        )
                        .into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child("マップ上のピンまたは下の一覧からサークルを選択してください")
                        .into_any_element()
                })
                .when(!cal_points.is_empty(), |el| {
                    el.child(
                        div()
                            .pt_1()
                            .border_t_1()
                            .border_color(rgb(BORDER_SUBTLE))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child(format!("このマップの校正点 ({} 件)", cal_points.len())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(4.0))
                                    .children(cal_points.iter().map(|cal| {
                                        let ci = cal.index;
                                        let label = if cal.space.is_empty() {
                                            cal.circle_name.clone()
                                        } else {
                                            cal.space.clone()
                                        };
                                        div()
                                            .id(("cal-chip", ci))
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded_sm()
                                            .bg(rgb(WARNING).opacity(0.15))
                                            .border_1()
                                            .border_color(rgb(WARNING).opacity(0.5))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .text_xs()
                                            .text_color(rgb(WARNING))
                                            .child(label)
                                            .child(
                                                div()
                                                    .id(("cal-del", ci))
                                                    .cursor_pointer()
                                                    .text_color(rgb(DANGER))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if this
                                                            .state
                                                            .remove_calibration_point(ci)
                                                            .is_ok()
                                                        {
                                                            this.schedule_autosave(cx);
                                                            this.state
                                                                .set_info("校正点を削除しました");
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .child("✕"),
                                            )
                                    })),
                            ),
                    )
                }),
        )
        .child(
            // 下段: サークル一覧（検索＋未配置/配置済/全てフィルタ＋クリックでパン/配置モード切替）
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .p_2()
                        .border_b_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child(format!("サークル一覧 ({} 件)", sidebar_items.len())),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(4.0))
                                        .children(MapCircleFilter::ALL.into_iter().map(|mode| {
                                            let count = match mode {
                                                MapCircleFilter::Unplaced => unplaced_total,
                                                MapCircleFilter::Placed => placed_total,
                                                MapCircleFilter::All => {
                                                    unplaced_total + placed_total
                                                }
                                            };
                                            choice_chip(
                                                ("map-list-filter", mode as usize),
                                                format!("{}({count})", mode.label()),
                                                filter_mode == mode,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.state.map_circle_filter = mode;
                                                cx.notify();
                                            }))
                                        })),
                                ),
                        )
                        .child(app.map_circle_search_input.clone()),
                )
                .child(
                    div()
                        .id("map-circle-list-scroll")
                        .flex_1()
                        .overflow_y_scroll()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .when(sidebar_items.is_empty(), |el| {
                            el.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("該当するサークルがありません"),
                            )
                        })
                        .children(sidebar_items.into_iter().map(|item| {
                                let SidebarCircleItem {
                                    idx,
                                    full_space,
                                    name,
                                    penname,
                                    prio,
                                    absent,
                                    pin_info,
                                    thumb,
                                } = item;
                                let is_sel = selected_idx == Some(idx);
                                let is_placing_this = is_sel && placing_active && pin_info.is_none();
                                let pcolor = if absent {
                                    rgb(TEXT_MUTED)
                                } else {
                                    priority_color_rgb(prio)
                                };
                                div()
                                    .id(("map-circle-row", idx))
                                    .px_2()
                                    .py(px(5.0))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(if is_placing_this {
                                        rgb(WARNING).opacity(0.2)
                                    } else if is_sel {
                                        rgb(BG_SELECTED)
                                    } else {
                                        rgb(BG_ELEVATED)
                                    })
                                    .border_1()
                                    .border_color(if is_placing_this {
                                        rgb(WARNING)
                                    } else if is_sel {
                                        rgb(ACCENT)
                                    } else {
                                        rgb(BORDER_SUBTLE)
                                    })
                                    .hover(|s| s.bg(rgb(BG_HOVER)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some((px_x, px_y, map_num)) = pin_info {
                                            // 配置済み → ピンにフォーカス＆対象マップへ切替＆パン
                                            if let Some(slot_idx) = this
                                                .state
                                                .map_slots
                                                .iter()
                                                .position(|s| s.map_number == map_num)
                                            {
                                                this.state.active_map_index = slot_idx;
                                            }
                                            this.select_circle_index(idx, cx);
                                            this.state.map_mode = MapMode::SelectPin;
                                            let vp = this.map_scroll.bounds().size;
                                            let vp_w: f32 = vp.width.into();
                                            let vp_h: f32 = vp.height.into();
                                            let target_x =
                                                -((px_x as f32 * disp_w) - vp_w / 2.0).max(0.0);
                                            let target_y =
                                                -((px_y as f32 * disp_h) - vp_h / 2.0).max(0.0);
                                            this.map_scroll
                                                .set_offset(point(px(target_x), px(target_y)));
                                        } else if this.state.selected_circle_index == Some(idx)
                                            && this.state.map_mode == MapMode::PlacePin
                                        {
                                            // 同じ未配置サークルを再クリック → 配置モード解除
                                            this.state.map_mode = MapMode::SelectPin;
                                        } else {
                                            // 未配置 → 配置モード開始
                                            this.select_circle_index(idx, cx);
                                            this.state.map_mode = MapMode::PlacePin;
                                        }
                                        cx.notify();
                                    }))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(3.0))
                                            .h(px(32.0))
                                            .flex_none()
                                            .rounded_sm()
                                            .bg(pcolor),
                                    )
                                    .child(
                                        div()
                                            .w(px(32.0))
                                            .h(px(32.0))
                                            .flex_none()
                                            .rounded_sm()
                                            .bg(rgb(BG_SURFACE))
                                            .overflow_hidden()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(if let Some(d) = thumb {
                                                img(d.render).size_full().into_any_element()
                                            } else {
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .child("-")
                                                    .into_any_element()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(rgb(TEXT_PRIMARY))
                                                    .truncate()
                                                    .child(format!("{full_space} {name}")),
                                            )
                                            .when(!penname.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_MUTED))
                                                        .truncate()
                                                        .child(penname),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .w(px(8.0))
                                            .h(px(8.0))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(if pin_info.is_some() {
                                                rgb(SUCCESS)
                                            } else if is_placing_this {
                                                rgb(WARNING)
                                            } else {
                                                rgb(BORDER_STRONG)
                                            }),
                                    )
                            },
                        )),
                ),
        )
}

/// マップ上の空き領域ダブルクリック等で開く未配置サークル選択モーダル（showPinAddModal 再現）。
fn render_pin_add_modal(
    app: &mut EventAutoPinApp,
    nx: f64,
    ny: f64,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let q = app
        .map_pin_add_search_input
        .read(cx)
        .text()
        .trim()
        .to_lowercase();
    let unplaced: Vec<(usize, String, String, i64)> = app
        .state
        .current_event
        .as_ref()
        .map(|loaded| {
            let mut v: Vec<_> = loaded
                .document
                .circles()
                .iter()
                .enumerate()
                .filter_map(|(idx, c)| {
                    if c.pin().is_some() || c.name().trim().is_empty() {
                        return None;
                    }
                    let full_space = full_space_label(c.hall(), c.space());
                    let name = c.name().to_string();
                    if !q.is_empty()
                        && !name.to_lowercase().contains(&q)
                        && !full_space.to_lowercase().contains(&q)
                    {
                        return None;
                    }
                    Some((idx, full_space, name, c.effective_priority()))
                })
                .collect();
            v.sort_by_key(|item| (priority_sort_rank(item.3), item.0));
            v.truncate(60);
            v
        })
        .unwrap_or_default();

    div()
        .id("pin-add-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(BG_OVERLAY_BACKDROP << 8 | 0x99))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.state.map_pin_add_modal = None;
                cx.notify();
            }),
        )
        .child(
            div()
                .id("pin-add-modal-panel")
                .w(px(380.0))
                .max_h(px(440.0))
                .p_4()
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("ピンを追加 ({nx:.3}, {ny:.3})")),
                        )
                        .child(
                            btn("btn-close-pin-modal", "✕")
                                .px_2()
                                .py(px(1.0))
                                .text_xs()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.map_pin_add_modal = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(app.map_pin_add_search_input.clone())
                .child(
                    div()
                        .id("pin-add-modal-list")
                        .flex_1()
                        .min_h(px(160.0))
                        .max_h(px(300.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .when(unplaced.is_empty(), |el| {
                            el.child(
                                div()
                                    .p_3()
                                    .text_xs()
                                    .text_color(rgb(TEXT_MUTED))
                                    .child("未配置のサークルがありません"),
                            )
                        })
                        .children(unplaced.into_iter().map(|(idx, full_space, name, prio)| {
                            div()
                                .id(("pin-add-opt", idx))
                                .px_2()
                                .py(px(6.0))
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(BG_SURFACE))
                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                .flex()
                                .items_center()
                                .gap_2()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    match this.state.place_pin_for_circle(idx, nx, ny) {
                                        Ok(()) => {
                                            this.state.map_pin_add_modal = None;
                                            this.select_circle_index(idx, cx);
                                            this.schedule_autosave(cx);
                                            this.state.set_info(format!(
                                                "ピンを配置しました ({nx:.3}, {ny:.3})"
                                            ));
                                        }
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .w(px(8.0))
                                        .h(px(8.0))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(priority_color_rgb(prio)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child(full_space),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .truncate()
                                        .child(name),
                                )
                        })),
                ),
        )
}
