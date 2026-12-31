//! レイアウト確定後の実測範囲と移動量から縦・横のスクロールバーを描く。
use crate::app::EventAutoPinApp;
use crate::theme::rgb;
use gpui::{
    Bounds, Context, ElementId, HitboxBehavior, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollHandle, canvas, fill, point, prelude::*, px, size,
};
use std::cell::Cell;
use std::panic::Location;

#[track_caller]
pub fn render(
    handle: ScrollHandle,
    _cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement + use<> {
    bar(handle, None, false, false)
}

#[track_caller]
pub fn circles(handle: ScrollHandle) -> impl IntoElement + use<> {
    bar(handle, None, true, false)
}

#[track_caller]
pub fn horizontal(handle: ScrollHandle) -> impl IntoElement + use<> {
    bar(handle, None, false, true)
}

/// 画像は手動で配置するため、もう一方のバーの幅と移動範囲を明示する。
#[track_caller]
pub fn viewer(
    handle: ScrollHandle,
    max: Pixels,
    horizontal: bool,
    inset: Pixels,
) -> impl IntoElement + use<> {
    bar(handle, Some((max, inset)), true, horizontal)
}

#[track_caller]
fn bar(
    handle: ScrollHandle,
    image: Option<(Pixels, Pixels)>,
    container: bool,
    horizontal: bool,
) -> impl IntoElement + use<> {
    let key = ElementId::CodeLocation(*Location::caller());
    // 横向きでも長手方向を y として計算し、描画とマウス入力の境界で入れ替える。
    let axis = move |p: Point<Pixels>| if horizontal { point(p.y, p.x) } else { p };
    let orient = move |r: Bounds<Pixels>| {
        if horizontal {
            Bounds::new(axis(r.origin), size(r.size.height, r.size.width))
        } else {
            r
        }
    };
    canvas(
        move |bounds, window, cx| {
            let area = orient(if container { bounds } else { handle.bounds() });
            let (max, inset) = image.unwrap_or_else(|| (axis(handle.max_offset()).y, px(0.)));
            let height = area.size.height - inset;
            let unit = window.rem_size() / 16.;
            let thickness = unit * 15.;
            if max <= px(0.) || height <= unit * 40. || area.size.width < thickness {
                return None;
            }
            let track = Bounds::new(
                point(area.right() - thickness, area.top()),
                size(thickness, height),
            );
            let end = (unit * 18.).min(height / 6.);
            let rail = height - end * 2.;
            let length = (rail * (height / (height + max))).max(unit * 20.);
            let travel = rail - length;
            if travel <= px(0.) {
                return None;
            }
            let top = track.top() + end + travel * (-axis(handle.offset()).y / max).clamp(0., 1.);
            let thumb = Bounds::new(
                point(track.left() + unit * 3.5, top),
                size(unit * 8., length),
            );
            let hit = window.insert_hitbox(orient(track), HitboxBehavior::BlockMouseExceptScroll);
            let drag = window.use_keyed_state(key, cx, |_, _| Cell::new(None::<Pixels>));
            Some((handle, hit, drag, track, thumb, travel, max, end, unit))
        },
        move |_, state, window, cx| {
            let Some((handle, hit, drag, track, thumb, travel, max, end, unit)) = state else {
                return;
            };
            let active = hit.is_hovered(window) || drag.read(cx).get().is_some();
            let light = crate::theme::scheme() == eap_core::row_theme::Scheme::Light;
            let ink = match (light, active) {
                (true, false) => 0x8b8b8b,
                (true, true) => 0x636363,
                (false, true) => 0xbcbcbc,
                _ => 0x9f9f9f,
            };
            window.paint_quad(fill(
                orient(track),
                rgb(if light { 0xf0f0f0 } else { 0x2c2c2c }),
            ));
            window.paint_quad(fill(orient(thumb), rgb(ink)).corner_radii(unit * 4.));
            for row in 0..6 {
                let dy = unit * row as f32;
                let width = unit * (2. + row as f32 * 1.5);
                let left = track.center().x - width / 2.;
                for y in [
                    track.top() + end / 2. - unit * 3. + dy,
                    track.bottom() - end / 2. + unit * 2. - dy,
                ] {
                    window.paint_quad(fill(
                        orient(Bounds::new(point(left, y), size(width, unit))),
                        rgb(ink),
                    ));
                }
            }
            let pressed = drag.clone();
            let page = handle.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.bubble() || event.button != MouseButton::Left || !hit.is_hovered(window) {
                    return;
                }
                let y = axis(event.position).y;
                if y >= thumb.top() && y <= thumb.bottom() {
                    pressed.read(cx).set(Some(y - thumb.top()));
                } else {
                    let mut offset = axis(page.offset());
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
                    page.set_offset(axis(offset));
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
                    ((axis(event.position).y - track.top() - end - grab) / travel).clamp(0., 1.);
                handle.set_offset(axis(point(axis(handle.offset()).x, -max * fraction)));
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
