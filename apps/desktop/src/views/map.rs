//! タブ 3: マップ編集（ピン表示・ピン横ラベル/ホバーカード・クリック詳細・ドラッグ移動・右クリックメニュー・ピン追加モーダル・校正点管理）。

use crate::theme::rgb;
use eap_core::row_theme::priority_option;
use gpui::{
    ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ScrollDelta, ScrollEvent, Window, canvas, div, img, prelude::*, px, rgba,
};
use serde_json::Value;

use crate::app::EventAutoPinApp;
use crate::state::{ContextMenuAction, ContextMenuItem, MapCircleFilter, MapMode, MapPinDragState};
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_OVERLAY_BACKDROP, BG_SELECTED, BG_SURFACE,
    BORDER_STRONG, BORDER_SUBTLE, DANGER, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, btn,
    btn_primary, priority_color_rgb,
};

const MAP_INFO_HELP_TEXT: &str = "マップ上のピンをクリックするとサークル情報を表示します。ピンのドラッグで位置調整、右クリックでピン解除、Ctrl＋右クリックで校正点追加・編集画面へ移動できます。マップの空白をダブルクリックすると未配置サークルを選んでピンを追加できます。中クリックで画像を拡大、右クリックでラベル表示、倍率クリックで全体表示に戻ります。Shiftを押しながらクリックすると選択中のサークルの校正点を追加できます（ホイールで拡大縮小、←/→でマップ切替）。";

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

fn pin_span(space: &str) -> f32 {
    let normalized = space.replace(['－', '−', 'ー', '–', '―'], "-");
    let rest = normalized
        .split_once('-')
        .map_or(normalized.as_str(), |(_, rest)| rest);
    rest.split(|c: char| !(c.is_ascii_digit() || ('０'..='９').contains(&c)))
        .filter(|s| !s.is_empty())
        .count()
        .clamp(1, 4) as f32
}

// CSS transition-opacity の途中でポインターが戻った場合も、現在の不透明度から反転する。
struct PinFade {
    from: f32,
    visible: bool,
    started: std::time::Instant,
}

impl PinFade {
    fn opacity(&self, now: std::time::Instant) -> f32 {
        let target = if self.visible { 1.0 } else { 0.0 };
        let duration = 0.15 * (target - self.from).abs();
        if duration == 0. || now.duration_since(self.started).as_secs_f32() >= duration {
            return target;
        }
        // Tailwind 既定の cubic-bezier(0.4, 0, 0.2, 1) の x を逆算する。
        let x = now.duration_since(self.started).as_secs_f32() / duration;
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..12 {
            let t = (lo + hi) / 2.;
            if t * (1.2 + t * (-1.8 + t * 1.6)) < x {
                lo = t;
            } else {
                hi = t;
            }
        }
        self.from + (target - self.from) * lo * lo * (3. - 2. * lo)
    }
}

fn pin_opacities(
    key: String,
    hovered: Option<usize>,
    selected: Option<usize>,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> std::collections::HashMap<usize, f32> {
    let transitions = window.use_keyed_state(gpui::SharedString::from(key), cx, |_, _| {
        std::cell::RefCell::new(std::collections::HashMap::<usize, PinFade>::new())
    });
    let mut items = transitions.read(cx).borrow_mut();
    let now = std::time::Instant::now();
    for idx in [hovered, selected].into_iter().flatten() {
        items.entry(idx).or_insert(PinFade {
            from: 0.,
            visible: true,
            started: now,
        });
    }
    let mut opacities = std::collections::HashMap::new();
    items.retain(|&idx, fade| {
        let visible = hovered == Some(idx) || selected == Some(idx);
        if visible != fade.visible {
            *fade = PinFade {
                from: fade.opacity(now),
                visible,
                started: now,
            };
        }
        let target = if visible { 1. } else { 0. };
        let alpha = if cx.reduce_motion() {
            target
        } else {
            fade.opacity(now)
        };
        if alpha != target {
            window.request_animation_frame();
        }
        if visible || alpha > 0. {
            opacities.insert(idx, alpha);
            true
        } else {
            false
        }
    });
    opacities
}

struct PinRenderItem {
    idx: usize,
    px_norm: f32,
    py_norm: f32,
    full_space: String,
    name: String,
    prio: i64,
    span: f32,
    cut_thumb: Option<crate::image_cache::DecodedImage>,
}

struct CalibrationRenderItem {
    index: usize,
    space: String,
    circle_name: String,
    x: f32,
    y: f32,
}

fn choose_image(app: &EventAutoPinApp, add: bool, cx: &mut Context<EventAutoPinApp>) {
    let Some(event) = app.state.current_event.as_ref() else {
        return;
    };
    let dir = event.entry.dir.clone();
    let target = if add {
        app.state
            .map_slots
            .iter()
            .map(|s| s.map_number)
            .chain(
                event
                    .document
                    .circles()
                    .iter()
                    .filter_map(|c| c.map_number()),
            )
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    } else {
        app.state.active_map().map_or(1, |s| s.map_number)
    };
    let dialog = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("マップ画像を選択".into()),
    });
    cx.spawn(async move |this, cx| {
        let Ok(Ok(Some(paths))) = dialog.await else {
            return;
        };
        let Some(path) = paths.first() else {
            return;
        };
        let _ = this.update(cx, |app, cx| {
            if let Err(error) = import_map(app, &dir, target, path) {
                app.state
                    .set_error(format!("マップ画像の保存に失敗しました: {error}"));
            }
            cx.notify();
        });
    })
    .detach();
}

