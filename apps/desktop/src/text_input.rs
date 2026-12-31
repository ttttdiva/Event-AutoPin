//! GPUI ネイティブテキスト入力部品。
//! 日本語 IME（`EntityInputHandler`）・クリップボード・選択・マスク表示（API キー用）に対応する。

use std::ops::Range;

use crate::theme::rgb;
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div,
    fill, point, prelude::*, px, relative, rems, rgba, size,
};

use crate::theme::{ACCENT, BG_INPUT, BORDER_STRONG, TEXT_MUTED, TEXT_PRIMARY};

actions!(
    eap_text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Submit,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some("EapTextInput")),
        KeyBinding::new("delete", Delete, Some("EapTextInput")),
        KeyBinding::new("left", Left, Some("EapTextInput")),
        KeyBinding::new("right", Right, Some("EapTextInput")),
        KeyBinding::new("shift-left", SelectLeft, Some("EapTextInput")),
        KeyBinding::new("shift-right", SelectRight, Some("EapTextInput")),
        KeyBinding::new("ctrl-a", SelectAll, Some("EapTextInput")),
        KeyBinding::new("home", Home, Some("EapTextInput")),
        KeyBinding::new("end", End, Some("EapTextInput")),
        KeyBinding::new("ctrl-v", Paste, Some("EapTextInput")),
        KeyBinding::new("ctrl-c", Copy, Some("EapTextInput")),
        KeyBinding::new("ctrl-x", Cut, Some("EapTextInput")),
        KeyBinding::new("enter", Submit, Some("EapTextInput")),
    ]);
}

