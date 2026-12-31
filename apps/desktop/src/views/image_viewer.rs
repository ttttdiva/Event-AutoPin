//! 旧版 showImageModal と同じ、一覧を背後に残したまま開く画像表示。
use crate::theme::rgb;
use crate::{
    app::EventAutoPinApp,
    catalog_ui::{CatalogImage, DETAIL},
    features::adjacent_image,
    state::{ActiveTab, AppState, ViewerImage},
};
use gpui::{
    ClickEvent, Context, IntoElement, ScrollDelta, ScrollEvent, Window, div, img, point,
    prelude::*, px, rgba,
};

// 旧版 catalogImagePathsForCircle と同じく、item_images と各頒布物の
// image を続けて送る。先頭に挿入されるサークルカットのみ単体で開く。
fn catalogs(state: &AppState, circle: usize, images: &[ViewerImage]) -> std::ops::Range<usize> {
    let cut = state.current_event.as_ref().and_then(|loaded| {
        let row = loaded.document.circles().get(circle)?;
        let name = row.text("circle_cut_filename");
        (!name.is_empty()).then(|| loaded.entry.dir.join(name))
    });
    let start = usize::from(
        images
            .first()
            .is_some_and(|i| Some(&i.path) == cut.as_ref()),
    );
    start..images.len()
}
pub fn navigate(app: &mut EventAutoPinApp, direction: i32, cx: &mut Context<EventAutoPinApp>) {
    let Some(viewer) = &app.state.viewer else {
        return;
    };
    if let Some(circle) = viewer.circle {
        let Some(index) =
            catalogs(&app.state, circle, &viewer.images).position(|i| i == viewer.current_index)
        else {
            if app.state.viewer_step(direction) {
                app.sync_circle_inputs(cx);
                app.viewer_scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
            return;
        };
        let path = viewer.images[viewer.current_index].path.clone();
        let order = app
            .state
            .filtered_circle_indices(&app.circle_search_input.read(cx).text().to_lowercase());
        let current = app.state.circle_images(circle);
        if catalogs(&app.state, circle, &current)
            .nth(index)
            .is_none_or(|i| current[i].path != path)
        {
            return;
        }
        let Some((next, page)) = adjacent_image(&order, circle, index, direction, |i| {
            catalogs(&app.state, i, &app.state.circle_images(i)).len()
        }) else {
            return;
        };
        let images = app.state.circle_images(next);
        let Some(image_idx) = catalogs(&app.state, next, &images).nth(page) else {
            return;
        };
        let Some(v) = &mut app.state.viewer else {
            return;
        };
        v.circle = Some(next);
        v.images = images;
        v.current_index = image_idx;
        v.reset_zoom();
    } else {
        let Some(next) = viewer
            .current_index
            .checked_add_signed(direction as isize)
            .filter(|i| *i < viewer.images.len())
        else {
            return;
        };
        let Some(viewer) = &mut app.state.viewer else {
            return;
        };
        viewer.current_index = next;
        viewer.reset_zoom();
    }
    app.viewer_scroll.set_offset(point(px(0.), px(0.)));
    cx.notify();
}

fn origin(viewport: f32, image: f32, offset: f32) -> f32 {
    if image <= viewport {
        (viewport - image) * 0.5
    } else {
        offset.clamp(viewport - image, 0.)
    }
}

pub fn render(
    app: &mut EventAutoPinApp,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let Some(viewer) = app.state.viewer.as_ref() else {
        return div().into_any_element();
    };
    let Some(current) = viewer.current() else {
        return div().into_any_element();
    };
    let path = current.path.clone();
    let zoom = viewer.zoom;
    let rem = f32::from(window.rem_size());
    let arrows = viewer.circle.is_some_and(|circle| {
        catalogs(&app.state, circle, &viewer.images).contains(&viewer.current_index)
    });
    let decoded = if app.state.active_tab == ActiveTab::CatalogNotices && viewer.title == "お品書き"
    {
        match app.request_catalog_image(&path.to_string_lossy(), DETAIL, cx) {
            Some(CatalogImage::Ready(image)) => Some(image),
            _ => None,
        }
    } else {
        app.request_image(&path, 4096, cx)
    };
    let size = window.viewport_size();
    let (vw, vh) = (f32::from(size.width), f32::from(size.height));
    let (w, h) = decoded
        .as_ref()
        .map(|d| {
            (
                d.orig_width as f32 * rem / 16.,
                d.orig_height as f32 * rem / 16.,
            )
        })
        .unwrap_or((1., 1.));
    let fit = (vw * 0.9 / w).min(vh * 0.9 / h).clamp(f32::EPSILON, 1.);
    let (width, height) = (w * fit * zoom, h * fit * zoom);
    // overflow:auto は一方のバーで反対側もはみ出す場合がある。
    let viewport = move |w: f32, h: f32| {
        let bar = 15. * rem / 16.;
        let vertical = h > vh || (w > vw && h > vh - bar);
        let horizontal = w > vw || (h > vh && w > vw - bar);
        (
            if vertical { (vw - bar).max(1.) } else { vw },
            if horizontal { (vh - bar).max(1.) } else { vh },
        )
    };
    let (usable, usable_h) = viewport(width, height);
    let offset = app.viewer_scroll.offset();
    let (left, top) = (
        origin(usable, width, offset.x.into()),
        origin(usable_h, height, offset.y.into()),
    );
    let ready = decoded.is_some();

    div()
        .id("image-viewer-overlay")
        .absolute()
        .inset_0()
        .occlude()
        .overflow_hidden()
        .bg(rgba(
            if crate::theme::scheme() == eap_core::row_theme::Scheme::Light {
                0x00000080
            } else {
                0x000000bf
            },
        ))
        .flex()
        .items_center()
        .justify_center()
        .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
            cx.stop_propagation();
            if !ready {
                return;
            }
            let (dx, dy) = match ev.delta {
                // WebView2のホイールは1行40px（Windows既定3行で1ノッチ120px）。
                ScrollDelta::Lines(p) => (p.x * 40., p.y * 40.),
                ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
            };
            let Some(v) = &mut this.state.viewer else {
                return;
            };
            let (x, y) = if ev.modifiers.control {
                if dy == 0. || !dy.is_finite() {
                    return;
                }
                let before = v.zoom;
                v.zoom = (before * if dy > 0. { 1.15 } else { 1. / 1.15 }).clamp(1., 4. / fit);
                let ratio = v.zoom / before;
                let x = f32::from(ev.position.x);
                let y = f32::from(ev.position.y);
                let (next_w, next_h) = viewport(width * ratio, height * ratio);
                (
                    origin(next_w, width * ratio, x - (x - left) * ratio),
                    origin(next_h, height * ratio, y - (y - top) * ratio),
                )
            } else {
                (
                    origin(usable, width, left + dx),
                    origin(usable_h, height, top + dy),
                )
            };
            this.viewer_scroll.set_offset(point(px(x), px(y)));
            cx.notify();
        }))
        .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
            cx.stop_propagation();
            if f32::from(ev.position().x) >= usable || f32::from(ev.position().y) >= usable_h {
                return;
            }
            if let ClickEvent::Mouse(m) = ev
                && zoom == 1.
            {
                let dx = f32::from(m.up.position.x - m.down.position.x);
                let dy = f32::from(m.up.position.y - m.down.position.y);
                if dx.abs() >= 70. && dx.abs() >= dy.abs() * 1.4 {
                    navigate(this, if dx < 0. { 1 } else { -1 }, cx);
                    return;
                }
            }
            let (x, y) = (f32::from(ev.position().x), f32::from(ev.position().y));
            if ready && (left..left + width).contains(&x) && (top..top + height).contains(&y) {
                if let Some(v) = &mut this.state.viewer {
                    v.zoom = if zoom == 1. { 1. / fit } else { 1. };
                }
            } else {
                this.state.close_viewer();
            }
            this.viewer_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }))
        .child(if let Some(d) = decoded {
            div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .rounded(px(8.))
                .shadow_2xl()
                .cursor_pointer()
                .child(img(d.render).rounded(px(8.)).size_full())
                .into_any_element()
        } else {
            div()
                .text_sm()
                .text_color(rgb(0xffffff))
                .child("画像を準備中")
                .into_any_element()
        })
        .when(height > usable_h, |d| {
            d.child(crate::scrollbar::viewer(
                app.viewer_scroll.clone(),
                px(height - usable_h),
                false,
                px(vh - usable_h),
            ))
        })
        .when(width > usable, |d| {
            d.child(crate::scrollbar::viewer(
                app.viewer_scroll.clone(),
                px(width - usable),
                true,
                px(vw - usable),
            ))
        })
        .when(arrows, |d| {
            d.children(
                [(-1, "‹"), (1, "›")]
                    .into_iter()
                    .map(|(direction, symbol)| {
                        div()
                            .id(if direction < 0 {
                                "catalog-modal-prev"
                            } else {
                                "catalog-modal-next"
                            })
                            .absolute()
                            .top(px(vh / 2. - 1.375 * rem))
                            .when(direction < 0, |d| d.left(px(rem)))
                            .when(direction > 0, |d| d.right(px(rem + vw - usable)))
                            .size(px(2.75 * rem))
                            .rounded_full()
                            .border_1()
                            .border_color(rgba(0xffffff88))
                            .bg(rgba(0x222222cc))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(0xffffff))
                            .text_size(px(1.5 * rem))
                            .cursor_pointer()
                            .child(symbol)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                navigate(this, direction, cx);
                            }))
                    }),
            )
        })
        .into_any_element()
}
