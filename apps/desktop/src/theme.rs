//! GPUI デスクトップアプリの共通カラー・UI 部品トークン。
//! テンプレート規約に従い、状態に応じた明確なコントラストと最小のアニメーションを保つ。

use eap_core::purchase::PurchaseStatus;
use gpui::{Div, Rgba, Stateful, div, prelude::*, px};

pub const BG_SURFACE2: u32 = 0x2a2f3e;
pub const BG_BASE: u32 = 0x111827;
pub const BG_SURFACE: u32 = 0x1a1f2e;
pub const BG_ELEVATED: u32 = 0x1f2937;
pub const BG_HOVER: u32 = 0x282e3b;
pub const BG_INPUT: u32 = 0x1f2937;
pub const BG_SELECTED: u32 = 0x1b3057;
pub const BG_COMPLETED: u32 = 0x323541;
pub const BG_OVERLAY_BACKDROP: u32 = 0x000000;

/// 旧 CSS の 1px の実線は、文字倍率と DPI を掛けて物理ピクセルに
/// 切り捨てる。GPUI の長さには DPI を二重に掛けない。
pub fn css_border(window: &gpui::Window) -> gpui::Pixels {
    let scale = window.scale_factor();
    px((f32::from(window.rem_size()) / 16. * scale).floor().max(1.) / scale)
}

pub const BORDER_SUBTLE: u32 = 0x2c3240;
pub const BORDER_STRONG: u32 = 0x4b5563;

pub const TEXT_PRIMARY: u32 = 0xf3f4f6;
pub const TEXT_SECONDARY: u32 = 0xd1d5db;
pub const TEXT_MUTED: u32 = 0x6b7280;

pub const ACCENT: u32 = 0x60a5fa;
pub const ACCENT_HOVER: u32 = 0x93bbfd;
pub const SUCCESS: u32 = 0x34c77b;
pub const WARNING: u32 = 0xf0b429;
pub const DANGER: u32 = 0xef5b6c;
pub const SKIPPED: u32 = 0x7a849e;
pub const PROGRESS_TRACK: u32 = 0x374151;

pub const FONT_UI: &str = "Segoe UI";

/// WebView2 の基準倍率には、モニターDPIのほかにWindowsの文字サイズが反映される。
/// DPIはGPUIが適用するので、ここではユーザーの文字倍率だけを読む。
pub fn text_scale() -> f32 {
    #[cfg(windows)]
    if let Ok(percent) = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Accessibility")
        .and_then(|key| key.get_u32("TextScaleFactor"))
        && (100..=225).contains(&percent)
    {
        return percent as f32 / 100.;
    }
    1.
}

pub fn status_color(status: PurchaseStatus) -> Rgba {
    match status {
        PurchaseStatus::NotYet => rgb(ACCENT),
        PurchaseStatus::Bought => rgb(SUCCESS),
        PurchaseStatus::CouldntBuy => rgb(DANGER),
        PurchaseStatus::Skipped => rgb(SKIPPED),
    }
}

/// 優先度の値自体はイベントと共有し、色だけをこの端末の設定から取得する。
pub fn priority_color(config: &eap_core::desktop_config::DesktopConfig, priority: i64) -> u32 {
    config
        .extra
        .get("priorityColors")
        .and_then(|colors| colors.get(priority.to_string()))
        .and_then(serde_json::Value::as_str)
        .and_then(eap_core::row_theme::parse_hex)
        .unwrap_or_else(|| eap_core::row_theme::priority_color(priority))
}

pub fn priority_background(
    config: &eap_core::desktop_config::DesktopConfig,
    priority: i64,
) -> Rgba {
    if config.extra.get("priorityColors").is_some() {
        return priority_color_rgb(config, priority).opacity(0.14);
    }
    gpui::rgb(match priority {
        15 => 0xf9d7e0,
        10 => 0xfff3c4,
        11 => 0xddf2df,
        _ => 0xd9effb,
    })
}

pub fn priority_color_rgb(config: &eap_core::desktop_config::DesktopConfig, priority: i64) -> Rgba {
    gpui::rgb(priority_color(config, priority))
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
        .py_1p5()
        .rounded(px(4.))
        .bg(rgb(BG_SURFACE2))
        .text_color(rgb(TEXT_PRIMARY))
        .text_sm()
        .line_height(gpui::rems(1.25))
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .child(label.into())
}
pub fn btn_primary(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
) -> Stateful<Div> {
    btn(id, label).bg(rgb(0x155dfc)).text_color(rgb(0xffffff))
}
pub fn btn_danger(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
) -> Stateful<Div> {
    btn(id, label).bg(rgb(0xe7000b)).text_color(rgb(0xffffff))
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

// 旧 styles.css の :root と html.dark の対応。写真やピンに指定された任意色は変換しない。
thread_local! {
    static LIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
pub fn set_light(light: bool) {
    LIGHT.set(light);
}
pub fn rgb(value: u32) -> Rgba {
    gpui::rgb(if LIGHT.get() {
        match value {
            BG_BASE => 0xf8fafc,
            BG_SURFACE => 0xf1f5f9,
            BG_SURFACE2 | PROGRESS_TRACK => 0xe2e8f0,
            BG_ELEVATED => 0xffffff,
            BG_HOVER => 0xeceef0,
            BG_SELECTED => 0xdbeafe,
            BG_COMPLETED => 0xe2e8f0,
            BORDER_SUBTLE => 0xdfe3e7,
            BORDER_STRONG => 0xcbd5e1,
            TEXT_PRIMARY => 0x1e293b,
            TEXT_SECONDARY => 0x475569,
            TEXT_MUTED => 0x94a3b8,
            ACCENT => 0x2563eb,
            ACCENT_HOVER => 0x1d4ed8,
            0x0d1724 | 0x101c2b => 0xffffff,
            0x182534 => 0xf1f5f9,
            0x33475d => 0xcbd5e1,
            0xb7c4d5 => 0x526175,
            0x80db9b => 0x187641,
            0xf7bd76 => 0xa45917,
            _ => value,
        }
    } else {
        value
    })
}

pub fn scheme() -> eap_core::row_theme::Scheme {
    use eap_core::row_theme::Scheme;
    if LIGHT.get() {
        Scheme::Light
    } else {
        Scheme::Dark
    }
}
