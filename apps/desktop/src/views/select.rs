//! 旧 numeric-select.ts の単一選択。欄の実測値・マウス座標はすべてウィンドウ座標。
use crate::app::{
    CircleNext, CirclePrev, CloseOverlay, EventAutoPinApp, FocusNext, FocusPrev, ToggleCircleExpand,
};
use crate::theme::{BG_ELEVATED, BORDER_STRONG, TEXT_PRIMARY, rgb};
use gpui::{
    Bounds, Context, Div, FocusHandle, Pixels, ScrollHandle, Size, Stateful, Window, div,
    prelude::*, px, rems,
};
use std::{cell::Cell, rc::Rc, time::Instant};

type Choose = Rc<dyn Fn(&mut EventAutoPinApp, usize, &mut Context<EventAutoPinApp>)>;

pub(crate) struct Popup {
    rect: Bounds<Pixels>,
    viewport: Size<Pixels>,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    labels: Rc<Vec<String>>,
    active: usize,
    choose: Choose,
    scroll: ScrollHandle,
    search: String,
    typed: Instant,
}

pub(crate) fn arrow() -> Div {
    div()
        .flex_none()
        .font_family("Segoe MDL2 Assets")
        .text_size(rems(0.55))
        .text_center()
        .child("\u{e70d}")
}

