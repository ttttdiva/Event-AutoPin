//! 起動を続けられないときに出す小さな通知ウィンドウ（多重起動の拒否など）。
//! 利用者が読んでから閉じるまで残る。主画面は開かない。

use crate::theme::rgb;
use gpui::{Context, IntoElement, Render, Window, div, prelude::*, px};

use crate::theme::{
    BG_BASE, BG_SURFACE, BORDER_SUBTLE, DANGER, FONT_UI, TEXT_PRIMARY, TEXT_SECONDARY, btn_primary,
};

pub struct StartupNotice {
    title: String,
    lines: Vec<String>,
}

impl StartupNotice {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self {
            title: title.into(),
            lines,
        }
    }
}

/// 同じデータルートで、すでに別の Event AutoPin が動いているときの案内。
pub fn already_running(lock_path: &std::path::Path) -> StartupNotice {
    StartupNotice::new(
        "Event AutoPin はすでに起動しています",
        vec![
            "同じデータを 2 つのアプリで同時に編集すると、event.json の保存が競合します。".into(),
            "起動中のアプリを使うか、そちらを終了してから、もう一度起動してください。".into(),
            format!("確認したロック: {}", lock_path.display()),
        ],
    )
}

impl Render for StartupNotice {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font_family(FONT_UI)
            .bg(rgb(BG_BASE))
            .text_color(rgb(TEXT_PRIMARY))
            .p_6()
            .flex()
            .flex_col()
            .justify_center()
            .child(
                div()
                    .p_4()
                    .rounded_md()
                    .bg(rgb(BG_SURFACE))
                    .border_1()
                    .border_color(rgb(DANGER))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.title.clone()),
                    )
                    .children(self.lines.iter().map(|line| {
                        div()
                            .text_sm()
                            .text_color(rgb(TEXT_SECONDARY))
                            .border_color(rgb(BORDER_SUBTLE))
                            .child(line.clone())
                    }))
                    .child(
                        div().flex().justify_end().mt(px(4.0)).child(
                            btn_primary("btn-notice-close", "閉じる")
                                .on_click(cx.listener(|_, _, _, cx| cx.quit())),
                        ),
                    ),
            )
    }
}
