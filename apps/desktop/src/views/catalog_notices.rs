//! お品書きの画像を連続して閲覧する。表示範囲だけを読み、原本は保存しない。
use crate::theme::rgb;
use crate::{
    app::EventAutoPinApp,
    catalog_ui::{CatalogImage, THUMB},
    mobile_sync::qr_view,
    state::{ActiveTab, ViewerImage},
    theme::{ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BORDER_STRONG, TEXT_SECONDARY},
};
use eap_pipeline::catalog_refs::{CatalogNotice, candidate_circles};
use gpui::{
    Context, IntoElement, MouseButton, Window, anchored, div, img, point, prelude::*, px,
    uniform_list,
};
use std::time::Duration;

pub fn dismiss(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> bool {
    if app.state.active_tab != ActiveTab::CatalogNotices || app.state.viewer.is_some() {
        return false;
    }
    if app.catalog_ui.menu.take().is_none() {
        if app.catalog_ui.qr().is_none() {
            return false;
        }
        app.catalog_ui.stop_session();
    }
    cx.notify();
    true
}

fn auto_refresh(app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    app.ensure_catalog_loaded(cx);
    if app.catalog_ui.refresh_timer.is_some() || app.state.current_event.is_none() {
        return;
    }
    app.catalog_ui.refresh_timer = Some(cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(Duration::from_secs(60))
            .await;
        let _ = this.update(cx, |app, cx| {
            app.catalog_ui.refresh_timer = None;
            if app.state.active_tab == ActiveTab::CatalogNotices {
                if app.state.viewer.is_none()
                    && app.catalog_ui.menu.is_none()
                    && app.catalog_ui.qr().is_none()
                {
                    app.refresh_catalog(cx);
                }
                cx.notify();
            }
        });
    }));
}