fn import_map(
    app: &mut EventAutoPinApp,
    dir: &std::path::Path,
    target: i64,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    use image::ImageFormat;
    let state = &mut app.state;
    let Some(event) = state.current_event.as_mut().filter(|e| e.entry.dir == dir) else {
        return Ok(());
    };
    let maps = dir.join("maps");
    std::fs::create_dir_all(&maps)?;
    anyhow::ensure!(
        maps.canonicalize()?.parent() == Some(dir.canonicalize()?.as_path()),
        "マップの保存先を確認してください"
    );
    let mut bytes = std::fs::read(path)?;
    let format = image::guess_format(&bytes)?;
    let image = image::load_from_memory_with_format(&bytes, format)?;
    let slot = state.map_slots.iter().find(|s| s.map_number == target);
    let dest = if let Some(existing) = slot {
        // ファイル名を保つことで差し替え前の画像が別のマップとして自動検出されるのを防ぐ。
        anyhow::ensure!(
            existing.abs_path.parent() == Some(maps.as_path()),
            "イベントの maps 内の画像だけを差し替えられます"
        );
        let old_format = ImageFormat::from_path(&existing.abs_path)?;
        if old_format != format {
            bytes.clear();
            image.write_to(&mut std::io::Cursor::new(&mut bytes), old_format)?;
        }
        existing.abs_path.clone()
    } else {
        let ext = match format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::WebP => "webp",
            _ => anyhow::bail!("PNG・JPEG・WebP を選択してください"),
        };
        let out = maps.join(format!("map_{target:02}.{ext}"));
        anyhow::ensure!(!out.exists(), "同じ番号のマップ画像があります");
        out
    };
    eap_store::atomic::write_atomic(&dest, &bytes)?;
    if slot.is_none() {
        let mut entries = event
            .document
            .event()
            .array("maps")
            .map(|a| a.to_vec())
            .unwrap_or_default();
        let filename = dest.strip_prefix(dir)?.to_string_lossy().replace('\\', "/");
        entries.push(serde_json::json!({"map_number": target, "filename": filename}));
        event
            .document
            .event_mut()
            .set("maps", Value::Array(entries));
        state.dirty = true;
    }
    state.map_slots = crate::state::discover_maps(dir, &event.document);
    state.active_map_index = state
        .map_slots
        .iter()
        .position(|s| s.map_number == target)
        .unwrap_or(0);
    state.map_zoom = 1.0;
    state.map_pan_x = 0.0;
    state.map_pan_y = 0.0;
    app.images.clear();
    if state.dirty {
        state.save_current_event()?;
    }
    Ok(())
}

fn centered_cut(d: crate::image_cache::DecodedImage) -> gpui::Div {
    let w = d.orig_width.max(1) as f32;
    let h = d.orig_height.max(1) as f32;
    let edge = w.min(h);
    div().size_full().relative().overflow_hidden().child(
        img(d.render)
            .absolute()
            .w(gpui::relative(w / edge))
            .h(gpui::relative(h / edge))
            .left(gpui::relative((1. - w / edge) / 2.))
            .top(gpui::relative((1. - h / edge) / 2.)),
    )
}

fn linked_text(id: &'static str, value: String) -> impl IntoElement {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(index) = value[cursor..].find("http") {
        let start = cursor + index;
        let rest = &value[start..];
        if !(rest.starts_with("http://") || rest.starts_with("https://")) {
            cursor = start + 4;
            continue;
        }
        let url = rest
            .split(|c: char| c.is_whitespace() || "「」『』<>（）【】、。".contains(c))
            .next()
            .unwrap_or("")
            .trim_end_matches(['.', ',', ')', ']']);
        cursor = start + url.len();
        if url.len() > 8 {
            ranges.push(start..cursor);
        }
    }
    let style = gpui::HighlightStyle {
        color: Some(rgb(0x60a5fa).into()),
        ..Default::default()
    };
    let text = gpui::StyledText::new(value.clone())
        .with_highlights(ranges.iter().cloned().map(|range| (range, style)));
    let urls: Vec<_> = ranges
        .iter()
        .map(|range| value[range.clone()].to_owned())
        .collect();
    gpui::InteractiveText::new(id, text).on_click(ranges, move |i, _, cx| cx.open_url(&urls[i]))
}

// 旧 clampMapPan は左上原点。中央基準との変換を両軸で共有する。
fn clamp_pan(pan: f32, viewport: f32, extent: f32) -> f32 {
    let center = (viewport - extent) * 0.5;
    let margin = (extent * 0.5).min(viewport * 0.3);
    (pan + center).max(viewport - extent - margin).min(margin) - center
}

