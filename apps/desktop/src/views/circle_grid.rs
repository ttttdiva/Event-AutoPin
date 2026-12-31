//! サークル表のセル入力とキー移動。表示中の行順で同じ列をたどる。
use crate::app::{CircleNext, CirclePrev, EventAutoPinApp, FocusNext, FocusPrev};
use crate::state::AppState;
use crate::text_input::{Submit, TextInput, TextInputEvent};
use eap_core::event::Circle;
use gpui::{Context, Div, Entity, Focusable, ScrollStrategy, Window, div, prelude::*};
use serde_json::{Value, json};

type Input = Entity<TextInput>;
type Cx<'a> = Context<'a, EventAutoPinApp>;

pub struct GridFields {
    pub(super) link: Input,
    pub(super) tags: Input,
    resize: Option<(usize, f32, f32)>,
}

pub(super) fn link_memo(circle: &Circle) -> String {
    ["twitter_url", "website_url", "pixiv_url"]
        .into_iter()
        .map(|key| circle.text(key).trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn item_tags(circle: &Circle) -> String {
    let mut tags = Vec::new();
    for item in circle.items() {
        let tag = ["type", "genre"]
            .into_iter()
            .filter_map(|key| item.raw().get(key)?.as_str())
            .find(|v| !v.is_empty());
        if let Some(tag) = tag
            && !tags.iter().any(|t| t == tag)
        {
            tags.push(tag.to_owned());
        }
    }
    tags.join(", ")
}

fn set_link(circle: &mut Circle, text: &str) {
    let (mut x, mut pixiv, mut web) = ("", "", Vec::new());
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let host = line
            .split_once("://")
            .map(|(_, rest)| {
                rest.split(['/', '?', '#', ':'])
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        if matches!(
            host.as_str(),
            "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com"
        ) {
            if x.is_empty() {
                x = line;
            } else {
                web.push(line);
            }
        } else if host == "pixiv.net" || host.ends_with(".pixiv.net") {
            if pixiv.is_empty() {
                pixiv = line;
            } else {
                web.push(line);
            }
        } else {
            web.push(line);
        }
    }
    circle.set("twitter_url", x);
    circle.set("website_url", web.join("\n"));
    circle.set("pixiv_url", pixiv);
}

fn set_tags(circle: &mut Circle, text: &str) {
    let mut items = circle.array("items").cloned().unwrap_or_default();
    let tags: Vec<_> = text
        .split([',', '、'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    while items.len() < tags.len() {
        items.push(json!({"name":"","price":0,"description":"","checked":0}));
    }
    for (i, item) in items.iter_mut().enumerate() {
        if let Value::String(name) = item {
            *item = json!({"name":name});
        }
        if let Some(obj) = item.as_object_mut() {
            obj.insert(
                "type".into(),
                json!(tags.get(i).copied().unwrap_or_default()),
            );
        }
    }
    circle.set("items", items);
}

impl GridFields {
    pub fn new(cx: &mut Cx<'_>) -> Self {
        Self {
            link: cx.new(|cx| TextInput::new("", cx).preserve_lines()),
            tags: cx.new(|cx| TextInput::new("", cx)),
            resize: None,
        }
    }
    pub fn sync(&self, state: &AppState, cx: &mut Cx<'_>) {
        if let Some(circle) = state.selected_circle() {
            self.link
                .update(cx, |i, cx| i.set_text(link_memo(circle), cx));
            self.tags
                .update(cx, |i, cx| i.set_text(item_tags(circle), cx));
        }
    }
    pub fn subscribe(&self, cx: &mut Cx<'_>) {
        for (input, write) in [
            (&self.link, set_link as fn(&mut Circle, &str)),
            (&self.tags, set_tags),
        ] {
            cx.subscribe(input, move |app, _, event: &TextInputEvent, cx| {
                let TextInputEvent::Changed(value) = event else {
                    return;
                };
                let Some(idx) = app.state.selected_circle_index else {
                    return;
                };
                let Some(circle) = app
                    .state
                    .current_event
                    .as_mut()
                    .and_then(|ev| ev.document.circles_mut().get_mut(idx))
                else {
                    return;
                };
                write(circle, value);
                app.state.dirty = true;
                app.schedule_autosave(cx);
                cx.notify();
            })
            .detach();
        }
    }
}

pub(super) fn focus(field: &Input, window: &mut Window, cx: &mut Cx<'_>) {
    field.update(cx, |input, cx| input.focus_cell(window, cx));
}

#[derive(Clone, Copy)]
enum Move {
    Tab,
    BackTab,
    Up,
    Down,
    Enter,
}

pub(super) const LABELS: [&str; 12] = [
    "ホール",
    "スペース",
    "サークルカット",
    "おしながき",
    "サークル名",
    "ジャンル",
    "サークルメモ",
    "ペンネーム",
    "アイテムメモ",
    "アイテムタグ",
    "色",
    "チェック",
];

pub(super) fn column_widths(app: &EventAutoPinApp) -> [f32; 12] {
    let image = 64. * f32::from(1u8 << app.state.thumb_scale.min(2)) + 16.;
    let defaults = [
        55., 55., image, image, 130., 70., 80., 80., 80., 80., 65., 95.,
    ];
    let saved = app.state.desktop_config.extra.get("circleColumnWidths");
    std::array::from_fn(|i| {
        saved
            .and_then(|v| v.get(LABELS[i]))
            .and_then(Value::as_f64)
            .map(|n| n as f32)
            .filter(|n| n.is_finite() && *n >= 40.)
            .unwrap_or(defaults[i])
    })
}

fn save_layout(app: &mut EventAutoPinApp) {
    if let Err(e) = eap_store::config_store::save_desktop_config(
        &app.state.desktop_config_path,
        &app.state.desktop_config,
    ) {
        app.state
            .set_error(format!("サークル表の表示設定を保存できません: {e}"));
    }
}

pub(super) fn set_scale(app: &mut EventAutoPinApp, level: u8) {
    app.state.thumb_scale = level;
    let extra = &mut app.state.desktop_config.extra;
    extra.insert("circleThumbScale".into(), json!(level));
    if let Some(widths) = extra
        .get_mut("circleColumnWidths")
        .and_then(Value::as_object_mut)
    {
        widths.remove(LABELS[2]);
        widths.remove(LABELS[3]);
    }
    save_layout(app);
}

pub(super) fn header_cell(col: usize, width: f32, cx: &mut Cx<'_>) -> Div {
    div()
        .relative()
        .w(super::css(width))
        .flex_none()
        .px_2()
        .child(LABELS[col])
        .child(
            div()
                .id(("resize-column", col))
                .absolute()
                .right_0()
                .top_0()
                .bottom_0()
                .w(super::css(6.))
                .cursor(gpui::CursorStyle::ResizeColumn)
                .hover(|s| s.bg(gpui::rgb(crate::theme::ACCENT)))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        app.circle_extra.resize = Some((col, f32::from(ev.position.x), width));
                    }),
                ),
        )
}

fn resize(app: &mut EventAutoPinApp, x: gpui::Pixels, w: &Window, cx: &mut Cx<'_>) {
    let Some((col, origin, width)) = app.circle_extra.resize else {
        return;
    };
    let new_width = (width + (f32::from(x) - origin) * 16. / f32::from(w.rem_size())).max(40.);
    let extra = &mut app.state.desktop_config.extra;
    let widths = extra
        .entry("circleColumnWidths")
        .or_insert_with(|| json!({}));
    if let Some(map) = widths.as_object_mut() {
        map.insert(LABELS[col].into(), json!(new_width));
    }
    cx.notify();
}

fn finish_resize(
    app: &mut EventAutoPinApp,
    ev: &gpui::MouseUpEvent,
    w: &mut Window,
    cx: &mut Cx<'_>,
) {
    if app.circle_extra.resize.is_some() {
        resize(app, ev.position.x, w, cx);
        app.circle_extra.resize = None;
        save_layout(app);
    }
}

pub(super) fn table(cx: &mut Cx<'_>) -> Div {
    div()
        .on_mouse_move(cx.listener(|app, ev: &gpui::MouseMoveEvent, w, cx| {
            if ev.pressed_button == Some(gpui::MouseButton::Left) {
                resize(app, ev.position.x, w, cx);
            }
        }))
        .on_mouse_up(gpui::MouseButton::Left, cx.listener(finish_resize))
        .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(finish_resize))
        .capture_action(cx.listener(|this, _: &FocusNext, w, cx| navigate(this, Move::Tab, w, cx)))
        .capture_action(
            cx.listener(|this, _: &FocusPrev, w, cx| navigate(this, Move::BackTab, w, cx)),
        )
        .capture_action(cx.listener(|this, _: &CirclePrev, w, cx| navigate(this, Move::Up, w, cx)))
        .capture_action(
            cx.listener(|this, _: &CircleNext, w, cx| navigate(this, Move::Down, w, cx)),
        )
        .capture_action(cx.listener(|this, _: &Submit, w, cx| navigate(this, Move::Enter, w, cx)))
}

pub(super) fn panel_slots(items: usize, row_h: f32) -> usize {
    if items == 0 {
        return 0;
    }
    ((48. + items as f32 * 30. + 38.) / row_h).ceil() as usize
}

fn navigate(app: &mut EventAutoPinApp, dir: Move, window: &mut Window, cx: &mut Cx<'_>) {
    if app.state.viewer.is_some() || app.state.priority_dropdown.is_some() {
        return;
    }
    let inputs = [
        app.circle_hall_input.clone(),
        app.circle_space_input.clone(),
        app.circle_name_input.clone(),
        app.circle_genre_input.clone(),
        app.circle_extra.link.clone(),
        app.circle_penname_input.clone(),
        app.circle_memo_input.clone(),
        app.circle_extra.tags.clone(),
    ];
    let item_inputs = [
        app.item_edit_name.clone(),
        app.item_edit_price.clone(),
        app.item_edit_description.clone(),
    ];
    let focused = |input: &Input| input.read(cx).focus_handle(cx).is_focused(window);
    let col = inputs.iter().position(focused);
    let item_col = item_inputs.iter().position(focused);
    let Some(field) = col
        .map(|i| &inputs[i])
        .or_else(|| item_col.map(|i| &item_inputs[i]))
    else {
        return;
    };
    if field.read(cx).composing() {
        return;
    }
    let Some(index) = app.state.selected_circle_index else {
        return;
    };
    let order = app
        .state
        .filtered_circle_indices(&app.circle_search_input.read(cx).text().to_lowercase());
    let Some(pos) = order.iter().position(|&i| i == index) else {
        return;
    };
    let count = app.state.selected_circle().map_or(0, Circle::item_count);
    let mut target = pos;
    let mut col = col.unwrap_or_else(|| if item_col == Some(2) { 2 } else { 0 });
    let mut selected_item = None;
    let mut item_col = item_col.unwrap_or_default();
    let last = inputs.len() - 1;
    let expanded = app.state.expanded_circle_index == Some(index);
    let item = app.state.selected_item_index;
    let in_item = item_inputs.iter().any(focused);
    match dir {
        Move::Enter if in_item => return,
        Move::Enter => {
            app.state.expanded_circle_index = (!expanded).then_some(index);
            if !expanded && count > 0 {
                selected_item = Some(0);
            }
        }
        Move::Down => target += 1,
        Move::Up => {
            let Some(prev) = pos.checked_sub(1) else {
                cx.stop_propagation();
                return;
            };
            target = prev;
        }
        Move::Tab if in_item => {
            if item_col + 1 < item_inputs.len() {
                selected_item = item;
                item_col += 1;
            } else if let Some(next) = item.map(|i| i + 1).filter(|i| *i < count) {
                selected_item = Some(next);
                item_col = 0;
            } else {
                target += 1;
                col = 0;
            }
        }
        Move::BackTab if in_item => {
            if item_col > 0 {
                selected_item = item;
                item_col -= 1;
            } else if let Some(prev) = item.and_then(|i| i.checked_sub(1)) {
                selected_item = Some(prev);
                item_col = item_inputs.len() - 1;
            } else {
                col = last;
            }
        }
        Move::Tab if col < last => col += 1,
        Move::Tab if expanded && count > 0 => selected_item = Some(0),
        Move::Tab => {
            target += 1;
            col = 0;
        }
        Move::BackTab if col > 0 => col -= 1,
        Move::BackTab => {
            let Some(prev) = pos.checked_sub(1) else {
                return;
            };
            target = prev;
            col = last;
        }
    }
    let Some(&next) = order.get(target) else {
        if matches!(dir, Move::Down) {
            cx.stop_propagation();
        }
        return;
    };
    cx.stop_propagation();
    if inputs[3].read(cx).focus_handle(cx).is_focused(window) {
        app.save_genre_from_input(cx);
    }
    if next != index {
        app.select_circle_index(next, cx);
    }
    let row_h = (40. * f32::from(1u8 << app.state.thumb_scale.min(2))).max(42.) + 9.;
    let mut slot = target;
    if let Some(expanded) = app.state.expanded_circle_index
        && order
            .iter()
            .position(|&i| i == expanded)
            .is_some_and(|i| i < target)
        && let Some(circle) = app
            .state
            .current_event
            .as_ref()
            .and_then(|event| event.document.circles().get(expanded))
    {
        slot += panel_slots(circle.item_count().max(1), row_h);
    }
    if let Some(i) = selected_item {
        if item != selected_item {
            app.state.selected_item_index = Some(i);
            app.sync_item_inputs(cx);
        }
        focus(&item_inputs[item_col], window, cx);
        slot += 1 + ((48. + i as f32 * 30. + 29.) / row_h).floor() as usize;
    } else {
        focus(&inputs[col], window, cx);
    }
    app.circle_scroll
        .scroll_to_item(slot, ScrollStrategy::Nearest);
    cx.notify();
}
