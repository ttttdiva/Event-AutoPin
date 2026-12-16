//! タブ 2: マップ表示・ピン配置・校正点登録・未配置サークル一覧。

use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, Window, canvas, div, img, prelude::*, px,
    rgb,
};

use crate::app::EventAutoPinApp;
use crate::state::MapMode;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_SELECTED, BG_SURFACE, BORDER_SUBTLE, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_danger, btn_primary, status_color,
};

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let Some(loaded) = &app.state.current_event else {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(TEXT_SECONDARY))
            .child("イベントを選択してください")
            .into_any_element();
    };

    let active_map = app.state.active_map().cloned();
    let active_map_number = active_map.as_ref().map_or(1, |m| m.map_number);
    let selected_circle_idx = app.state.selected_circle_index;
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

    // 現在マップ上のピン一覧 & 未配置サークル一覧を収集
    let mut pins_on_map = Vec::new();
    let mut unpinned = Vec::new();
    for (idx, circle) in loaded.document.circles().iter().enumerate() {
        if let Some(pin) = circle.pin() {
            if circle.map_number().unwrap_or(1) == active_map_number {
                pins_on_map.push((
                    idx,
                    pin.x as f32,
                    pin.y as f32,
                    circle.space().to_string(),
                    circle.name().to_string(),
                    circle.status(),
                ));
            }
        } else {
            unpinned.push((idx, circle.space().to_string(), circle.name().to_string()));
        }
    }

    let bounds_slot = app.last_map_bounds.clone();
    let cal_count = loaded
        .document
        .event()
        .array("map_calibration_points")
        .map_or(0, Vec::len);

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            // ツールバー
            div()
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
                        .items_center()
                        .gap_2()
                        .children(app.state.map_slots.iter().enumerate().map(|(i, slot)| {
                            let active = i == app.state.active_map_index;
                            div()
                                .id(("map-tab", i))
                                .px_2()
                                .py_1()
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
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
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
                        ),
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
                                .child(format!(
                                    "対象: {selected_circle_label} | ピン {} | 校正点 {}",
                                    pins_on_map.len(),
                                    cal_count
                                )),
                        )
                        .child(btn("btn-zoom-out", "−").on_click(cx.listener(|this, _, _, cx| {
                            this.state.map_zoom = (this.state.map_zoom * 0.8).max(0.4);
                            cx.notify();
                        })))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{}%", (app.state.map_zoom * 100.0).round() as i32)),
                        )
                        .child(btn("btn-zoom-in", "+").on_click(cx.listener(|this, _, _, cx| {
                            this.state.map_zoom = (this.state.map_zoom * 1.25).min(4.0);
                            cx.notify();
                        })))
                        .child(btn("btn-zoom-reset", "100%").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.state.map_zoom = 1.0;
                                cx.notify();
                            },
                        )))
                        .when_some(active_map.clone(), |d, slot| {
                            d.child(btn("btn-map-viewer", "拡大ビューア").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.open_single_image_viewer(
                                        format!("Map #{}", slot.map_number),
                                        slot.abs_path.clone(),
                                        cx,
                                    );
                                },
                            )))
                        })
                        .child(btn("btn-map-auto-place", "OCRで自動配置").on_click(cx.listener(
                            move |this, _, _, cx| {
                                let job = this.state.enqueue_auto_place(active_map_number);
                                this.after_enqueue("マップのピン自動配置", job, cx);
                            },
                        )))
                        .child(btn_danger("btn-clear-pin", "ピン解除").on_click(cx.listener(
                            |this, _, _, cx| {
                                match this.state.clear_pin_for_selected() {
                                    Ok(()) => this.state.set_info("選択サークルのピンを解除しました"),
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            },
                        ))),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    // 中央マップキャンバス（スクロール可能）
                    div()
                        .id("map-scroll-area")
                        .flex_1()
                        .h_full()
                        .overflow_scroll()
                        .p_4()
                        .bg(rgb(BG_BASE))
                        .child(if active_map.is_none() {
                            div()
                                .p_6()
                                .text_sm()
                                .text_color(rgb(TEXT_MUTED))
                                .child("このイベントにはマップ画像が登録されていません（maps/ に画像を配置してください）")
                                .into_any_element()
                        } else {
                            div()
                                .id("map-canvas-container")
                                .relative()
                                .w(px(disp_w))
                                .h(px(disp_h))
                                .bg(rgb(BG_ELEVATED))
                                .border_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .cursor_crosshair()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                        let bounds = this
                                            .last_map_bounds
                                            .lock()
                                            .ok()
                                            .and_then(|g| *g);
                                        let Some(bounds) = bounds else {
                                            return;
                                        };
                                        let bw: f32 = bounds.size.width.into();
                                        let bh: f32 = bounds.size.height.into();
                                        if bw <= 1.0 || bh <= 1.0 {
                                            return;
                                        }
                                        let rx: f32 = (event.position.x - bounds.left()).into();
                                        let ry: f32 = (event.position.y - bounds.top()).into();
                                        let nx = (rx / bw).clamp(0.0, 1.0) as f64;
                                        let ny = (ry / bh).clamp(0.0, 1.0) as f64;

                                        match this.state.map_mode {
                                            MapMode::PlacePin => {
                                                match this.state.place_pin_for_selected(nx, ny) {
                                                    Ok(()) => this.state.set_info(format!(
                                                        "ピンを配置しました ({nx:.3}, {ny:.3})"
                                                    )),
                                                    Err(e) => this.state.set_error(format!("{e}")),
                                                }
                                            }
                                            MapMode::SelectPin => {
                                                if let Some(hit) =
                                                    this.state.find_nearest_pin(nx, ny, 0.035)
                                                {
                                                    this.select_circle_index(hit, cx);
                                                    this.state.set_info("ピンからサークルを選択しました");
                                                }
                                            }
                                            MapMode::AddCalibration => {
                                                match this.state.add_calibration_for_selected(nx, ny)
                                                {
                                                    Ok(()) => this.state.set_info(format!(
                                                        "校正点を登録しました ({nx:.3}, {ny:.3})"
                                                    )),
                                                    Err(e) => this.state.set_error(format!("{e}")),
                                                }
                                            }
                                        }
                                        cx.notify();
                                    }),
                                )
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
                                .children(pins_on_map.into_iter().map(
                                    |(idx, px_norm, py_norm, space, _name, status)| {
                                        let is_sel = selected_circle_idx == Some(idx);
                                        let left = (px_norm * disp_w) - if is_sel { 9.0 } else { 6.0 };
                                        let top = (py_norm * disp_h) - if is_sel { 9.0 } else { 6.0 };
                                        let size_px = if is_sel { 18.0 } else { 12.0 };
                                        div()
                                            .id(("map-pin", idx))
                                            .absolute()
                                            .left(px(left))
                                            .top(px(top))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .w(px(size_px))
                                                    .h(px(size_px))
                                                    .rounded_full()
                                                    .bg(status_color(status))
                                                    .border_2()
                                                    .border_color(if is_sel {
                                                        rgb(0xffffff)
                                                    } else {
                                                        rgb(0x111111)
                                                    }),
                                            )
                                            .when(is_sel || app.state.map_zoom >= 1.4, |el| {
                                                el.child(
                                                    div()
                                                        .px_1()
                                                        .rounded_sm()
                                                        .bg(rgb(0x11131a).opacity(0.85))
                                                        .text_xs()
                                                        .text_color(rgb(0xffffff))
                                                        .child(space),
                                                )
                                            })
                                    },
                                ))
                                .into_any_element()
                        }),
                )
                .child(
                    // 右サイド: 未配置サークル クイックジャンプ
                    div()
                        .w(px(260.0))
                        .flex_none()
                        .h_full()
                        .bg(rgb(BG_SURFACE))
                        .border_l_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .p_3()
                                .border_b_1()
                                .border_color(rgb(BORDER_SUBTLE))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT_PRIMARY))
                                        .child(format!("ピン未配置 ({} 件)", unpinned.len())),
                                )
                                .child(btn_primary("btn-map-save", "保存").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        match this.state.save_current_event() {
                                            Ok(_) => this.state.set_info("ピン配置を保存しました"),
                                            Err(e) => this.state.set_error(format!("{e}")),
                                        }
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .id("unpinned-scroll")
                                .flex_1()
                                .overflow_y_scroll()
                                .p_2()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(unpinned.into_iter().map(|(idx, space, name)| {
                                    let is_sel = selected_circle_idx == Some(idx);
                                    div()
                                        .id(("unpin-row", idx))
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .bg(if is_sel {
                                            rgb(BG_SELECTED)
                                        } else {
                                            rgb(BG_ELEVATED)
                                        })
                                        .hover(|s| s.bg(rgb(BG_HOVER)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_circle_index(idx, cx);
                                            this.state.map_mode = MapMode::PlacePin;
                                            cx.notify();
                                        }))
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(badge(
                                            if space.is_empty() {
                                                "-".to_string()
                                            } else {
                                                space
                                            },
                                            rgb(ACCENT),
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .overflow_hidden()
                                                .text_xs()
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child(name),
                                        )
                                })),
                        ),
                ),
        )
        .into_any_element()
}