pub fn render(
    app: &mut EventAutoPinApp,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    auto_refresh(app, cx);
    let mut body = div().relative().size_full().min_h_0().bg(rgb(BG_BASE));
    let snapshot = app
        .catalog_ui
        .snapshot
        .clone()
        .filter(|s| !s.notices.is_empty());
    let mut local = Vec::new();
    if snapshot.is_none()
        && let Some(event) = &app.state.current_event
    {
        for (i, circle) in event.document.circles().iter().enumerate() {
            let url = circle
                .get("event_monitor_provenance")
                .and_then(|p| p.get("source_url"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let cut = event.entry.dir.join(circle.text("circle_cut_filename"));
            for image in app
                .state
                .circle_images(i)
                .into_iter()
                .filter(|image| image.path != cut)
            {
                let source = circle
                    .array("item_images")
                    .into_iter()
                    .flatten()
                    .find(|item| {
                        item.get("path")
                            .and_then(|path| path.as_str())
                            .is_some_and(|path| event.entry.dir.join(path) == image.path)
                    })
                    .and_then(|item| {
                        ["source_url", "tweet_url", "post_url", "source"]
                            .iter()
                            .filter_map(|key| item.get(*key)?.as_str())
                            .find(|link| link.starts_with("https://"))
                    })
                    .unwrap_or(url);
                local.push((
                    image,
                    format!("{} {}", circle.space(), circle.name()),
                    source.to_owned(),
                ));
            }
        }
    }
    if snapshot.is_none() && local.is_empty() {
        return body
            .p_4()
            .text_color(rgb(TEXT_SECONDARY))
            .child(if app.catalog_ui.loading {
                "お品書きを読み込んでいます。"
            } else if app.catalog_ui.last_error.is_some() {
                "お品書きを読み込めませんでした。"
            } else {
                "このイベントのお品書きはまだありません。"
            });
    };
    // 起動引数で指定された画像もクリック時と同じビューアに渡す。
    if std::mem::take(&mut app.catalog_ui.pending_open)
        && let Some(index) = app.catalog_ui.selection
        && let Some(page) = snapshot
            .as_ref()
            .and_then(|s| s.notices.get(index))
            .and_then(|n| n.pages.get(app.catalog_ui.image_page))
    {
        open_image(app, &page.media_id);
        if let Some(viewer) = &mut app.state.viewer {
            viewer.zoom = app.catalog_ui.zoom;
        }
    }
    // ページのある投稿は1枚ずつ、画像待ちの投稿は1件ずつ並べる。
    let entries: Vec<_> = snapshot
        .iter()
        .flat_map(|s| s.notices.iter())
        .enumerate()
        .flat_map(|(i, n)| (0..n.pages.len().max(1)).map(move |p| (i, p)))
        .collect();
    let local = std::rc::Rc::new(local);
    let width = f32::from(window.viewport_size().width)
        - f32::from(window.rem_size()) * if app.sidebar_collapsed { 2. } else { 14. };
    let columns = ((width / 320.).floor() as usize).max(1);
    let height = (width / columns as f32 * 1.12).clamp(300., 480.);
    app.catalog_ui.visible_images =
        columns * ((f32::from(window.viewport_size().height) / height).ceil() as usize + 3);
    let list = uniform_list(
        (
            "catalog-grid",
            app.state.selected_event_index.unwrap_or_default(),
        ),
        entries.len().max(local.len()).div_ceil(columns),
        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            range
                .map(|r| {
                    let mut row = div().flex().w_full().h(px(height)).p_2().gap_3();
                    for column in 0..columns {
                        let index = r * columns + column;
                        let cell = div().flex_1().min_w_0().h_full();
                        row = row.child(if let Some((image, label, url)) = local.get(index) {
                            let url = url.clone();
                            let mut name = div()
                                .id(("local-name", index))
                                .truncate()
                                .text_sm()
                                .child(label.clone());
                            if !url.is_empty() {
                                name = name
                                    .text_color(rgb(ACCENT))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_catalog_source(&url, cx)
                                    }));
                            }
                            let mut picture = div()
                                .id(("local-image", index))
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer();
                            picture =
                                if let Some(decoded) = this.request_image(&image.path, 640, cx) {
                                    picture.child(
                                        img(decoded.render)
                                            .size_full()
                                            .object_fit(gpui::ObjectFit::Contain),
                                    )
                                } else {
                                    picture.child("画像を準備中")
                                };
                            let images = local.clone();
                            cell.child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_1()
                                    .child(picture.on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.open_viewer(
                                            "イベントのお品書き",
                                            images.iter().map(|entry| entry.0.clone()).collect(),
                                            index,
                                        );
                                        this.viewer_scroll.set_offset(point(px(0.), px(0.)));
                                        cx.notify();
                                    })))
                                    .child(name),
                            )
                        } else if let (Some(snapshot), Some(&(i, page))) =
                            (&snapshot, entries.get(index))
                        {
                            cell.child(tile(this, index, &snapshot.notices[i], page, cx))
                        } else {
                            cell
                        });
                    }
                    row
                })
                .collect::<Vec<_>>()
        }),
    )
    .size_full();
    body = body.child(list);
    if let Some(note) = app
        .catalog_ui
        .note
        .as_deref()
        .filter(|msg| msg.contains("できません") && !msg.contains("参照"))
    {
        body = body.child(
            div()
                .absolute()
                .bottom_2()
                .left_2()
                .bg(rgb(BG_ELEVATED))
                .p_2()
                .child(note.to_owned()),
        );
    }
    if let Some((matrix, seconds)) = app.catalog_ui.qr() {
        body = body.child(
            div()
                .id("catalog-qr")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.catalog_ui.stop_session();
                    cx.notify();
                }))
                .child(
                    div()
                        .bg(rgb(BG_ELEVATED))
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(qr_view(matrix))
                        .child(format!(
                            "同じLANのスマホで読み取ります（残り{}秒）",
                            seconds
                        )),
                ),
        );
    }
    if let Some((post, position, pick)) = app.catalog_ui.menu.clone() {
        body = body.child(
            div()
                .id("catalog-menu-layer")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        dismiss(this, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        dismiss(this, cx);
                    }),
                )
                .child(
                    anchored()
                        .position(position)
                        .snap_to_window()
                        .child(menu(app, post, pick, cx)),
                ),
        );
    }
    body
}

