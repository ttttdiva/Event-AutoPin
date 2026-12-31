pub mod catalog_notices;
pub mod circles;
pub mod history;
pub mod image_viewer;
pub mod map;
pub mod mobile;
pub mod queue;
pub(crate) mod select;
pub mod settings;

use crate::app::EventAutoPinApp;
use crate::theme::{BG_HOVER, BG_SURFACE2, BORDER_STRONG, TEXT_PRIMARY, TEXT_SECONDARY, rgb};
use gpui::{Context, Div, Stateful, div, prelude::*};

pub(super) fn help_trigger(
    id: &'static str,
    help_text: &'static str,
    cx: &mut Context<EventAutoPinApp>,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(gpui::rems(1.75))
        .h(gpui::rems(1.75))
        .flex_none()
        .rounded_full()
        .bg(rgb(BG_SURFACE2))
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .text_xs()
        .line_height(gpui::rems(0.75))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(TEXT_SECONDARY))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(BG_HOVER)).text_color(rgb(TEXT_PRIMARY)))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_help_popover(help_text, cx);
        }))
        .child("?")
}