#[derive(Debug, Clone)]
pub enum TextInputEvent {
    Changed(String),
    Submitted(String),
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    masked: bool,
    large: bool,
    compact_cell: bool,
    item_cell: bool,
    small_field: bool,
    textarea_rows: usize,
    resize_start: Option<(Pixels, f32)>,
    memo_height: Option<f32>,
    thumb_start: Option<(Pixels, usize)>,
    scroll_row: Option<usize>,
    crawl_field: bool,
    output_path: bool,
    preserve_lines: bool,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    is_selecting: bool,
    visual_rows: Vec<Range<usize>>,
    visible_row: usize,
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            masked: false,
            large: false,
            compact_cell: false,
            item_cell: false,
            small_field: false,
            textarea_rows: 1,
            resize_start: None,
            memo_height: None,
            thumb_start: None,
            scroll_row: None,
            crawl_field: false,
            output_path: false,
            preserve_lines: false,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            is_selecting: false,
            visual_rows: Vec::new(),
            visible_row: 0,
        }
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        let text = value.into();
        let len = text.len();
        self.content = text.into();
        self.scroll_x = px(0.);
        self.scroll_row = None;
        self.is_selecting = false;
        self.selected_range = len..len;
        self
    }

    pub(crate) fn preserve_lines(mut self) -> Self {
        self.preserve_lines = true;
        self
    }

    pub(crate) fn event_memo(mut self) -> Self {
        self.preserve_lines = true;
        self.textarea_rows = 3;
        self.memo_height = Some(66.);
        self
    }

    fn multiline(&self) -> bool {
        self.preserve_lines && (self.crawl_field || self.memo_height.is_some())
    }

    fn row_height(&self) -> f32 {
        if self.crawl_field { 18. } else { 16. }
    }

    pub(crate) fn compact_cell(&mut self) {
        self.compact_cell = true;
    }

    pub(crate) fn small_field(mut self) -> Self {
        self.small_field = true;
        self
    }
    pub(crate) fn item_cell(&mut self) {
        self.item_cell = true;
    }
    pub(crate) fn output_path(mut self) -> Self {
        self.output_path = true;
        self
    }

    pub(crate) fn crawl_field(mut self) -> Self {
        self.crawl_field = true;
        self
    }

    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    pub fn masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    pub fn text(&self) -> &str {
        self.content.as_ref()
    }

    pub fn set_text(&mut self, value: impl Into<String>, cx: &mut Context<Self>) {
        let text = value.into();
        let len = text.len();
        self.content = text.into();
        self.scroll_x = px(0.);
        self.scroll_row = None;
        self.is_selecting = false;
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set_text(String::new(), cx);
        cx.emit(TextInputEvent::Changed(String::new()));
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .char_indices()
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .char_indices()
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.scroll_row = None;
        let clamped = offset.min(self.content.len());
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.scroll_row = None;
        let clamped = offset.min(self.content.len());
        if self.selection_reversed {
            self.selected_range.start = clamped;
        } else {
            self.selected_range.end = clamped;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    pub(crate) fn focus_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.move_to(0, window, cx);
    }

    pub(crate) fn focus_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_start(window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    /// 未選択行に最初のクリックが届いた時点では、前の行のレイアウトが残っている。
    /// クリックしたセルの実測位置から、現在の内容に対応するカーソル位置を求める。
    pub(crate) fn click_cell(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let style = window.text_style();
        let text: SharedString = self.content.replace(['\n', '\r'], " ").into();
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let size = window.rem_size() * 0.875;
        let line = window.text_system().shape_line(text, size, &[run], None);
        self.scroll_x = px(0.);
        self.scroll_row = None;
        self.is_selecting = true;
        self.move_to(line.closest_index_for_x(x), window, cx);
    }

    pub(crate) fn composing(&self) -> bool {
        self.marked_range.is_some()
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let value = if self.preserve_lines {
                text.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                text.replace(['\r', '\n'], " ")
            };
            self.replace_text_in_range(None, &value, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.masked
            && !self.selected_range.is_empty()
            && let Some(slice) = self.content.get(self.selected_range.clone())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(slice.to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            if !self.masked
                && let Some(slice) = self.content.get(self.selected_range.clone())
            {
                cx.write_to_clipboard(ClipboardItem::new_string(slice.to_string()));
            }
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline() {
            self.replace_text_in_range(None, "\n", window, cx);
            return;
        }
        cx.emit(TextInputEvent::Submitted(self.content.to_string()));
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        window.focus(&self.focus_handle, cx);
        let idx = self.index_for_mouse_position(event.position);
        if event.click_count >= 3 || (self.masked && event.click_count == 2) {
            self.select_all(&SelectAll, window, cx);
        } else if event.click_count == 2 && !self.content.is_empty() {
            let mut start = idx.min(self.content.len());
            if start == self.content.len() {
                start = self
                    .content
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
            }
            let group = |ch: char| (ch.is_alphanumeric() || ch == '_', ch.is_whitespace());
            let class = self.content[start..].chars().next().map(group);
            let end = start
                + self.content[start..]
                    .chars()
                    .take_while(|&ch| Some(group(ch)) == class)
                    .map(char::len_utf8)
                    .sum::<usize>();
            let start = start
                - self.content[..start]
                    .chars()
                    .rev()
                    .take_while(|&ch| Some(group(ch)) == class)
                    .map(char::len_utf8)
                    .sum::<usize>();
            self.move_to(start, window, cx);
            self.select_to(end, window, cx);
        } else if event.modifiers.shift {
            self.select_to(idx, window, cx);
        } else {
            self.move_to(idx, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
        self.resize_start = None;
        self.thumb_start = None;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((y, first)) = self.thumb_start {
            let track = window.rem_size() * (self.row_height() * self.textarea_rows as f32 / 16.);
            let delta = (event.position.y - y) / track * self.visual_rows.len() as f32;
            self.scroll_row = Some(
                first
                    .saturating_add_signed(delta.round() as isize)
                    .min(self.visual_rows.len().saturating_sub(self.textarea_rows)),
            );
            cx.notify();
        } else if let Some((y, start)) = self.resize_start {
            let delta = (event.position.y - y) / window.rem_size() * 16.;
            if let Some(height) = &mut self.memo_height {
                *height = (start + delta).clamp(48., 160.);
                self.textarea_rows = ((*height - 18.) / 16.).floor().max(1.) as usize;
            } else {
                self.textarea_rows = (start + delta / self.row_height()).round().max(1.) as usize;
            }

            cx.notify();
        } else if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn move_row(
        &mut self,
        delta: isize,
        select: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.content.is_empty() {
            return;
        }
        let current = self
            .visual_rows
            .iter()
            .rposition(|row| row.start <= self.cursor_offset())
            .unwrap_or(0);
        let row = current.saturating_add_signed(delta);
        let Some(target) = self.visual_rows.get(row) else {
            return;
        };
        let Some(line) = &self.last_layout else {
            return;
        };
        let x = line.x_for_index(self.cursor_offset())
            - line.x_for_index(self.visual_rows[current].start);
        let index = line
            .closest_index_for_x(line.x_for_index(target.start) + x)
            .clamp(target.start, target.end);
        if select {
            self.select_to(index, window, cx);
        } else {
            self.move_to(index, window, cx);
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return self.content.len();
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() && self.visual_rows.is_empty() {
            return self.content.len();
        }
        if !self.visual_rows.is_empty() {
            let n = ((position.y - bounds.top()) / bounds.size.height) as usize;
            let row = &self.visual_rows[(self.visible_row + n).min(self.visual_rows.len() - 1)];
            return line
                .closest_index_for_x(position.x - bounds.left() + line.x_for_index(row.start))
                .clamp(row.start, row.end);
        }
        let idx = line.closest_index_for_x(position.x - bounds.left() + self.scroll_x);
        if self.masked {
            let char_idx = idx / '•'.len_utf8();
            self.content
                .char_indices()
                .nth(char_idx)
                .map_or(self.content.len(), |(b, _)| b)
        } else {
            idx.min(self.content.len())
        }
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn display_offset(&self, byte_offset: usize) -> usize {
        if !self.masked {
            return byte_offset.min(self.content.len());
        }
        let chars_before = self
            .content
            .get(..byte_offset.min(self.content.len()))
            .map_or(0, |s| s.chars().count());
        chars_before * '•'.len_utf8()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        self.content.get(range).map(str::to_string)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let start = range.start.min(self.content.len());
        let end = range.end.min(self.content.len()).max(start);
        let mut updated = String::with_capacity(self.content.len() + new_text.len());
        updated.push_str(&self.content[..start]);
        updated.push_str(new_text);
        updated.push_str(&self.content[end..]);
        self.scroll_row = None;
        self.content = updated.clone().into();
        let next = start + new_text.len();
        self.selected_range = next..next;
        self.selection_reversed = false;
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed(updated));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let start = range.start.min(self.content.len());
        let end = range.end.min(self.content.len()).max(start);
        let mut updated = String::with_capacity(self.content.len() + new_text.len());
        updated.push_str(&self.content[..start]);
        updated.push_str(new_text);
        updated.push_str(&self.content[end..]);
        self.scroll_row = None;
        self.content = updated.clone().into();
        self.marked_range = (!new_text.is_empty()).then_some(start..start + new_text.len());

        let insertion_start_utf16 = self.offset_to_utf16(start);
        let inserted_len_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_len_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_len_utf16)),
                )
            })
            .unwrap_or_else(|| start + new_text.len()..start + new_text.len());
        self.selection_reversed = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed(updated));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let start = self.display_offset(range.start);
        let end = self.display_offset(range.end);
        if let Some(index) = self.visual_rows.iter().rposition(|r| r.start <= start) {
            let row = &self.visual_rows[index];
            let x = bounds.left() - last_layout.x_for_index(row.start);
            let y = bounds.top() + bounds.size.height * (index as f32 - self.visible_row as f32);
            return Some(Bounds::from_corners(
                point(x + last_layout.x_for_index(start), y),
                point(
                    x + last_layout.x_for_index(end.min(row.end)),
                    y + bounds.size.height,
                ),
            ));
        }
        Some(Bounds::from_corners(
            point(
                bounds.left() - self.scroll_x + last_layout.x_for_index(start),
                bounds.top(),
            ),
            point(
                bounds.left() - self.scroll_x + last_layout.x_for_index(end),
                bounds.bottom(),
            ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.last_bounds?.localize(&point)?;
        let actual = self.index_for_mouse_position(point);
        Some(self.offset_to_utf16(actual))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    visual_rows: Vec<Range<usize>>,
    visible_row: usize,
    clip_width: Pixels,
    scroll_x: Pixels,
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let selected_range = input.selected_range.clone();
        let cursor_idx = input.display_offset(input.cursor_offset());
        let style = window.text_style();

        let (display_text, text_color): (SharedString, _) = if input.content.is_empty() {
            (
                if input.compact_cell {
                    SharedString::default()
                } else {
                    input.placeholder.clone()
                },
                rgb(TEXT_PRIMARY).opacity(0.5).into(),
            )
        } else if input.masked {
            (
                "•".repeat(input.content.chars().count()).into(),
                style.color,
            )
        } else {
            // URL 欄は改行を保存したまま、描画時だけ同じバイト数の空白にする。
            let display = if input.content.contains(['\n', '\r']) {
                input.content.replace(['\r', '\n'], " ").into()
            } else {
                input.content.clone()
            };
            (display, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if !input.masked
            && let Some(marked) = input.marked_range.as_ref()
            && marked.end <= display_text.len()
        {
            vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        // 旧版の rows=1 の textarea。改行と折り返しを区別し、保存文字列には折り返しを入れない。
        let mut visual_rows = Vec::new();
        if input.multiline()
            && !display_text.is_empty()
            && let Ok(lines) = window.text_system().shape_text(
                if input.content.is_empty() {
                    display_text.clone()
                } else {
                    input.content.clone()
                },
                font_size,
                &runs,
                Some(bounds.size.width.max(px(1.))),
                None,
            )
        {
            let mut base = 0;
            for wrapped in lines {
                let mut start = base;
                for boundary in &wrapped.wrap_boundaries {
                    let end = base
                        + wrapped.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix]
                            .index;
                    visual_rows.push(start..end);
                    start = end;
                }
                visual_rows.push(start..base + wrapped.len());
                base += wrapped.len() + 1;
            }
        }
        let caret_row = if input.focus_handle.is_focused(window) {
            visual_rows
                .iter()
                .rposition(|r| r.start <= cursor_idx)
                .unwrap_or(0)
        } else {
            0
        };
        let visible_row = input
            .scroll_row
            .unwrap_or_else(|| {
                if input.focus_handle.is_focused(window) {
                    input
                        .visible_row
                        .min(caret_row)
                        .max((caret_row + 1).saturating_sub(input.textarea_rows))
                } else {
                    0
                }
            })
            .min(visual_rows.len().saturating_sub(input.textarea_rows));
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        // 文字の描画、ドラッグ選択、IME 候補位置の原点を同じだけずらす。
        let visible = visual_rows.get(visible_row);
        let scroll_x = if let Some(row) = visible {
            line.x_for_index(row.start)
        } else if input.focus_handle.is_focused(window) && !input.content.is_empty() {
            let visible = (bounds.size.width - px(1.5)).max(px(0.));
            let caret = line.x_for_index(cursor_idx);
            input
                .scroll_x
                .min(caret)
                .min(line.width - visible)
                .max(caret - visible)
                .max(px(0.))
        } else {
            px(0.)
        };
        let left = bounds.left() - scroll_x;
        let (selection, cursor) = if selected_range.is_empty() {
            let cursor_x = if input.content.is_empty() {
                px(0.0)
            } else {
                line.x_for_index(cursor_idx)
            };
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(left + cursor_x, bounds.top()),
                        size(px(1.5), bounds.bottom() - bounds.top()),
                    ),
                    rgb(ACCENT),
                )),
            )
        } else {
            let start_x = line.x_for_index(input.display_offset(selected_range.start));
            let end_x = line.x_for_index(input.display_offset(selected_range.end));
            (
                Some(fill(
                    Bounds::from_corners(
                        point(left + start_x, bounds.top()),
                        point(left + end_x, bounds.bottom()),
                    ),
                    rgba(0x5b8cff55),
                )),
                None,
            )
        };

        let clip_width = visible.map_or(bounds.size.width, |row| {
            (line.x_for_index(row.end) - scroll_x + px(1.5)).min(bounds.size.width)
        });
        PrepaintState {
            visual_rows,
            visible_row,
            clip_width,
            scroll_x,
            line: Some(line),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        // 折り返しと改行は保存文字列のバイト範囲で保持し、表示行ごとにクリップする。
        if !prepaint.visual_rows.is_empty()
            && let Some(line) = prepaint.line.take()
        {
            let input = self.input.read(cx);
            let rows = input.textarea_rows;
            let selection = input.selected_range.clone();
            let caret = input.cursor_offset();
            let caret_row = prepaint
                .visual_rows
                .iter()
                .rposition(|r| r.start <= caret)
                .unwrap_or(0);
            let height = bounds.size.height;
            for (offset, row) in prepaint
                .visual_rows
                .iter()
                .skip(prepaint.visible_row)
                .take(rows)
                .enumerate()
            {
                let top = bounds.top() + height * offset as f32;
                let left = bounds.left() - line.x_for_index(row.start);
                let width = (line.x_for_index(row.end) - line.x_for_index(row.start))
                    .min(bounds.size.width);
                let mask = Bounds::new(point(bounds.left(), top), size(width, height));
                window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
                    if selection.start < row.end && selection.end > row.start {
                        window.paint_quad(fill(
                            Bounds::from_corners(
                                point(left + line.x_for_index(selection.start.max(row.start)), top),
                                point(
                                    left + line.x_for_index(selection.end.min(row.end)),
                                    top + height,
                                ),
                            ),
                            rgba(0x5b8cff55),
                        ));
                    }
                    let _ = line.paint(
                        point(left, top),
                        height,
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                });
                if focus_handle.is_focused(window)
                    && selection.is_empty()
                    && caret_row == prepaint.visible_row + offset
                {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(left + line.x_for_index(caret), top),
                            size(px(1.5), height),
                        ),
                        rgb(ACCENT),
                    ));
                }
            }
            self.input.update(cx, |input, cx| {
                if (input.visual_rows.len() > input.textarea_rows)
                    != (prepaint.visual_rows.len() > input.textarea_rows)
                {
                    cx.notify();
                }
                input.visual_rows = std::mem::take(&mut prepaint.visual_rows);
                input.visible_row = prepaint.visible_row;
                input.last_layout = Some(line);
                input.last_bounds = Some(bounds);
                input.scroll_x = prepaint.scroll_x;
            });
            return;
        }
        window.with_content_mask(
            Some(gpui::ContentMask {
                bounds: Bounds::new(bounds.origin, size(prepaint.clip_width, bounds.size.height)),
            }),
            |window| {
                if let Some(selection) = prepaint.selection.take() {
                    window.paint_quad(selection);
                }
                if let Some(line) = prepaint.line.take() {
                    let _ = line.paint(
                        point(bounds.left() - prepaint.scroll_x, bounds.top()),
                        window.line_height(),
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                    if focus_handle.is_focused(window)
                        && let Some(cursor) = prepaint.cursor.take()
                    {
                        window.paint_quad(cursor);
                    }
                    self.input.update(cx, |input, _| {
                        input.visual_rows = std::mem::take(&mut prepaint.visual_rows);
                        input.visible_row = prepaint.visible_row;
                        input.last_layout = Some(line);
                        input.last_bounds = Some(bounds);
                        input.scroll_x = prepaint.scroll_x;
                    });
                }
            },
        );
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let multiline = self.multiline();
        let overflow = self.visual_rows.len() > self.textarea_rows;
        div()
            .relative()
            .w_full()
            .key_context("EapTextInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .when(multiline, |d| {
                d.on_action(
                    cx.listener(|this, _: &crate::app::ToggleCircleExpand, window, cx| {
                        if this.marked_range.is_none() {
                            this.submit(&Submit, window, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_action(cx.listener(|this, _: &crate::app::CirclePrev, window, cx| {
                    if this.marked_range.is_none() {
                        this.move_row(-1, false, window, cx);
                    }
                }))
                .on_action(cx.listener(
                    |this, _: &crate::app::CircleNext, window, cx| {
                        if this.marked_range.is_none() {
                            this.move_row(1, false, window, cx);
                        }
                    },
                ))
            })
            .when(multiline, |d| {
                d.on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    let delta = match event.keystroke.key.as_str() {
                        "up" => -1,
                        "down" => 1,
                        _ => return,
                    };
                    if this.marked_range.is_none() {
                        this.move_row(delta, event.keystroke.modifiers.shift, window, cx);
                        cx.stop_propagation();
                    }
                }))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .when(
                self.resize_start.is_none() && self.thumb_start.is_none(),
                |d| d.on_mouse_move(cx.listener(Self::on_mouse_move)),
            )
            .when(
                self.resize_start.is_some() || self.thumb_start.is_some(),
                |d| {
                    let input = cx.weak_entity();
                    d.child(
                        gpui::canvas(
                            |_, _, _| {},
                            move |_, _, window, _| {
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, window, cx| {
                                        if phase.capture() {
                                            let _ = input.update(cx, |this, cx| {
                                                this.on_mouse_move(event, window, cx)
                                            });
                                        }
                                    },
                                );
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                },
            )
            .px(rems(if self.compact_cell {
                0.
            } else if self.large {
                0.75
            } else {
                0.5
            }))
            .py(rems(if self.compact_cell {
                0.
            } else if self.large {
                0.5
            } else {
                0.25
            }))
            .h(if self.compact_cell {
                window.rem_size() * 1.375
            } else if self.large {
                window.rem_size() * 2.625
            } else {
                window.rem_size() * 1.75 + crate::theme::css_border(window) * 2.
            })
            .rounded(rems(if self.crawl_field { 5. / 16. } else { 4. / 16. }))
            .bg(rgb(if self.crawl_field { 0x101c2b } else { BG_INPUT }))
            .border(crate::theme::css_border(window))
            .border_color(if focused {
                rgb(ACCENT)
            } else {
                rgb(BORDER_STRONG)
            })
            .text_color(rgb(TEXT_PRIMARY))
            .text_size(rems(if self.large { 1.0 } else { 0.875 }))
            .line_height(rems(if self.large { 1.5 } else { 1.25 }))
            .when(self.item_cell, |d| {
                d.h(window.rem_size() * 1.5 + crate::theme::css_border(window) * 2.)
                    .px_1p5()
                    .py(rems(2. / 16.))
            })
            .when(self.small_field, |d| {
                d.h(window.rem_size() * 1.5 + crate::theme::css_border(window) * 2.)
                    .text_xs()
                    .line_height(rems(1.))
            })
            .when(self.crawl_field, |d| {
                d.px(rems(7. / 16.))
                    .py(rems(5. / 16.))
                    .text_size(rems(0.75))
                    .line_height(rems(if self.preserve_lines { 18. / 16. } else { 1. }))
                    .border_color(rgb(if focused { ACCENT } else { 0x33475d }))
                    .when(self.output_path, |d| {
                        d.h(rems(28. / 16.))
                            .py(rems(3. / 16.))
                            .line_height(rems(1.25))
                    })
                    .when(self.small_field, |d| {
                        d.h(rems(26. / 16.))
                            .px(rems(5. / 16.))
                            .py(rems(2. / 16.))
                            .line_height(rems(1.25))
                    })
            })
            .when(
                self.preserve_lines && !self.compact_cell && !self.crawl_field,
                |d| d.h_full().p_2().text_xs().line_height(rems(1.)),
            )
            // 旧版の password は通常入力の背景・枠・paddingの指定対象外。
            .when(self.masked, |d| {
                d.p_0()
                    .h(rems(1.25))
                    .border_0()
                    .rounded_none()
                    .bg(rgba(0))
                    .when(focused, |d| d.border_1().border_color(rgb(ACCENT)))
            })
            .when((self.large || self.item_cell) && focused, |d| {
                d.shadow(vec![gpui::BoxShadow {
                    inset: false,
                    color: rgb(0x2b7fff).into(),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(if self.item_cell { 1. } else { 2. }),
                }])
            })
            .overflow_hidden()
            .when(multiline, |d| {
                let height = self.memo_height.map_or_else(
                    || window.rem_size() * ((12. + 18. * self.textarea_rows as f32) / 16.),
                    |height| window.rem_size() * ((height - 2.) / 16.) + px(2.),
                );
                d.h(height)
                    .flex_none()
                    .when(overflow, |d| {
                        d.pr(rems(if self.crawl_field {
                            22. / 16.
                        } else {
                            23. / 16.
                        }))
                    })
                    .on_scroll(cx.listener(|this, ev: &gpui::ScrollEvent, _, cx| {
                        if ev.modifiers.control {
                            return;
                        }
                        let dy = match ev.delta {
                            gpui::ScrollDelta::Lines(p) => p.y,
                            gpui::ScrollDelta::Pixels(p) => f32::from(p.y),
                        };
                        let last = this.visual_rows.len().saturating_sub(this.textarea_rows);
                        let next = this
                            .visible_row
                            .saturating_add_signed(-dy.signum() as isize)
                            .min(last);
                        if dy != 0. && next != this.visible_row {
                            this.scroll_row = Some(next);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
            })
            .child(TextElement { input: cx.entity() })
            .when(multiline, |d| {
                let max = self.visual_rows.len().saturating_sub(self.textarea_rows);
                let fraction = self.textarea_rows as f32 / self.visual_rows.len().max(1) as f32;
                d.when(overflow && self.textarea_rows == 1, |d| {
                    let arrows = [("▲", -1isize), ("▼", 1isize)];
                    d.child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .w(rems(0.85))
                            .bg(rgb(0x2c2c2c))
                            .flex()
                            .flex_col()
                            .children(arrows.into_iter().map(|(symbol, delta)| {
                                div()
                                    .w_full()
                                    .text_center()
                                    .text_size(rems(0.5))
                                    .line_height(rems(0.55))
                                    .text_color(rgb(0x9f9f9f))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.scroll_row = Some(
                                                this.visible_row
                                                    .saturating_add_signed(delta)
                                                    .min(max),
                                            );
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    )
                                    .child(symbol)
                            })),
                    )
                })
                .when(overflow && self.textarea_rows > 1, |d| {
                    d.child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom(rems(0.8))
                            .w(rems(0.85))
                            .bg(rgb(0x2c2c2c))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    this.thumb_start = Some((ev.position.y, this.visible_row));
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(rems(0.15))
                                    .top(relative(
                                        (1. - fraction) * self.visible_row as f32
                                            / max.max(1) as f32,
                                    ))
                                    .h(relative(fraction))
                                    .w(rems(0.55))
                                    .rounded_full()
                                    .bg(rgb(0x9f9f9f)),
                            ),
                    )
                })
                .child(
                    div()
                        .id("resize-textarea")
                        .absolute()
                        .bottom_0()
                        .right_0()
                        .size(rems(0.7))
                        .cursor(CursorStyle::ResizeUpDown)
                        .text_xs()
                        .line_height(rems(0.8))
                        .text_color(rgb(TEXT_MUTED))
                        .child("◢")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                this.resize_start = Some((
                                    ev.position.y,
                                    this.memo_height.unwrap_or(this.textarea_rows as f32),
                                ));
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        ),
                )
            })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