fn open_image(this: &mut EventAutoPinApp, media_id: &str) {
    let Some(snapshot) = this.catalog_ui.snapshot.as_ref() else {
        return;
    };
    let images: Vec<_> = snapshot
        .notices
        .iter()
        .flat_map(|n| {
            n.pages.iter().map(move |p| ViewerImage {
                label: format!("{} {}", n.space, n.circle_name),
                path: p.media_id.clone().into(),
            })
        })
        .collect();
    let Some(current) = images
        .iter()
        .position(|im| im.path.to_str() == Some(media_id))
    else {
        return;
    };
    this.state.open_viewer("お品書き", images, current);
    this.viewer_scroll.set_offset(point(px(0.), px(0.)));
}

fn tile(
    app: &mut EventAutoPinApp,
    index: usize,
    n: &CatalogNotice,
    page: usize,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let mut picture = div()
        .id(("catalog-image", index))
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center();
    if let Some(p) = n.pages.get(page) {
        let media_id = p.media_id.clone();
        if let Some(CatalogImage::Ready(image)) = app.request_catalog_image(&media_id, THUMB, cx) {
            picture = picture.child(
                img(image.render)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain),
            );
        } else {
            picture = picture
                .text_color(rgb(TEXT_SECONDARY))
                .child("画像を準備中");
        }
        picture = picture
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                open_image(this, &media_id);
                cx.notify();
            }));
    } else {
        picture = picture
            .text_color(rgb(TEXT_SECONDARY))
            .child("画像を準備中");
    }
    let post = n.post_id.clone();
    let unknown = n.circle_name.is_empty();
    let url = n.source_url.clone();
    let name = div()
        .id(("catalog-name", index))
        .truncate()
        .text_color(rgb(ACCENT))
        .cursor_pointer()
        .hover(|s| s.underline())
        .child(if unknown {
            "サークル未特定".to_owned()
        } else {
            n.circle_name.clone()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                if unknown {
                    this.catalog_ui.menu = Some((post.clone(), ev.position, true));
                    cx.notify();
                } else {
                    this.open_catalog_source(&url, cx);
                }
            }),
        );
    let post = n.post_id.clone();
    div()
        .id(("catalog-card", index))
        .size_full()
        .flex()
        .flex_col()
        .gap_1()
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                this.catalog_ui.menu = Some((post.clone(), ev.position, false));
                cx.notify();
            }),
        )
        .child(picture)
        .child(
            div()
                .flex()
                .justify_center()
                .gap_2()
                .text_sm()
                .child(n.space.clone())
                .child(name),
        )
}

enum Action {
    Link(Option<String>),
    Unlink,
    Source(String),
    Pair,
}

fn menu(
    app: &EventAutoPinApp,
    post: String,
    pick: bool,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let mut items = Vec::new();
    if let Some(s) = &app.catalog_ui.snapshot
        && let Some(n) = s.notices.iter().find(|n| n.post_id == post)
    {
        if n.state == "unlinked" {
            if n.circle_key.is_empty() || pick {
                if let Some(event) = &app.state.current_event {
                    for (key, label) in candidate_circles(&event.document, s, n) {
                        items.push((label, Action::Link(Some(key))));
                    }
                }
            } else {
                items.push(("このサークルに関連付ける".to_owned(), Action::Link(None)));
            }
        }
        if !pick {
            if n.manual {
                items.push(("関連付けを解除".to_owned(), Action::Unlink));
            }
            items.push(("元の投稿".to_owned(), Action::Source(n.source_url.clone())));
            items.push(("スマホと同期".to_owned(), Action::Pair));
        }
    }
    div()
        .id("catalog-menu")
        .occlude()
        .rounded_md()
        .py_1()
        .w(px(280.))
        .max_h(px(360.))
        .overflow_y_scroll()
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .bg(rgb(BG_ELEVATED))
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(items.is_empty(), |d| d.child("候補がありません"))
        .children(items.into_iter().enumerate().map(|(i, (label, action))| {
            let post = post.clone();
            div()
                .id(("catalog-action", i))
                .px_3()
                .py_2()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(BG_HOVER)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.catalog_ui.menu = None;
                    match &action {
                        Action::Link(key) => {
                            this.confirm_catalog_candidate(&post, key.as_deref(), cx)
                        }
                        Action::Unlink => this.remove_catalog_link(&post, cx),
                        Action::Source(url) => this.open_catalog_source(url, cx),
                        Action::Pair => this.start_catalog_pairing(cx),
                    }
                    cx.notify();
                }))
        }))
}