pub(crate) fn field(
    field: Stateful<Div>,
    labels: Vec<String>,
    selected: usize,
    cx: &mut Context<EventAutoPinApp>,
    choose: impl Fn(&mut EventAutoPinApp, usize, &mut Context<EventAutoPinApp>) + 'static,
) -> Stateful<Div> {
    let rect = Rc::new(Cell::new(None));
    let measure = rect.clone();
    let labels = Rc::new(labels);
    let choose: Choose = Rc::new(choose);
    let change = choose.clone();
    let last = labels.len().saturating_sub(1);
    let open =
        move |app: &mut EventAutoPinApp, window: &mut Window, cx: &mut Context<EventAutoPinApp>| {
            let Some(rect) = rect.get() else { return };
            if labels.is_empty() {
                return;
            }
            let previous = window.focused(cx);
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let scroll = ScrollHandle::new();
            scroll.scroll_to_item(selected.min(last));
            app.select_popup = Some(Popup {
                rect,
                viewport: window.viewport_size(),
                focus,
                previous,
                labels: labels.clone(),
                active: selected.min(last),
                choose: choose.clone(),
                scroll,
                search: String::new(),
                typed: Instant::now(),
            });
            cx.stop_propagation();
            cx.notify();
        };
    let enter = open.clone();
    let key = open.clone();
    let prev = change.clone();
    let next = change.clone();
    field
        .relative()
        .focusable()
        .child(
            gpui::canvas(
                // absolute inset:0 の canvas は入力枠の内側。旧版の
                // getBoundingClientRect は罫線を含む外側を返す。
                move |bounds, window, _| {
                    measure.set(Some(bounds.dilate(crate::theme::css_border(window))));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .on_click(cx.listener(move |app, _, window, cx| open(app, window, cx)))
        .on_action(
            cx.listener(move |app, _: &ToggleCircleExpand, window, cx| enter(app, window, cx)),
        )
        .on_action(cx.listener(move |app, _: &CirclePrev, _, cx| {
            if selected > 0 {
                prev(app, selected - 1, cx);
                cx.notify();
            }
        }))
        .on_action(cx.listener(move |app, _: &CircleNext, _, cx| {
            if selected < last {
                next(app, selected + 1, cx);
                cx.notify();
            }
        }))
        .on_key_down(
            cx.listener(move |app, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.is_held || ev.keystroke.modifiers.control {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "space" | "f4" => key(app, window, cx),
                    "down" if ev.keystroke.modifiers.alt => key(app, window, cx),
                    "home" if selected > 0 => change(app, 0, cx),
                    "end" if selected < last => change(app, last, cx),
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }),
        )
}

fn close(
    app: &mut EventAutoPinApp,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
    choose: Option<usize>,
) {
    let Some(popup) = app.select_popup.take() else {
        return;
    };
    if let Some(focus) = popup.previous {
        window.focus(&focus, cx);
    }
    if let Some(i) = choose.filter(|&i| i < popup.labels.len()) {
        (popup.choose)(app, i, cx);
    }
    cx.notify();
}
fn key(
    app: &mut EventAutoPinApp,
    key: &str,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) {
    let Some(menu) = &mut app.select_popup else {
        return;
    };
    let last = menu.labels.len() - 1;
    let active = menu.active;
    let index = match key {
        "escape" => return close(app, window, cx, None),
        "space" | "enter" => return close(app, window, cx, Some(active)),
        "up" => active.saturating_sub(1),
        "down" => (active + 1).min(last),
        "home" => 0,
        "end" => last,
        "pageup" => active.saturating_sub(8),
        "pagedown" => (active + 8).min(last),
        s if s.chars().count() == 1 => {
            if last < 10
                && let Ok(digit) = s.parse::<usize>()
            {
                let index = (digit + 9) % 10;
                if index <= last {
                    close(app, window, cx, Some(index));
                }
                return;
            }
            if menu.typed.elapsed().as_secs() >= 1 {
                menu.search.clear();
            }
            menu.typed = Instant::now();
            menu.search.push_str(&s.to_lowercase());
            menu.labels
                .iter()
                .position(|v| v.trim().to_lowercase().starts_with(&menu.search))
                .unwrap_or(active)
        }
        _ => return,
    };
    menu.active = index;
    menu.scroll.scroll_to_item(index);
    cx.notify();
}

/// 旧 numeric-select.ts と同じ順序で上下を決めてから高さを制限する。
/// 両側が狭い場合でも CSS の 4px の余白を確保する。
fn vertical_placement(
    viewport: Pixels,
    top: Pixels,
    bottom: Pixels,
    margin: Pixels,
    natural_height: Pixels,
) -> (bool, Pixels) {
    let below = (viewport - bottom - margin).max(px(0.));
    let above = (top - margin).max(px(0.));
    let initial_height = natural_height.min(viewport / 2.);
    let open_below = initial_height <= below || below >= above;
    let room = if open_below { below } else { above };
    (open_below, (viewport / 2.).min(room).max(px(1.)))
}

pub(crate) fn render(
    menu: &Popup,
    window: &Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement + use<> {
    let margin = window.rem_size() / 4.;
    // 旧版の選択肢は行高20px＋上下4px。行単位の丸めで下端がずれないようにする。
    let scale = window.scale_factor();
    let pitch = f32::from(window.rem_size()) * 1.75 * scale;
    let edge = |i: usize| (pitch * i as f32).round();
    let width = (menu.viewport.width - margin * 2.).max(px(1.));
    let border = crate::theme::css_border(window);
    let (open_below, height) = vertical_placement(
        menu.viewport.height,
        menu.rect.top(),
        menu.rect.bottom(),
        margin,
        px(edge(menu.labels.len()) / scale) + border * 2.,
    );
    let anchor = if open_below {
        gpui::Anchor::TopLeft
    } else {
        gpui::Anchor::BottomLeft
    };
    let position = gpui::point(
        menu.rect.left(),
        if open_below {
            menu.rect.bottom()
        } else {
            menu.rect.top()
        },
    );
    let scroll = menu.scroll.clone();
    let watching = scroll.clone();
    let popup_shadow = || gpui::BoxShadow {
        inset: false,
        color: gpui::rgba(0x00000055).into(),
        offset: gpui::point(px(0.), margin),
        blur_radius: margin * 3.,
        spread_radius: px(0.),
    };
    let list = div()
        .id("numeric-select-popup")
        .occlude()
        .track_focus(&menu.focus)
        .min_w(menu.rect.size.width.min(width))
        .max_w(width)
        .max_h(height)
        .bg(rgb(BG_ELEVATED))
        .border(crate::theme::css_border(window))
        .border_color(rgb(BORDER_STRONG))
        .rounded(rems(0.25))
        .shadow(vec![popup_shadow()])
        // 旧WebViewの :focus-visible は輪郭を外側へ描く。枠の寸法と
        // アンカー位置を変えず、キーボード操作中だけ同じ暗色の輪郭を出す。
        .focus_visible(|style| {
            style.border_color(gpui::rgb(0x101010)).shadow(vec![
                popup_shadow(),
                gpui::BoxShadow {
                    inset: false,
                    color: gpui::rgb(0x101010).into(),
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: margin * 0.375,
                },
            ])
        })
        .text_sm()
        .text_color(rgb(TEXT_PRIMARY))
        .line_height(rems(1.25))
        .whitespace_nowrap()
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .on_mouse_down_out(cx.listener(|app, _, _, cx| {
            app.select_popup = None;
            cx.notify();
        }))
        .on_action(cx.listener(|app, _: &CirclePrev, w, cx| key(app, "up", w, cx)))
        .on_action(cx.listener(|app, _: &CircleNext, w, cx| key(app, "down", w, cx)))
        .on_action(cx.listener(|app, _: &ToggleCircleExpand, w, cx| key(app, "enter", w, cx)))
        .on_action(cx.listener(|app, _: &CloseOverlay, w, cx| key(app, "escape", w, cx)))
        .on_action(cx.listener(|app, _: &FocusNext, w, cx| {
            close(app, w, cx, None);
            cx.propagate();
        }))
        .on_action(cx.listener(|app, _: &FocusPrev, w, cx| {
            close(app, w, cx, None);
            cx.propagate();
        }))
        .on_key_down(cx.listener(|app, ev: &gpui::KeyDownEvent, w, cx| {
            let m = ev.keystroke.modifiers;
            if !ev.is_held && !m.control && !m.alt && !m.platform {
                key(app, &ev.keystroke.key, w, cx);
                cx.stop_propagation();
            }
        }))
        .children(menu.labels.iter().enumerate().map(|(i, label)| {
            div()
                .id(("select-option", i))
                .px(px(
                    (f32::from(window.rem_size()) * scale * 0.5).floor() / scale
                ))
                .h(px((edge(i + 1) - edge(i)) / scale))
                .flex_none()
                .flex()
                .items_center()
                .cursor_pointer()
                .when(i == menu.active, |d| {
                    d.bg(rgb(0x5478a8)).text_color(rgb(0xffffff))
                })
                .hover(|d| d.bg(rgb(0x5478a8)).text_color(rgb(0xffffff)))
                .child(label.clone())
                .on_click(cx.listener(move |app, _, w, cx| {
                    cx.stop_propagation();
                    close(app, w, cx, Some(i));
                }))
        }));
    let app = cx.weak_entity();
    div()
        .absolute()
        .inset_0()
        .child(
            gpui::anchored()
                .anchor(anchor)
                .position(position)
                .snap_to_window_with_margin(margin)
                .child(list),
        )
        .child(crate::scrollbar::render(scroll, cx))
        .child(
            gpui::canvas(
                |_, _, _| {},
                move |_, _, w, _| {
                    w.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, w, cx| {
                        if phase.capture()
                            && (!watching.bounds().contains(&ev.position) || ev.modifiers.control)
                        {
                            let _ = app.update(cx, |app, cx| close(app, w, cx, None));
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
}
impl Popup {
    pub(crate) fn resized(&self, window: &Window) -> bool {
        self.viewport != window.viewport_size()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_popup_prefers_below_when_it_fits() {
        assert_eq!(
            vertical_placement(px(600.), px(350.), px(380.), px(4.), px(200.)),
            (true, px(216.))
        );
    }

    #[test]
    fn legacy_popup_opens_above_when_bottom_margin_would_be_lost() {
        assert_eq!(
            vertical_placement(px(600.), px(360.), px(399.), px(4.), px(200.)),
            (false, px(300.))
        );
    }

    #[test]
    fn legacy_popup_limits_height_to_half_the_viewport_and_available_side() {
        assert_eq!(
            vertical_placement(px(300.), px(95.), px(215.), px(4.), px(500.)),
            (false, px(91.))
        );
    }
}
