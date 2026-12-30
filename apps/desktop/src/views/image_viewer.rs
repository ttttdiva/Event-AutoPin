//! 画像ビューアオーバーレイ（拡大縮小・前後切替・Rust デコード・原寸情報表示）。

use gpui::{
    Context, IntoElement, MouseButton, ScrollDelta, ScrollEvent, div, img, prelude::*, px, rgb,
    rgba,
};

use crate::app::{EventAutoPinApp, ZoomChange};
use crate::theme::{
    BG_ELEVATED, BG_SURFACE, BORDER_STRONG, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, btn,
    btn_danger,
};

pub fn render(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> impl IntoElement {
    let Some(viewer) = app.state.viewer.clone() else {
        return div().into_any_element();
    };
    let Some(current) = viewer.current() else {
        return div().into_any_element();
    };

    let decoded = app.request_image(&current.path, 2400, cx);
    let (w, h, fit_scale, meta_text) = if let Some(d) = &decoded {
        let base_w = d.decoded_width as f32;
        let base_h = d.decoded_height as f32;
        let fit = (960.0 / base_w.max(1.0))
            .min(640.0 / base_h.max(1.0))
            .min(1.0);
        (
            base_w * fit * viewer.zoom,
            base_h * fit * viewer.zoom,
            fit,
            format!("原寸 {}x{}", d.orig_width, d.orig_height),
        )
    } else {
        (480.0, 360.0, 1.0, "デコード中...".to_string())
    };
    let toggle_zoom_target = if (viewer.zoom - 1.0).abs() < 0.08 {
        (1.0 / fit_scale.max(0.25)).clamp(1.75, 4.0)
    } else {
        1.0
    };
    let total = viewer.images.len();
    let idx_disp = viewer.current_index + 1;
    // サークルの画像は、端で前後のサークルへ移れる。それ以外は一覧が 2 枚以上のときだけ。
    let can_step = total > 1 || viewer.circle().is_some();
    let scroll = app.viewer_scroll.clone();

    div()
        .id("image-viewer-overlay")
        .absolute()
        .inset_0()
        .bg(rgba(0x06080ee0))
        .p_6()
        .flex()
        .flex_col()
        .gap_3()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.state.close_viewer();
                cx.notify();
            }),
        )
        .child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(BG_SURFACE))
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    // 題名が長くても、右の操作ボタン（閉じる）を押し出さない。題名だけを省略表示する。
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .min_w_0()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .truncate()
                                .child(format!("{} — {}", viewer.title, current.label)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(format!("{idx_disp} / {total} | {meta_text}")),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(can_step, |d| {
                            d.child(
                                btn("btn-v-prev", "← 前へ").on_click(
                                    cx.listener(|this, _, _, cx| this.viewer_step(-1, cx)),
                                ),
                            )
                            .child(
                                btn("btn-v-next", "次へ →").on_click(
                                    cx.listener(|this, _, _, cx| this.viewer_step(1, cx)),
                                ),
                            )
                        })
                        .child(btn("btn-v-zoom-out", "−").on_click(
                            cx.listener(|this, _, _, cx| this.zoom_viewer(ZoomChange::Out, cx)),
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("{}%", (viewer.zoom * 100.0).round() as i32)),
                        )
                        .child(btn("btn-v-zoom-in", "+").on_click(
                            cx.listener(|this, _, _, cx| this.zoom_viewer(ZoomChange::In, cx)),
                        ))
                        .child(btn("btn-v-zoom-reset", "100%").on_click(
                            cx.listener(|this, _, _, cx| this.zoom_viewer(ZoomChange::Reset, cx)),
                        ))
                        .child(
                            btn_danger("btn-v-close", "閉じる (Esc)").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.state.close_viewer();
                                    cx.notify();
                                },
                            )),
                        ),
                ),
        )
        .child(
            div()
                .id("image-viewer-body")
                .flex_1()
                .overflow_scroll()
                .track_scroll(&scroll)
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.close_viewer();
                        cx.notify();
                    }),
                )
                .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                    if !ev.modifiers.control {
                        return;
                    }
                    cx.stop_propagation();
                    let delta_y = match ev.delta {
                        ScrollDelta::Lines(pt) => pt.y,
                        ScrollDelta::Pixels(pt) => f32::from(pt.y),
                    };
                    if let Some(v) = &mut this.state.viewer {
                        let factor = if delta_y > 0.0 { 1.15 } else { 1.0 / 1.15 };
                        v.zoom = (v.zoom * factor).clamp(0.25, 6.0);
                        cx.notify();
                    }
                }))
                .child(if let Some(d) = decoded {
                    div()
                        .id("image-viewer-img-box")
                        .w(px(w))
                        .h(px(h))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(v) = &mut this.state.viewer {
                                v.zoom = toggle_zoom_target;
                                cx.notify();
                            }
                        }))
                        .child(img(d.render).size_full())
                        .into_any_element()
                } else {
                    div()
                        .text_sm()
                        .text_color(rgb(TEXT_MUTED))
                        .child("Rust 側で画像をデコードしています...")
                        .into_any_element()
                }),
        )
        .into_any_element()
}