fn map_select(
    id: &'static str,
    values: Vec<String>,
    selected: usize,
    window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
    set: impl Fn(&mut EventAutoPinApp, usize, &mut Context<EventAutoPinApp>) + 'static,
) -> gpui::Div {
    let state = window.use_keyed_state(id, cx, |_, _| {
        std::cell::Cell::new(None::<gpui::Bounds<gpui::Pixels>>)
    });
    let focused = window.use_keyed_state((id, 100_001usize), cx, |_, cx| {
        cx.focus_handle().tab_stop(true)
    });
    let focus = focused.read(cx).clone();
    if !focus.is_focused(window) {
        state.read(cx).set(None);
    }
    let open = state.read(cx).get();
    let draft = window.use_keyed_state((id, 100_002usize), cx, |_, _| {
        std::cell::Cell::new(selected)
    });
    let last = values.len().saturating_sub(1);
    if open.is_none() {
        draft.read(cx).set(selected);
    }
    let highlighted = draft.read(cx).get().min(last);
    let bounds = std::rc::Rc::new(std::cell::Cell::new(None));
    let rect = bounds.clone();
    let trigger = state.clone();
    let dismiss = state.clone();
    let set = std::rc::Rc::new(set);
    let keyboard_set = set.clone();
    let key_bounds = bounds.clone();
    let keyboard = state.clone();
    let empty = values.is_empty();
    let apply_key =
        move |key: &str, app: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>| {
            if empty || app.state.viewer.is_some() || app.state.map_pin_add_modal.is_some() {
                cx.propagate();
                return;
            }
            let current = draft.read(cx).get().min(last);
            match key {
                "escape" if keyboard.read(cx).take().is_none() => {
                    cx.propagate();
                    return;
                }
                "escape" => {}
                "enter" | "space" | "f4" => {
                    if keyboard.read(cx).take().is_some() {
                        keyboard_set(app, current, cx);
                    } else {
                        keyboard.read(cx).set(key_bounds.get());
                    }
                }
                digit
                    if keyboard.read(cx).get().is_some()
                        && last < 10
                        && digit.len() == 1
                        && digit.as_bytes()[0].is_ascii_digit() =>
                {
                    let index = (usize::from(digit.as_bytes()[0] - b'0') + 9) % 10;
                    if index <= last {
                        keyboard.read(cx).set(None);
                        keyboard_set(app, index, cx);
                    }
                }
                "tab" => {
                    keyboard.read(cx).set(None);
                    cx.propagate();
                    cx.notify();
                    return;
                }
                "up" | "left" | "down" | "right" | "home" | "end" | "pageup" | "pagedown" => {
                    let index = match key {
                        "up" | "left" => current.saturating_sub(1),
                        "down" | "right" => (current + 1).min(last),
                        "home" => 0,
                        "end" => last,
                        "pageup" => current.saturating_sub(8),
                        _ => (current + 8).min(last),
                    };
                    draft.read(cx).set(index);
                    if keyboard.read(cx).get().is_none() {
                        keyboard_set(app, index, cx);
                    }
                }
                _ => {
                    cx.propagate();
                    return;
                }
            }
            cx.stop_propagation();
            cx.notify();
        };
    let prev = apply_key.clone();
    let next = apply_key.clone();
    let left = apply_key.clone();
    let right = apply_key.clone();
    let enter = apply_key.clone();
    let escape = apply_key.clone();
    div()
        .relative()
        .flex_none()
        .child(
            div()
                .id(id)
                .track_focus(&focus)
                .tab_stop(true)
                .on_action(
                    cx.listener(move |app, _: &crate::app::CirclePrev, _, cx| prev("up", app, cx)),
                )
                .on_action(
                    cx.listener(move |app, _: &crate::app::CircleNext, _, cx| {
                        next("down", app, cx)
                    }),
                )
                .on_action(
                    cx.listener(move |app, _: &crate::app::ViewerPrev, _, cx| {
                        left("left", app, cx)
                    }),
                )
                .on_action(cx.listener(move |app, _: &crate::app::ViewerNext, _, cx| {
                    right("right", app, cx)
                }))
                .on_action(
                    cx.listener(move |app, _: &crate::app::ToggleCircleExpand, _, cx| {
                        enter("enter", app, cx)
                    }),
                )
                .on_action(
                    cx.listener(move |app, _: &crate::app::CloseOverlay, _, cx| {
                        escape("escape", app, cx)
                    }),
                )
                .on_key_down(cx.listener(move |app, ev: &gpui::KeyDownEvent, _, cx| {
                    if !ev.keystroke.modifiers.control {
                        apply_key(ev.keystroke.key.as_str(), app, cx);
                    }
                }))
                .relative()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .h({
                    let font = if id == "map-number" { 14. } else { 12. };
                    let scale = window.scale_factor();
                    let line = (font * 1.4 * f32::from(window.rem_size()) * scale / 16.).round();
                    px(line / scale)
                        + window.rem_size() * 0.5
                        + crate::theme::css_border(window) * 2.
                })
                .bg(rgb(BG_ELEVATED))
                .border(crate::theme::css_border(window))
                .border_color(rgb(BORDER_STRONG))
                .rounded(gpui::rems(0.25))
                .cursor_pointer()
                .when(id != "map-number", |d| {
                    d.text_xs()
                        .line_height(gpui::rems(1.1))
                        .w(gpui::rems(73. / 16.))
                        .justify_between()
                        .gap_0()
                })
                .child(values.get(selected).cloned().unwrap_or_default())
                .child(super::select::arrow())
                .child(
                    canvas(move |b, _, _| rect.set(Some(b)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
                .on_click(cx.listener(move |_, _, window, cx| {
                    window.focus(&focus, cx);
                    trigger
                        .read(cx)
                        .set(if open.is_some() { None } else { bounds.get() });
                    cx.notify();
                })),
        )
        .when_some(open, |el, at| {
            el.child(gpui::deferred(
                gpui::anchored()
                    .attach(at, gpui::Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(4.))
                    .child(
                        div()
                            .id((id, 100_000usize))
                            .w(at.size.width)
                            .max_h(window.viewport_size().height / 2.)
                            .overflow_y_scroll()
                            .bg(rgb(BG_ELEVATED))
                            .border_1()
                            .border_color(rgb(BORDER_STRONG))
                            .occlude()
                            .on_mouse_down_out(cx.listener(move |_, _, _, cx| {
                                dismiss.read(cx).set(None);
                                cx.notify();
                            }))
                            .children(values.into_iter().enumerate().map(|(i, label)| {
                                let choose = set.clone();
                                let menu = state.clone();
                                div()
                                    .id((id, i))
                                    .px_2()
                                    .py_1()
                                    .cursor_pointer()
                                    .when(i == highlighted, |d| {
                                        d.bg(rgb(0x5478a8)).text_color(rgb(0xffffff))
                                    })
                                    .hover(|d| d.bg(rgb(0x5478a8)).text_color(rgb(0xffffff)))
                                    .child(label)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        menu.read(cx).set(None);
                                        choose(app, i, cx);
                                        cx.notify();
                                    }))
                            })),
                    ),
            ))
        })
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
            .child("イベントを選択してください")
            .into_any_element();
    }

    let active_map = app.state.active_map().cloned();
    let active_map_number = active_map.as_ref().map_or(1, |m| m.map_number);
    let event_key = app
        .state
        .current_event
        .as_ref()
        .map(|e| e.entry.dir_name.clone())
        .unwrap_or_default();
    let selection = window.use_keyed_state(
        gpui::SharedString::from(format!("map-selection-{event_key}")),
        cx,
        |_, _| std::cell::Cell::new(false),
    );
    let selected_circle_idx = app
        .state
        .selected_circle_index
        .filter(|_| selection.read(cx).get());
    let clear_selection = selection.clone();
    let hovered_pin_idx = app.state.map_hovered_pin;
    let opacities = pin_opacities(
        format!("map-fade-{event_key}-{active_map_number}"),
        hovered_pin_idx,
        selected_circle_idx,
        window,
        cx,
    );
    let dragging_pin = app.state.map_dragging_pin;
    let show_labels = app.state.map_show_pin_labels;

    // マップ画像を Rust でデコード
    let decoded_map = active_map
        .as_ref()
        .and_then(|slot| app.request_image(&slot.abs_path, 2048, cx));
    let (base_w, base_h) = decoded_map
        .as_ref()
        .map(|d| (d.orig_width as f32, d.orig_height as f32))
        .unwrap_or((900.0, 640.0));
    let vp = app.map_scroll.bounds().size;
    let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
    let ui_scale = f32::from(window.rem_size()) / 16.;
    let tooltip_rule = f32::from(crate::theme::css_border(window)) / ui_scale;
    let tooltip_stripe = (4. * ui_scale * window.scale_factor()).floor().max(1.)
        / (ui_scale * window.scale_factor());
    let fit_scale = ((vw - 16.0 * ui_scale) / base_w)
        .min((vh - 16.0 * ui_scale) / base_h)
        .max(0.001);
    let scale = fit_scale * app.state.map_zoom;
    let (disp_w, disp_h) = (base_w * scale, base_h * scale);
    let left = (vw - disp_w) / 2.0 + app.state.map_pan_x;
    let top = (vh - disp_h) / 2.0 + app.state.map_pan_y;
    let gesture = window.use_state(cx, |_, _| {
        std::cell::Cell::new(None::<gpui::Point<gpui::Pixels>>)
    });
    let pan_start = gesture.clone();
    let pan_end = gesture.clone();
    let pan_cancel = gesture.clone();
    let pin_grab = window.use_state(cx, |_, _| std::cell::Cell::new((0.0_f64, 0.0_f64)));
    let grab_move = pin_grab.clone();
    let grab_end = pin_grab.clone();
    let pin_size = window.use_state(cx, |_, _| [77.0_f32, 24.0, 0.0, 0.0]);
    let [pin_w, pin_h, offset_x, offset_y] = *pin_size.read(cx);
    let orientation = window.use_state(cx, |_, _| false);
    let horizontal = *orientation.read(cx);
    let view = cx.entity().downgrade();
    let list_scroll = window
        .use_state(cx, |_, _| gpui::ScrollHandle::new())
        .read(cx)
        .clone();

    // ピン一覧・校正点一覧を収集
    let mut pins_on_map: Vec<PinRenderItem> = Vec::new();

    let mut cal_points_on_map: Vec<CalibrationRenderItem> = Vec::new();

    let pin_snapshots: Vec<_> = if let Some(loaded) = &app.state.current_event {
        if let Some(arr) = loaded.document.event().array("map_calibration_points") {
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
                    circle.effective_priority(),
                    pin_span(circle.space()),
                ))
            })
            .collect()
    } else {
        Vec::new()
    };

    for (idx, px_norm, py_norm, full_space, name, prio, span) in pin_snapshots {
        let need_thumb = opacities.contains_key(&idx);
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
            prio,
            span,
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
    let owner = cx.weak_entity();

    let color_filter_defs = [
        (3, "低", 5, 0xd9effb),
        (2, "中", 11, 0xddf2df),
        (1, "高", 10, 0xfff3c4),
        (0, "最優先", 15, 0xf9d7e0),
        (4, "未設定", 0, 0xeeeeee),
    ];
    div()
        .relative()
        .size_full().p_4()
        .flex()
        .flex_col()
        .child(
            // 旧 .map-toolbar
            div()
                .flex_none()
                .px_2()
                .pt_1p5()
                .pb_1p5()
                .bg(rgb(BG_SURFACE))
                .border_b(crate::theme::css_border(window))
                .border_color(rgb(BORDER_STRONG))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child("マップ:")
                .child(map_select("map-number", app.state.map_slots.iter().map(|s| format!("マップ {}", s.map_number)).collect(),
                    app.state.active_map_index, window, cx, |app, index, _| {
                        app.state.active_map_index = index;
                        app.state.map_pan_x = 0.0;
                        app.state.map_pan_y = 0.0;
                        app.state.map_zoom = 1.0;
                        app.state.map_hovered_pin = None;
                        app.state.map_dragging_pin = None;
                    }))
                .child(btn("map-replace","画像差し替え").px_2().py_1().text_xs().line_height(gpui::rems(1.))
                    .on_click(cx.listener(|this,_,_,cx| choose_image(this, false, cx))))
                .child(btn("map-add","マップ追加").px_2().py_1().text_xs().line_height(gpui::rems(1.))
                    .on_click(cx.listener(|this,_,_,cx| choose_image(this, true, cx))))
                .child(btn_primary("btn-map-auto-place", "自動配置")
                        .px_2().py_1().text_xs().line_height(gpui::rems(1.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let job = this.state.enqueue_auto_place(active_map_number);
                            this.after_enqueue("マップのピン自動配置", job, cx);
                        })))
                .child(btn("map-calibrate", "校正点で再処理").px_2().py_1().text_xs().line_height(gpui::rems(1.))
                    .on_click(cx.listener(move |this,_,_,cx| {
                        let job = this.state.enqueue_map_placement(active_map_number, true);
                        this.after_enqueue("マップの校正点で再処理",job,cx);
                    })))
                .child(div().flex().flex_wrap().items_center().gap_1()
                        .children(color_filter_defs.into_iter().map(|(slot, label, priority, bg)| {
                            let active = app.state.map_color_filter[slot];
                            let color = if slot==4 {0x666666} else {crate::theme::priority_color(&app.state.desktop_config, priority)};
                            div().id(("map-cfilter",slot)).px_2().py_1().rounded_sm().cursor_pointer()
                                .w(px((16.+12.*label.chars().count() as f32)*ui_scale+2.)).flex().items_center().justify_center().whitespace_nowrap()
                                .border_1().border_color(rgb(if slot==4 {0x999999} else {color})).bg(rgb(bg))
                                .opacity(if active {1.0} else {0.35}).text_xs().line_height(gpui::rems(1.))
                                .font_weight(gpui::FontWeight::SEMIBOLD).text_color(rgb(color))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.map_color_filter[slot] =
                                        !this.state.map_color_filter[slot];
                                    cx.notify();
                                }))
                                .child(label)
                        }))
                )
                .children(["幅", "高", "X補正", "Y補正"].into_iter().enumerate().map(|(i, label)| {
                    let low = if i < 2 { 10.0 } else { -160.0 };
                    let fraction = (pin_size.read(cx)[i] - low) / (160.0 - low);
                    let start = std::rc::Rc::new(std::cell::Cell::new(0.0));
                    let origin = start.clone();
                    let settings = pin_size.clone();
                    let set = move |x: gpui::Pixels, cx: &mut Context<EventAutoPinApp>| {
                        let v = ((f32::from(x) - start.get() - 7.5 * ui_scale) / (49.0 * ui_scale)).clamp(0.0, 1.0);
                        settings.update(cx, |values, _| values[i] = (low + v * (160.0 - low)).round());
                        cx.notify();
                    };
                    let drag = set.clone();
                    div().flex().items_center().gap_1().text_xs().child(label)
                        .child(div().id(("pin-range",i)).relative().w(gpui::rems(4.)).h(gpui::rems(1.)).cursor_pointer()
                            .child(canvas(move |b,_,_| origin.set(f32::from(b.left())),|_,_,_,_|{}).absolute().inset_0())
                            .child(div().absolute().top(gpui::rems(0.25)).w_full().h(gpui::rems(0.5)).rounded_full().border_1().border_color(rgb(0x858585)).bg(rgb(0x3b3b3b)))
                            .child(div().absolute().top(gpui::rems(0.25)).w(px((7.5+49.0*fraction)*ui_scale)).h(gpui::rems(0.5)).rounded_full().bg(rgb(0x99c8ff)))
                            .child(div().absolute().top(px(0.5*ui_scale)).left(px(49.0*ui_scale*fraction)).size(px(15.*ui_scale)).rounded_full().bg(rgb(0x99c8ff)))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |_, ev: &MouseDownEvent, _, cx| set(ev.position.x, cx)))
                            .on_mouse_move(cx.listener(move |_, ev: &MouseMoveEvent, _, cx| {
                                if ev.pressed_button == Some(MouseButton::Left) { drag(ev.position.x,cx); }
                            })))
                }))
                .child(div().text_xs().child(map_select("pin-orientation", vec!["縦伸長".into(), "横伸長".into()], usize::from(horizontal), window,cx,move |_,i,cx| {
                    orientation.update(cx, |v, _| *v = i == 1);
                })))
                .child(div().id("map-zoom-info").cursor_pointer().text_xs().text_color(rgb(TEXT_MUTED)).child(format!("{:.0}%",scale*100.0/ui_scale))
                    .on_click(cx.listener(|this,_,_,cx| {
                        this.state.map_pan_x = 0.0;
                        this.state.map_pan_y = 0.0;
                        this.state.map_zoom = 1.0;
                        cx.notify();
                    }))),
        )
        .child(div().flex().flex_1().min_h_0().overflow_hidden().child(
                    // 中央マップキャンバス（スクロール＋ホイールズーム＋ドラッグ移動）
                    div()
                        .id("map-scroll-area")
                        .drag_over::<gpui::ExternalPaths>(|style, _, _, _| {
                            style.border_2().border_dashed().border_color(rgb(0x60a5fa)).bg(rgb(0x2563eb).opacity(0.14))
                        })
                        .on_drop(cx.listener(move |this, files: &gpui::ExternalPaths, _, cx| {
                            cx.stop_propagation();
                            let Some(path) = files.paths().first() else { return; };
                            let Some(event) = this.state.current_event.as_ref() else { return; };
                            let dir = event.entry.dir.clone();
                            if let Err(error) = import_map(this, &dir, active_map_number, path) {
                                this.state.set_error(format!("マップ画像のドロップに失敗しました: {error}"));
                            }
                            cx.notify();
                        }))
                        .flex_1()
                        .h_full()
                        .relative()
                        .overflow_hidden()
                        .track_scroll(&map_scroll)
                        .bg(rgb(BG_BASE))
                        .cursor_grab()
                        .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                            this.state.map_show_pin_labels = !this.state.map_show_pin_labels;
                            cx.notify();
                        }))
                        .on_mouse_down(MouseButton::Middle, cx.listener(|this, _, _, cx| {
                            if let Some(slot) = this.state.active_map().cloned() {
                                this.open_single_image_viewer(format!("Map #{}",slot.map_number), slot.abs_path,cx);
                            }
                        }))
                        .child(canvas(move |bounds, window, _| {
                            if bounds.size != vp {
                                window.on_next_frame(move |_, cx| {
                                    let _ = view.update(cx, |_, cx| cx.notify());
                                });
                            }
                        }, |_, _, _, _| {}).absolute().inset_0())
                        .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                            cx.stop_propagation();
                            let delta_y = match ev.delta {
                                ScrollDelta::Lines(pt) => pt.y,
                                ScrollDelta::Pixels(pt) => f32::from(pt.y),
                            };
                            if delta_y == 0.0 { return; }
                            let factor = if delta_y > 0.0 { 1.15 } else { 1.0 / 1.15 };
                            let viewport = this.map_scroll.bounds();
                            let x = f32::from(ev.position.x - viewport.left()) - vw * 0.5;
                            let y = f32::from(ev.position.y - viewport.top()) - vh * 0.5;
                            let old = this.state.map_zoom;
                            let new = (old * fit_scale * factor).clamp(0.1 * ui_scale, 10.0 * ui_scale) / fit_scale;
                            this.state.map_pan_x = clamp_pan(x - (x - this.state.map_pan_x) * (new / old), vw, disp_w * new / old);
                            this.state.map_pan_y = clamp_pan(y - (y - this.state.map_pan_y) * (new / old), vh, disp_h * new / old);
                            this.state.map_zoom = new;
                            cx.notify();
                        }))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |_, event: &MouseDownEvent, _, cx| {
                            pan_start.read(cx).set(Some(event.position));
                        }))
                        .on_mouse_up_out(MouseButton::Left,cx.listener(move |this, _, _, cx| {
                            pan_cancel.read(cx).set(None);
                            if this.state.map_dragging_pin.take().is_some() { cx.notify(); }
                        }))
                        .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                            if event.pressed_button != Some(MouseButton::Left) { return; }
                            if let Some(prev) = gesture.read(cx).get() {
                                this.state.map_pan_x = clamp_pan(this.state.map_pan_x + f32::from(event.position.x - prev.x), vw, disp_w);
                                this.state.map_pan_y = clamp_pan(this.state.map_pan_y + f32::from(event.position.y - prev.y), vh, disp_h);
                                gesture.read(cx).set(Some(event.position));
                                cx.notify();
                                return;
                            }
                            if this.state.map_dragging_pin.is_none() {
                                return;
                            }
                            if let Some((nx, ny)) = mouse_to_normalized(this, event.position)
                                && let Some(drag) = &mut this.state.map_dragging_pin
                            {
                                let (dx,dy) = grab_move.read(cx).get();
                                drag.current_x = (nx-dx).clamp(0.0,1.0);
                                drag.current_y = (ny-dy).clamp(0.0,1.0);
                                cx.notify();
                            }
                        }))
                        // ピンのクリックが伝播を止める前に、旧版 document.mouseup と同じく確定する。
                        .child(canvas(|_,_,_|{}, move |bounds,_,window,_| {
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if !phase.capture() || event.button!=MouseButton::Left || !bounds.contains(&event.position) { return; }
                                let _ = owner.update(cx, |this, cx| {
                                pan_end.read(cx).set(None);
                                let Some(mut drag) = this.state.map_dragging_pin.take() else {
                                    return;
                                };
                                if let Some((nx, ny)) = mouse_to_normalized(this, event.position) {
                                    let (dx,dy) = grab_end.read(cx).get();
                                    drag.current_x = (nx-dx).clamp(0.0,1.0);
                                    drag.current_y = (ny-dy).clamp(0.0,1.0);
                                }
                                let moved = (drag.current_x - drag.start_x)
                                    .hypot(drag.current_y - drag.start_y);
                                if moved > 0. {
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
                                });
                            });
                        }).absolute().inset_0())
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
                                .absolute().left(px(left)).top(px(top))
                                .w(px(disp_w))
                                .h(px(disp_h))
                                .bg(rgb(BG_ELEVATED))
                                .when(cursor_placing, |d| d.cursor_crosshair())
                                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                    if let ClickEvent::Mouse(mouse) = event {
                                        let delta = mouse.up.position - mouse.down.position;
                                        if delta.x.abs().max(delta.y.abs()) > px(5. * ui_scale) { return; }
                                    }
                                    if this.state.map_dragging_pin.is_some() {
                                        return;
                                    }
                                    let Some((nx, ny)) =
                                        mouse_to_normalized(this, event.position())
                                    else {
                                        return;
                                    };
                                    if event.modifiers().shift && this.state.selected_circle_index.is_some() {
                                        match this.state.add_calibration_for_selected(nx, ny) {
                                            Ok(()) => this.schedule_autosave(cx),
                                            Err(e) => this.state.set_error(format!("{e}")),
                                        }
                                        cx.notify();
                                        return;
                                    }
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
                                            } else {
                                                clear_selection.read(cx).set(false);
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
                                    let width = pin_w * scale * if horizontal { pin.span } else { 1.0 };
                                    let height = pin_h * scale * if horizontal { 1.0 } else { pin.span };
                                    let left = pin.px_norm * disp_w + offset_x * scale - width / 2.0;
                                    let top = pin.py_norm * disp_h + offset_y * scale - height / 2.0;
                                    let pin_color = priority_color_rgb(&app.state.desktop_config, pin.prio);
                                    let show_side_label = show_labels && !is_sel && !is_hovered;
                                    let grab = pin_grab.clone();
                                    let select = selection.clone();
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
                                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                if let Some((x,y)) = mouse_to_normalized(this, ev.position) {
                                                    grab.read(cx).set((x-px_start,y-py_start));
                                                }
                                                select.read(cx).set(true);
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
                                                    let pos = (
                                                        f32::from(event.position.x),
                                                        f32::from(event.position.y),
                                                    );
                                                    this.open_context_menu(
                                                        pos,
                                                        if event.modifiers.shift || event.modifiers.control {
                                                            vec![
                                                                ContextMenuItem { label:"校正点に追加".into(),action:ContextMenuAction::MapAddCalibrationFromPin(idx),danger:false },
                                                                ContextMenuItem { label:"サークル編集へ移動".into(),action:ContextMenuAction::MapJumpToCircle(idx),danger:false },
                                                            ]
                                                        } else { vec![
                                                            ContextMenuItem {
                                                                label: "ピンを削除".into(),
                                                                action:
                                                                    ContextMenuAction::MapClearPinFor(
                                                                        idx,
                                                                    ),
                                                                danger: true,
                                                            },
                                                        ] },
                                                        cx,
                                                    );
                                                },
                                            ),
                                        )
                                        .w(px(width)).h(px(height))
                                        .opacity(if is_dragging { 0.6 } else { 1.0 })
                                        .child(div().absolute().inset_0()
                                            .rounded(px(scale))
                                            .bg(pin_color.opacity(0.36))
                                            .border(px(if is_sel { 2.0 } else { 1.0 } * scale))
                                            .border_color(if is_sel {rgb(0xffffff).opacity(0.86)} else {pin_color.opacity(0.76)}))
                                        // ピン横の常時/選択ラベル（スペース＋サークル名）
                                        .when(show_side_label && !is_hovered, |el| {
                                            el.child(
                                                div()
                                                    .absolute().left(px(width + 4.0)).max_w(px(160.0))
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
                                        // 旧 .map-pin-tooltip は mapInner と共に拡縮する。
                                        .when_some(opacities.get(&idx).copied(), |el, alpha| {
                                            el.child(div().absolute()
                                                .bottom(px(height + (8. - tooltip_rule) * scale))
                                                .left(px(width / 2.0 - 104.0 * scale))
                                                .w(px(208.0 * scale))
                                                .pl(px((10. + tooltip_stripe) * scale))
                                                .pr(px((10. + tooltip_rule) * scale))
                                                .py(px((8. + tooltip_rule) * scale))
                                                .rounded(px(6.0 * scale))
                                                .bg(rgb(0x0f172a).opacity(0.72))
                                                .child(div().absolute().inset_0().rounded(px(6. * scale))
                                                    .border(px(scale * tooltip_rule))
                                                    .border_color(rgb(0xffffff).opacity(0.22)))
                                                .shadow(vec![gpui::BoxShadow { inset:false, color:gpui::rgba(0x0000001a).into(), offset:gpui::point(px(0.),px(20.*scale)), blur_radius:px(25.*scale), spread_radius:px(-5.*scale) }])
                                                .flex().flex_col().items_center()
                                                .child(div().absolute().left_0().top_0().bottom_0().w(px(tooltip_stripe * scale)).bg(pin_color.opacity(0.86)))
                                                .when_some(pin.cut_thumb, |d, decoded| {
                                                    d.child(div().child(centered_cut(decoded))
                                                        .size(px(112.0 * scale)).overflow_hidden()
                                                        .rounded(px(6.0 * scale)).mb(px(8.0 * scale)))
                                                })
                                                .child(div().w_full().text_center().text_color(rgb(0xffffff))
                                                    .text_size(px(14.0 * scale)).line_height(px(19.25 * scale)).min_h(px(19.25 * scale))
                                                    .child(format!("{} {}", pin.full_space, pin.name)))
                                                .opacity(alpha))
                                        })
                                }))
                                .into_any_element()
                        }),
                )
                .child(render_map_sidebar(
                    app,
                    &cal_points_on_map,
                    &list_scroll,
                    &selection,
                    window,
                    (disp_w,disp_h,offset_x*scale,offset_y*scale),
                    cx,
                )),
        )
        .child(crate::scrollbar::render(list_scroll, cx))
        .when_some(pin_add_modal, |el, (nx, ny)| {
            el.child(render_pin_add_modal(app, nx, ny, &selection, cx))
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
    list_scroll: &gpui::ScrollHandle,
    selection: &gpui::Entity<std::cell::Cell<bool>>,
    window: &mut Window,
    (disp_w, disp_h, shift_x, shift_y): (f32, f32, f32, f32),
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let device_scale = window.scale_factor();
    let row_pitch = f32::from(window.rem_size()) * (18. / 16.) * device_scale;
    let row_edge = |i: usize| (i as f32 * row_pitch).ceil() / device_scale;
    let viewport = app.map_scroll.bounds().size;
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let selected_idx = app
        .state
        .selected_circle_index
        .filter(|_| selection.read(cx).get());
    let selected_circle = app.state.selected_circle().cloned();
    let selected_cut = selected_idx
        .and_then(|idx| app.state.circle_cut_path(idx))
        .and_then(|p| app.request_image(&p, 512, cx));

    let search_q = app
        .map_circle_search_input
        .read(cx)
        .text()
        .trim()
        .to_lowercase();
    let filter_mode = app.state.map_circle_filter;
    let placing_active = app.state.map_mode == MapMode::PlacePin;

    // サイドバーの件数集計とサークル一覧（優先度順）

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
        .w(gpui::rems(18.))
        .flex_none()
        .h_full()
        .bg(rgb(BG_SURFACE))
        .border_l_1()
        .border_color(rgb(BORDER_STRONG))
        .flex()
        .flex_col()
        .child(
            // 上段: サークル情報カード（mapInfoCard 再現）
            div()
                .flex_none()
                .p_3()
                .border_b_1()
                .border_color(rgb(BORDER_STRONG))
                .flex()
                .flex_col()
                .when(selected_idx.is_some(), |d| d.gap_2())
                .when(selected_idx.is_none(), |d| {
                    d.pb_4().child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child("サークル情報"),
                            )
                            .child(super::help_trigger(
                                "map-info-help-trigger",
                                MAP_INFO_HELP_TEXT,
                                cx,
                            )),
                    )
                })
                .child(
                    if let (Some(idx), Some(circle)) = (selected_idx, selected_circle) {
                        let full_space = full_space_label(circle.hall(), circle.space());
                        let prio = circle.effective_priority();
                        let prio_opt = priority_option(prio);
                        let prio_label = prio_opt.map_or("低", |o| o.label);
                        let pin = circle.pin();
                        let coord = pin.map_or_else(
                            || "未配置".to_owned(),
                            |p| format!("({:.4}, {:.4})", p.x, p.y),
                        );
                        let memo = super::circles::primary_link(&circle);
                        let memo_url = memo
                            .lines()
                            .find(|url| url.starts_with("https://") || url.starts_with("http://"))
                            .map(str::to_owned);

                        let fields = [
                            ("タグ", circle.penname().to_string()),
                            ("優先度", prio_label.to_owned()),
                            ("座標", coord),
                            ("メモ", memo),
                        ];
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .mb_2()
                                    .text_sm()
                                    .line_height(gpui::rems(1.25))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(linked_text(
                                        "map-title",
                                        format!("{} {}", full_space, circle.name()),
                                    )),
                            )
                            .when_some(selected_cut, |el, d| {
                                el.child(
                                    div()
                                        .id("map-info-thumb")
                                        .mx_auto()
                                        .mb_3()
                                        .size(gpui::rems(10.))
                                        .relative()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open_circle_viewer(idx, 0, cx)
                                        }))
                                        .child(
                                            div()
                                                .absolute()
                                                .inset_0()
                                                .rounded_md()
                                                .overflow_hidden()
                                                .hover(|s| {
                                                    s.inset(gpui::rems(-0.15)).shadow(vec![
                                                        gpui::BoxShadow {
                                                            inset: false,
                                                            color: rgb(0x3b82f6)
                                                                .opacity(0.5)
                                                                .into(),
                                                            offset: gpui::point(px(0.), px(0.)),
                                                            blur_radius: px(0.),
                                                            spread_radius: px(2.),
                                                        },
                                                    ])
                                                })
                                                .child(centered_cut(d)),
                                        ),
                                )
                            })
                            .children(
                                fields
                                    .into_iter()
                                    .filter(|(label, v)| *label != "メモ" || !v.is_empty())
                                    .enumerate()
                                    .map(|(i, (label, value))| {
                                        div()
                                            .flex()
                                            .items_start()
                                            .text_xs()
                                            .gap_2()
                                            .line_height(gpui::rems(1.))
                                            .min_h(px(row_edge(i + 1) - row_edge(i)))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .child(label),
                                            )
                                            .child(div().min_w_0().child(value))
                                    }),
                            )
                            .when(pin.is_some() || memo_url.is_some(), |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_end()
                                        .gap_1()
                                        .when_some(memo_url, |d, url| {
                                            d.child(
                                                div()
                                                    .id("map-open-memo")
                                                    .cursor_pointer()
                                                    .text_xs()
                                                    .text_color(rgb(0x60a5fa))
                                                    .py_1()
                                                    .child("開く")
                                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                                            )
                                        })
                                        .when(pin.is_some(), |d| {
                                            d.child(
                                                btn("btn-map-add-cal", "校正点に追加")
                                                    .mt_2()
                                                    .px_2()
                                                    .py_1()
                                                    .text_xs()
                                                    .line_height(gpui::rems(1.))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            match this
                                                                .state
                                                                .add_calibration_from_pin(idx)
                                                            {
                                                                Ok(_) => this.schedule_autosave(cx),
                                                                Err(e) => this
                                                                    .state
                                                                    .set_error(format!("{e}")),
                                                            }
                                                            cx.notify();
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                            })
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    },
                )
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
                            .child(div().flex().flex_wrap().gap(px(4.0)).children(
                                cal_points.iter().map(|cal| {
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
                                                        this.state.set_info("校正点を削除しました");
                                                    }
                                                    cx.notify();
                                                }))
                                                .child("✕"),
                                        )
                                }),
                            )),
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
                        .px_3()
                        .pt_3()
                        .pb_1p5()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .line_height(gpui::rems(1.25))
                                .child("サークル一覧"),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(app.map_circle_search_input.clone()),
                                )
                                .child(map_select(
                                    "map-filter",
                                    MapCircleFilter::ALL
                                        .iter()
                                        .map(|m| m.label().to_owned())
                                        .collect(),
                                    filter_mode as usize,
                                    window,
                                    cx,
                                    |app, i, _| {
                                        app.state.map_circle_filter = MapCircleFilter::ALL[i]
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .id("map-circle-list-scroll")
                        .track_scroll(list_scroll)
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .mx_3()
                        .mb_3()
                        .flex()
                        .flex_col()
                        .when(sidebar_items.is_empty(), |el| {
                            el.child(
                                div()
                                    .p_2()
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
                            let select = selection.clone();
                            let is_sel = selected_idx == Some(idx);
                            let is_placing_this = is_sel && placing_active && pin_info.is_none();
                            let pcolor = if absent {
                                rgb(TEXT_MUTED)
                            } else {
                                priority_color_rgb(&app.state.desktop_config, prio)
                            };
                            div()
                                .id(("map-circle-row", idx))
                                .h(window.rem_size() * 3. + px(1.))
                                .relative()
                                .flex_none()
                                .pl(gpui::rems(13. / 16.))
                                .pr(gpui::rems(10. / 16.))
                                .py(gpui::rems(6. / 16.))
                                .cursor_pointer()
                                .bg(if is_placing_this {
                                    rgb(0x1e3a8a).opacity(0.3)
                                } else if is_sel {
                                    rgb(BG_SELECTED)
                                } else {
                                    rgb(BG_SURFACE)
                                })
                                .border_b_1()
                                .border_color(if is_placing_this {
                                    rgb(0x60a5fa)
                                } else if is_sel {
                                    rgb(ACCENT)
                                } else {
                                    rgb(BORDER_SUBTLE)
                                })
                                .hover(|s| s.bg(rgb(BG_HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    select.read(cx).set(true);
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
                                        this.state.map_pan_x = clamp_pan(
                                            (0.5 - px_x as f32) * disp_w - shift_x,
                                            vw,
                                            disp_w,
                                        );
                                        this.state.map_pan_y = clamp_pan(
                                            (0.5 - px_y as f32) * disp_h - shift_y,
                                            vh,
                                            disp_h,
                                        );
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
                                        .absolute()
                                        .left_0()
                                        .top_0()
                                        .bottom_0()
                                        .w(px(3.0))
                                        .flex_none()
                                        .rounded_sm()
                                        .bg(pcolor.opacity(0.6)),
                                )
                                .child(
                                    div()
                                        .size(gpui::rems(2.25))
                                        .flex_none()
                                        .rounded_sm()
                                        .bg(rgb(BG_ELEVATED))
                                        .overflow_hidden()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(if let Some(d) = thumb {
                                            centered_cut(d).into_any_element()
                                        } else {
                                            div()
                                                .text_xs()
                                                .line_height(gpui::rems(1.))
                                                .text_color(rgb(TEXT_MUTED))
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
                                                .text_sm()
                                                .line_height(gpui::rems(1.25))
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .truncate()
                                                .child(format!("{full_space} {name}")),
                                        )
                                        .when(!penname.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .text_xs()
                                                    .line_height(gpui::rems(1.))
                                                    .text_color(rgb(TEXT_MUTED))
                                                    .truncate()
                                                    .child(penname),
                                            )
                                        }),
                                )
                                .when(pin_info.is_some(), |d| {
                                    d.child(
                                        div().size(px(10.0)).flex_none().rounded_full().bg(pcolor),
                                    )
                                })
                        })),
                ),
        )
}

/// マップ上の空き領域ダブルクリック等で開く未配置サークル選択モーダル（showPinAddModal 再現）。
fn render_pin_add_modal(
    app: &mut EventAutoPinApp,
    nx: f64,
    ny: f64,
    selection: &gpui::Entity<std::cell::Cell<bool>>,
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
                            let select = selection.clone();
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
                                            select.read(cx).set(true);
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
                                        .bg(priority_color_rgb(&app.state.desktop_config, prio)),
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
