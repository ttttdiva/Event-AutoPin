//! GPUI デスクトップアプリの共通カラー・UI 部品トークン。
//! テンプレート規約に従い、状態に応じた明確なコントラストと最小のアニメーションを保つ。

use eap_core::purchase::PurchaseStatus;
use gpui::{Div, Rgba, Stateful, div, prelude::*, px, rgb};

pub const BG_BASE: u32 = 0x11131a;
pub const BG_SURFACE: u32 = 0x181b25;
pub const BG_ELEVATED: u32 = 0x222634;
pub const BG_HOVER: u32 = 0x2c3144;
pub const BG_INPUT: u32 = 0x0d0f15;
pub const BG_SELECTED: u32 = 0x273554;
pub const BG_COMPLETED: u32 = 0x141720;
pub const BG_OVERLAY_BACKDROP: u32 = 0x000000;

pub const BORDER_SUBTLE: u32 = 0x2a2f42;
pub const BORDER_STRONG: u32 = 0x3e4663;

pub const TEXT_PRIMARY: u32 = 0xe6eaf5;
pub const TEXT_SECONDARY: u32 = 0x9aa4bf;
pub const TEXT_MUTED: u32 = 0x6b7490;

pub const ACCENT: u32 = 0x5b8cff;
pub const ACCENT_HOVER: u32 = 0x739dff;
pub const SUCCESS: u32 = 0x34c77b;
pub const WARNING: u32 = 0xf0b429;
pub const DANGER: u32 = 0xef5b6c;
pub const SKIPPED: u32 = 0x7a849e;
pub const PROGRESS_TRACK: u32 = 0x31384c;

pub const FONT_UI: &str = "Yu Gothic UI";

pub fn status_color(status: PurchaseStatus) -> Rgba {
    match status {
        PurchaseStatus::NotYet => rgb(ACCENT),
        PurchaseStatus::Bought => rgb(SUCCESS),
        PurchaseStatus::CouldntBuy => rgb(DANGER),
        PurchaseStatus::Skipped => rgb(SKIPPED),
    }
}

/// 優先度（`event.json` の 4 値）の表示色。未知の値は「低」の色。
pub fn priority_color_rgb(priority: i64) -> Rgba {
    rgb(eap_core::row_theme::priority_color(priority))
}

/// 行の背景。左端から右端まで連続する不透明なグラデーション（途中で打ち切らない）。
pub fn row_gradient(start: u32, end: u32) -> gpui::Background {
    gpui::linear_gradient(
        90.0,
        gpui::linear_color_stop(rgb(start), 0.0),
        gpui::linear_color_stop(rgb(end), 1.0),
    )
}

pub fn job_state_color(state: &str) -> Rgba {
    match state {
        "done" => rgb(SUCCESS),
        "running" => rgb(ACCENT),
        "queued" | "retry" => rgb(WARNING),
        "failed" => rgb(DANGER),
        _ => rgb(TEXT_MUTED),
    }
}

pub fn btn(id: impl Into<gpui::ElementId>, label: impl Into<gpui::SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .text_color(rgb(TEXT_PRIMARY))
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(BG_HOVER)).border_color(rgb(BORDER_STRONG)))
        .child(label.into())
}

pub fn btn_primary(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(ACCENT))
        .text_color(rgb(0xffffff))
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.bg(rgb(ACCENT_HOVER)))
        .child(label.into())
}

pub fn btn_danger(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(0x3b1a23))
        .border_1()
        .border_color(rgb(DANGER))
        .text_color(rgb(0xffb4be))
        .text_sm()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0x52212e)))
        .child(label.into())
}

pub fn badge(label: impl Into<gpui::SharedString>, color: Rgba) -> Div {
    div()
        .px_2()
        .py(px(2.0))
        .rounded_sm()
        .bg(color.opacity(0.18))
        .border_1()
        .border_color(color.opacity(0.5))
        .text_color(color)
        .text_xs()
        .child(label.into())
}

pub fn panel() -> Div {
    div()
        .bg(rgb(BG_SURFACE))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .rounded_md()
}

/// 選択肢の 1 つ。選ばれているものは枠と背景で示し、文字も変える（色だけに頼らない）。
pub fn choice_chip(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    selected: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py(px(2.0))
        .rounded_md()
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { BORDER_SUBTLE }))
        .bg(rgb(if selected { BG_SELECTED } else { BG_ELEVATED }))
        .text_xs()
        .text_color(rgb(if selected {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        }))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(BG_HOVER)))
        .child(label.into())
}

/// ON/OFF を文字でも示す切替ボタン。
pub fn toggle_chip(id: impl Into<gpui::ElementId>, label: &str, on: bool) -> Stateful<Div> {
    choice_chip(
        id,
        format!("{label}: {}", if on { "ON" } else { "OFF" }),
        on,
    )
}
