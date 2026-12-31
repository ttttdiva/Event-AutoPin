//! スクロール領域のレイアウト確定後に、実際の表示範囲と移動量からつまみを描く。
use crate::app::EventAutoPinApp;
use crate::theme::rgb;
use gpui::{
    Bounds, Context, ElementId, HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, ScrollHandle, canvas, fill, point, prelude::*, px, size,
};
use std::cell::Cell;
use std::panic::Location;

/// 対象のスクロール領域の後、モーダルより前に配置する。
#[track_caller]
pub fn render(
    handle: ScrollHandle,
    _cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement + use<> {
    bar(handle, None, false)
}

/// 画像の表示範囲は中央寄せ・カーソル基準ズームのため手動で求める。
#[track_caller]
pub fn viewer(handle: ScrollHandle, max: Pixels) -> impl IntoElement + use<> {
    bar(handle, Some(max), true)
}

#[track_caller]
pub fn circles(handle: ScrollHandle) -> impl IntoElement + use<> {
    bar(handle, None, true)
}

#[track_caller]
fn bar(
    handle: ScrollHandle,
    image_limit: Option<Pixels>,
    use_container: bool,
) -> impl IntoElement + use<> {
    let key = ElementId::CodeLocation(*Location::caller());
    canvas(
        move |bounds, window, cx| {
            let area = if use_container {
                bounds
            } else {
                handle.bounds()
            };
            let height = area.size.height;
            let max = image_limit.unwrap_or_else(|| handle.max_offset().y);
            if max <= px(0.) || height <= px(20.) || area.size.width < px(16.) {
                return None;
            }
            let track = Bounds::new(
                point(area.right() - px(16.), area.top()),
                size(px(16.), height),
            );
            let hit = window.insert_hitbox(track, HitboxBehavior::BlockMouseExceptScroll);
            let drag = window.use_keyed_state(key, cx, |_, _| Cell::new(None::<Pixels>));
            let end = px(17.).min(height / 6.);
            let rail = height - end * 2.;
            let length = (rail * (height / (height + max))).max(px(20.));
            let travel = rail - length;
            if travel <= px(0.) {
                return None;
            }
            let top = track.top() + end + travel * (-handle.offset().y / max).clamp(0., 1.);
            let thumb = Bounds::new(point(track.left() + px(3.), top), size(px(10.), length));
            Some((handle, hit, drag, track, thumb, travel, max, end))
        },
        move |_, state, window, cx| {
            let Some((handle, hit, drag, track, thumb, travel, max, end)) = state else {
                return;
            };
            let active = hit.is_hovered(window) || drag.read(cx).get().is_some();
            window.paint_quad(fill(track, rgb(0x2c2c2c)));
            window.paint_quad(
                fill(thumb, rgb(if active { 0xbcbcbc } else { 0x9f9f9f })).corner_radii(px(5.)),
            );
            for row in 0..4 {
                let dy = px(row as f32);
                let left = track.left() + px(7.) - dy;
                for y in [
                    track.top() + end / 2. - px(2.) + dy,
                    track.bottom() - end / 2. + px(1.) - dy,
                ] {
                    window.paint_quad(fill(
                        Bounds::new(point(left, y), size(px(2.) + dy * 2., px(1.))),
                        rgb(0x9f9f9f),
                    ));
                }
            }
            let pressed = drag.clone();
            let page = handle.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.bubble() || event.button != MouseButton::Left || !hit.is_hovered(window) {
                    return;
                }
                let y = event.position.y;
                if y >= thumb.top() && y <= thumb.bottom() {
                    pressed.read(cx).set(Some(y - thumb.top()));
                } else {
                    let mut offset = page.offset();
                    let step = if y < track.top() + end {
                        px(40.)
                    } else if y > track.bottom() - end {
                        -px(40.)
                    } else if y < thumb.top() {
                        track.size.height
                    } else {
                        -track.size.height
                    };
                    offset.y = (offset.y + step).clamp(-max, px(0.));
                    page.set_offset(offset);
                }
                window.refresh();
                cx.stop_propagation();
            });
            let moving = drag.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                let Some(grab) = moving.read(cx).get() else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    moving.read(cx).set(None);
                    return;
                }
                let fraction =
                    ((event.position.y - track.top() - end - grab) / travel).clamp(0., 1.);
                handle.set_offset(point(handle.offset().x, -max * fraction));
                window.refresh();
                cx.stop_propagation();
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture()
                    && event.button == MouseButton::Left
                    && drag.read(cx).take().is_some()
                {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .inset_0()
}
