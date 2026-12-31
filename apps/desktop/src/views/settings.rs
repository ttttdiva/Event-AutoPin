//! 設定。旧版の2列フォームを保ち、追加の項目は詳細設定にまとめる。

use crate::text_input::TextInput;
#[cfg(not(windows))]
use crate::text_input::TextInputEvent;
use crate::theme::priority_color;
use crate::theme::rgb;
use eap_core::desktop_config::DesktopConfig;
use eap_core::llm_settings::{
    GROK_SEARCH_MODES, PROVIDERS, ROLES, Slot, Which, efforts_for, model_suggestions, role_label,
};
use eap_core::row_theme::{PRIORITY_OPTIONS, to_hex};
use eap_pipeline::model_catalog::CatalogModel;
use eap_store::env_file::EnvKeys;
use gpui::Entity;
use gpui::{Context, Div, IntoElement, Window, div, prelude::*, px, rems};
use serde_json::Value;

use crate::app::EventAutoPinApp;
use crate::features::{CatalogState, UpdateState};
use crate::settings_model::ProbeState;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_INPUT, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_primary,
    panel,
};

const HELP_CATALOG: &str = ".env に設定済みの API キーで各プロバイダーのモデル一覧を 1 回だけ取得します（モデル推論は実行しません）。\n取得できた一覧は AI 設定の「取得済み」候補に表示されます。";
const HELP_AI_ROLES: &str = "config.yaml の各用途（画像解析・投稿解析等）で使う LLM プロバイダー・モデル・推論強度を設定します。\n予備候補をオンにすると主候補失敗時にフォールバックします。";
const HELP_GROK: &str = "config.yaml の use_grok_search / grok_search_mode を設定します。\nON/OFF や方式を切り替えると即時保存されます。「疎通確認」は送信せずに利用可否だけを確認します。";
const HELP_CONFIG_YAML: &str = "フォームに無い config.yaml のキーを直接追記・更新します。\n既存の未知キーと順序を保持したまま安全にマージ保存します。";
const HELP_EVENT_MONITOR: &str = ".env の EVENT_AUTOPIN_EVENT_MONITOR_PATH を設定します。\nEventMonitor チェックアウトの絶対パス（配下に venv の Python と src/event_post_candidates.py が必要）を指定してください。空にして保存すると連携を無効化します。";
const HELP_COOKIE: &str = "プロジェクトの cookies/ フォルダに Netscape 形式の .txt（最大 2MB）を置くと実行時に自動検出します。\n実際のログインは行わず、ファイル名・Cookie 値は画面にもログにも出力しません。\n取得コマンドはブラウザの Console で実行して保存します（HttpOnly Cookie は取得対象外）。";

fn section_header_with_help(
    title: &'static str,
    help_id: &'static str,
    help_text: &'static str,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    div().child(
        div()
            .id(help_id)
            .cursor_pointer()
            .text_sm()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(title)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_help_popover(help_text, cx))),
    )
}

fn radio_field(
    id: impl Into<gpui::ElementId>,
    label: impl std::fmt::Display,
    selected: bool,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .text_sm()
        .text_color(rgb(if selected {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        }))
        .child(format!("{} {label}", if selected { "◉" } else { "○" }))
}

fn check(id: impl Into<gpui::ElementId>, label: &str, on: bool) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .text_sm()
        .child(format!("{} {label}", if on { "☑" } else { "☐" }))
}

fn caption(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(rgb(TEXT_MUTED))
        .child(text.into())
}

/// 設定した role・候補・選択肢から作る要素 ID（画面内で一意）。
fn chip_id(role: usize, slot: usize, group: usize, index: usize) -> usize {
    role * 10_000 + slot * 1_000 + group * 100 + index
}

#[derive(Clone, Copy)]
enum AdvancedTarget {
    Role(usize),
    Catalog,
    Grok,
    Cookie,
    EventMonitor,
    Yaml,
}

impl AdvancedTarget {
    fn panel(self, cx: &mut Context<EventAutoPinApp>) -> Div {
        panel().on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.settings_form.menu = Some((self, ev.position));
                cx.notify();
            }),
        )
    }

    fn menu(
        self,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<EventAutoPinApp>,
    ) -> impl IntoElement {
        let choices: &[&'static str] = match self {
            Self::Role(_) => &["この設定を保存", "保存済みに戻す", "既定値を入れる"],
            Self::Catalog => &["モデル一覧を更新"],
            Self::Grok => &["疎通確認"],
            Self::Cookie => &["Cookieフォルダを再確認", "取得コマンドをコピー"],
            Self::EventMonitor => &["保存"],
            Self::Yaml => &["マージ保存"],
        };
        gpui::deferred(
            gpui::anchored().position(position).snap_to_window().child(
                div()
                    .occlude()
                    .w(px(220.))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .bg(rgb(BG_ELEVATED))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.settings_form.menu = None;
                        cx.notify();
                    }))
                    .children(choices.iter().enumerate().map(|(index, &label)| {
                        div()
                            .id(("advanced-choice", index))
                            .px_3()
                            .py_1()
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(BG_HOVER)))
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings_form.menu = None;
                                self.apply(index, this, cx);
                                cx.notify();
                            }))
                    })),
            ),
        )
    }

    fn apply(self, index: usize, this: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
        match self {
            Self::Role(role) => match index {
                0 => this.save_role_from_inputs(role, cx),
                1 => {
                    this.state.reload_settings();
                    this.sync_role_inputs(role, cx);
                }
                _ => {
                    if let Some(draft) = this.state.settings.roles.get_mut(role) {
                        draft.fill_defaults();
                    }
                    this.sync_role_inputs(role, cx);
                }
            },
            Self::Catalog => this.run_catalog_fetch(cx),
            Self::Grok => this.run_grok_probe(cx),
            Self::Cookie if index == 0 => this.state.refresh_cookie_status(),
            Self::Cookie => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    eap_store::cookie::CONSOLE_COMMAND.to_string(),
                ));
                this.state
                    .set_info("Cookie取得コマンドをコピーしました（コマンド文字列のみ）");
            }
            Self::EventMonitor => this.save_event_monitor_from_input(cx),
            Self::Yaml => {
                let patch = this.cfg_yaml_patch_input.read(cx).text().to_owned();
                if patch.trim().is_empty() {
                    this.state.set_error("更新する YAML キーを入力してください");
                    return;
                }
                match this.state.save_config_yaml_patch(&patch) {
                    Ok(()) => {
                        this.cfg_yaml_patch_input.update(cx, |i, cx| i.clear(cx));
                        this.state.set_info("config.yaml へマージ保存しました");
                    }
                    Err(e) => this.state.set_error(format!("YAML 保存エラー: {e}")),
                }
            }
        }
    }
}

pub struct SettingsForm {
    menu: Option<(AdvancedTarget, gpui::Point<gpui::Pixels>)>,
    root: Entity<TextInput>,
    model_path: Entity<TextInput>,
    venv: Entity<TextInput>,
    hf: Entity<TextInput>,
    revision: Entity<TextInput>,
    selections: [String; 3],
    select_focus: [gpui::FocusHandle; 3],
    open: Option<(usize, gpui::Bounds<gpui::Pixels>)>,
    colors: bool,
    #[cfg(windows)]
    choosing: bool,
    #[cfg(windows)]
    custom_colors: [u32; 16],
    #[cfg(not(windows))]
    picker: Option<(i64, gpui::Bounds<gpui::Pixels>)>,
    #[cfg(not(windows))]
    hex: Entity<TextInput>,
    search: bool,
    search_focus: gpui::FocusHandle,
    jobs: bool,
    advanced: bool,
}

impl SettingsForm {
    pub fn new(cfg: &DesktopConfig, cx: &mut Context<EventAutoPinApp>) -> Self {
        #[cfg(not(windows))]
        let hex = cx.new(|cx| TextInput::new("#rrggbb", cx));
        #[cfg(not(windows))]
        cx.subscribe(&hex, |this, _, event: &TextInputEvent, cx| {
            let Some((priority, _)) = this.settings_form.picker else {
                return;
            };
            let (TextInputEvent::Changed(value) | TextInputEvent::Submitted(value)) = event;
            let normalized = format!("#{}", value.trim().trim_start_matches('#'));
            if let Some(color) = eap_core::row_theme::parse_hex(&normalized) {
                if priority_color(&this.state.desktop_config, priority) != color {
                    save_priority_color(this, Some((priority, color)), cx);
                }
                if matches!(event, TextInputEvent::Submitted(_)) {
                    this.settings_form.picker = None;
                }
            } else if matches!(event, TextInputEvent::Submitted(_)) {
                this.state.set_error("色は #rrggbb 形式で入力してください");
            }
            cx.notify();
        })
        .detach();
        let mut field = |placeholder: &'static str, value: &str| {
            cx.new(|cx| TextInput::new(placeholder, cx).with_value(value))
        };
        Self {
            root: field("", &cfg.project_root),
            model_path: field(
                r"例: <model-directory>\\Unlimited-OCR",
                &cfg.unlimited_ocr_model_path,
            ),
            venv: field("空欄: temp/unlimited_ocr_venv", &cfg.unlimited_ocr_venv),
            hf: field("空欄: temp/hf_cache", &cfg.unlimited_ocr_hf_home),
            revision: field("", &cfg.unlimited_ocr_revision),
            select_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            selections: [
                cfg.unlimited_ocr_device.clone(),
                cfg.unlimited_ocr_mode.clone(),
                cfg.unlimited_ocr_strategy.clone(),
            ],
            open: None,
            menu: None,
            colors: false,
            #[cfg(windows)]
            choosing: false,
            #[cfg(windows)]
            custom_colors: [0xffffff; 16],
            #[cfg(not(windows))]
            picker: None,
            #[cfg(not(windows))]
            hex,
            jobs: false,
            advanced: false,
            search_focus: cx.focus_handle().tab_stop(true),
            search: cfg
                .extra
                .get("globalSearchEnabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
    pub fn dismiss(&mut self) -> bool {
        #[cfg(not(windows))]
        if self.picker.take().is_some() {
            return true;
        }
        self.open.take().is_some() || self.menu.take().is_some()
    }
}

fn row(label: &'static str, field: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_4()
        .child(
            div()
                .w(rems(
                    (if label.ends_with("Key") {
                        126.0
                    } else {
                        188.33
                    }) / 16.,
                ))
                .flex_none()
                .text_right()
                .text_color(rgb(TEXT_SECONDARY))
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(field))
}

fn select(
    app: &EventAutoPinApp,
    id: usize,
    options: &'static [(&'static str, &'static str)],
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    let rect = std::rc::Rc::new(std::cell::Cell::new(None));
    let measure = rect.clone();
    let keys = rect.clone();
    let current = &app.settings_form.selections[id];
    let label = options
        .iter()
        .find(|x| x.0 == current.as_str())
        .map(|x| x.1)
        .unwrap_or(current);
    div()
        .relative()
        .child(
            div()
                .id(("ocr-select", id))
                .track_focus(&app.settings_form.select_focus[id])
                .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, _, cx| {
                    let form = &mut this.settings_form;
                    let current = options
                        .iter()
                        .position(|o| o.0 == form.selections[id])
                        .unwrap_or(0);
                    let last = options.len() - 1;
                    match ev.keystroke.key.as_str() {
                        "enter" | "space" => {
                            form.open = if form.open.is_some() {
                                None
                            } else {
                                keys.get().map(|r| (id, r))
                            };
                        }
                        "up" | "down" | "home" | "end" => {
                            let index = match ev.keystroke.key.as_str() {
                                "up" => current.saturating_sub(1),
                                "down" => (current + 1).min(last),
                                "home" => 0,
                                _ => last,
                            };
                            form.selections[id] = options[index].0.to_string();
                        }
                        "tab" => {
                            form.open = None;
                            cx.notify();
                            return;
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .relative()
                .child(
                    gpui::canvas(
                        move |bounds, _, _| measure.set(Some(bounds)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .flex()
                .justify_between()
                .px_2()
                .py_1()
                .bg(rgb(BG_INPUT))
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .rounded(px(4.))
                .cursor_pointer()
                .child(label.to_owned())
                .child(
                    div()
                        .font_family("Segoe MDL2 Assets")
                        .text_size(rems(0.55))
                        .child("\u{e70d}"),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.settings_form.select_focus[id], cx);
                    this.settings_form.open =
                        if this.settings_form.open.is_some_and(|(key, _)| key == id) {
                            None
                        } else {
                            rect.get().map(|r| (id, r))
                        };
                    cx.notify();
                })),
        )
        .when_some(
            app.settings_form.open.filter(|(key, _)| *key == id),
            |d, (_, bounds)| {
                d.child(gpui::deferred(
                    gpui::anchored()
                        .attach(bounds, gpui::Anchor::BottomLeft)
                        .snap_to_window()
                        .child(
                            div()
                                .w(bounds.size.width)
                                .bg(rgb(BG_INPUT))
                                .border_1()
                                .border_color(rgb(BORDER_STRONG))
                                .occlude()
                                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                    this.settings_form.dismiss();
                                    cx.notify();
                                }))
                                .children(options.iter().enumerate().map(
                                    |(index, &(value, label))| {
                                        div()
                                            .id(("ocr-value", index))
                                            .px_2()
                                            .py_1()
                                            .cursor_pointer()
                                            .when(value == current.as_str(), |d| d.bg(rgb(ACCENT)))
                                            .hover(|d| d.bg(rgb(BG_HOVER)))
                                            .child(label)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.settings_form.selections[id] = value.into();
                                                this.settings_form.dismiss();
                                                cx.notify();
                                            }))
                                    },
                                )),
                        ),
                ))
            },
        )
}

fn save_priority_color(
    app: &mut EventAutoPinApp,
    choice: Option<(i64, u32)>,
    cx: &mut Context<EventAutoPinApp>,
) {
    let mut config = app.state.desktop_config.clone();
    if let Some((priority, color)) = choice {
        let mut colors = config
            .extra
            .get("priorityColors")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        colors.insert(priority.to_string(), Value::String(to_hex(color)));
        config
            .extra
            .insert("priorityColors".into(), Value::Object(colors));
    } else {
        config.extra.remove("priorityColors");
    }
    match eap_store::config_store::save_desktop_config(&app.state.desktop_config_path, &config) {
        Ok(()) => app.state.desktop_config = config,
        Err(error) => app.state.set_error(error.to_string()),
    }
    cx.notify();
}

#[cfg(windows)]
mod native_color {
    use super::*;
    use std::ffi::c_void;

    // Win32 commdlg.h の CHOOSECOLORW。32 ビット版のみ pack(1)。
    #[repr(C)]
    #[cfg_attr(target_arch = "x86", repr(packed))]
    struct ChooseColor {
        size: u32,
        owner: isize,
        instance: isize,
        result: u32,
        custom: *mut u32,
        flags: u32,
        data: isize,
        hook: *const c_void,
        template: *const u16,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn ChooseColorW(options: *mut ChooseColor) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetActiveWindow() -> isize;
    }

    // COLORREF は 0x00BBGGRR、アプリの色は 0x00RRGGBB。
    fn swap_channels(color: u32) -> u32 {
        color.swap_bytes() >> 8
    }

    fn choose(owner: isize, color: u32, custom: &mut [u32; 16]) -> Result<Option<u32>, u32> {
        const CC_RGBINIT: u32 = 1;
        const CC_FULLOPEN: u32 = 2;
        let mut options = ChooseColor {
            size: std::mem::size_of::<ChooseColor>() as u32,
            owner,
            instance: 0,
            result: swap_channels(color),
            custom: custom.as_mut_ptr(),
            flags: CC_RGBINIT | CC_FULLOPEN,
            data: 0,
            hook: std::ptr::null(),
            template: std::ptr::null(),
        };
        // SAFETY: options と 16 要素の作成色バッファは同期呼び出しの完了まで有効。
        if unsafe { ChooseColorW(&mut options) } != 0 {
            return Ok(Some(swap_channels(options.result)));
        }
        // SAFETY: 同じスレッドで直前のダイアログの終了理由を読み取る。
        match unsafe { CommDlgExtendedError() } {
            0 => Ok(None),
            error => Err(error),
        }
    }

    pub(super) fn open(
        app: &mut EventAutoPinApp,
        priority: i64,
        color: u32,
        cx: &mut Context<EventAutoPinApp>,
    ) {
        // SAFETY: 引数なしのスレッドローカルな HWND の取得。別アプリを所有者にしない。
        let owner = unsafe { GetActiveWindow() };
        if owner == 0 || app.settings_form.choosing {
            return;
        }
        app.settings_form.choosing = true;
        let mut custom = app.settings_form.custom_colors;
        // GPUI の更新処理中にダイアログのメッセージループを再入させない。
        let task = cx.background_executor().spawn(async move {
            let result = choose(owner, color, &mut custom);
            (result, custom)
        });
        cx.spawn(async move |this, cx| {
            let (result, custom) = task.await;
            let _ = this.update(cx, |app, cx| {
                app.settings_form.choosing = false;
                app.settings_form.custom_colors = custom;
                match result {
                    Ok(Some(new_color)) if new_color != color => {
                        save_priority_color(app, Some((priority, new_color)), cx)
                    }
                    Ok(_) => {}
                    Err(code) => app
                        .state
                        .set_error(format!("色の選択を開けませんでした（{code:#x}）")),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(not(windows))]
fn channel_strip(priority: i64, color: u32, shift: u32, cx: &mut Context<EventAutoPinApp>) -> Div {
    let rect = std::rc::Rc::new(std::cell::Cell::new(None::<gpui::Bounds<gpui::Pixels>>));
    let measure = rect.clone();
    let base = color & !(255u32 << shift);
    let set =
        move |this: &mut EventAutoPinApp, x: gpui::Pixels, cx: &mut Context<EventAutoPinApp>| {
            let Some(bounds) = rect.get() else {
                return;
            };
            let value = (255.
                * (f32::from(x - bounds.left()) / f32::from(bounds.size.width)).clamp(0., 1.))
            .round() as u32;
            let next = base | (value << shift);
            if next != priority_color(&this.state.desktop_config, priority) {
                save_priority_color(this, Some((priority, next)), cx);
                this.settings_form
                    .hex
                    .update(cx, |i, cx| i.set_text(to_hex(next), cx));
            }
        };
    let drag = set.clone();
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(div().w_4().child(match shift {
            16 => "R",
            8 => "G",
            _ => "B",
        }))
        .child(
            div()
                .relative()
                .flex_1()
                .h_5()
                .cursor_pointer()
                .bg(crate::theme::row_gradient(base, base | (255u32 << shift)))
                .child(
                    gpui::canvas(
                        move |bounds, _, _| measure.set(Some(bounds)),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    div()
                        .absolute()
                        .left(gpui::relative(((color >> shift) & 255) as f32 / 255.))
                        .w(px(3.))
                        .h_full()
                        .border_1()
                        .border_color(rgb(0))
                        .bg(rgb(0xffffff)),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                        set(this, ev.position.x, cx)
                    }),
                )
                .on_mouse_move(cx.listener(move |this, ev: &gpui::MouseMoveEvent, _, cx| {
                    if ev.pressed_button == Some(gpui::MouseButton::Left) {
                        drag(this, ev.position.x, cx);
                    }
                })),
        )
        .child(
            div()
                .w_8()
                .text_right()
                .child(((color >> shift) & 255).to_string()),
        )
}

fn priority_palette(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let palette = div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .p_2()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .bg(rgb(BG_ELEVATED))
        .text_xs()
        .children(PRIORITY_OPTIONS.iter().enumerate().map(|(index, opt)| {
            let priority = opt.value;
            let color = priority_color(&app.state.desktop_config, priority);
            #[cfg(not(windows))]
            let rect = std::rc::Rc::new(std::cell::Cell::new(None));
            #[cfg(not(windows))]
            let measure = rect.clone();
            let swatch = div()
                .relative()
                .w_10()
                .h_8()
                .p(px(2.))
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .child(div().size_full().bg(rgb(color)));
            #[cfg(not(windows))]
            let swatch = swatch.child(
                gpui::canvas(
                    move |bounds, _, _| measure.set(Some(bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
            div()
                .id(("priority-palette", index))
                .relative()
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(opt.label),
                )
                .child(swatch)
                .child(div().w_3().h_3().rounded_full().bg(rgb(color)))
                .child(div().font_family("Consolas").child(to_hex(color)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    #[cfg(windows)]
                    native_color::open(this, priority, color, cx);
                    #[cfg(not(windows))]
                    {
                        this.settings_form.picker = rect.get().map(|bounds| (priority, bounds));
                        this.settings_form
                            .hex
                            .update(cx, |i, cx| i.set_text(to_hex(color), cx));
                        cx.notify();
                    }
                }))
        }))
        .child(
            div()
                .id("priority-color-reset")
                .cursor_pointer()
                .text_color(rgb(TEXT_SECONDARY))
                .px_2()
                .py_1()
                .border_1()
                .border_color(rgb(BORDER_STRONG))
                .rounded(px(4.))
                .child("初期値に戻す")
                .on_click(cx.listener(|this, _, _, cx| save_priority_color(this, None, cx))),
        );
    #[cfg(not(windows))]
    let palette = palette.when_some(app.settings_form.picker, |d, (priority, bounds)| {
        let color = priority_color(&app.state.desktop_config, priority);
        d.child(gpui::deferred(
            gpui::anchored()
                .attach(bounds, gpui::Anchor::BottomLeft)
                .snap_to_window()
                .child(
                    div()
                        .occlude()
                        .w(rems(18.))
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .bg(rgb(BG_ELEVATED))
                        .border_1()
                        .border_color(rgb(BORDER_STRONG))
                        .children([16, 8, 0].map(|shift| channel_strip(priority, color, shift, cx)))
                        .child(app.settings_form.hex.clone())
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.settings_form.picker = None;
                            cx.notify();
                        })),
                ),
        ))
    });
    palette
}

fn toggle_search(this: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    let mut cfg = this.state.desktop_config.clone();
    let next = !this.settings_form.search;
    cfg.extra
        .insert("globalSearchEnabled".into(), Value::Bool(next));
    match eap_store::config_store::save_desktop_config(&this.state.desktop_config_path, &cfg) {
        Ok(()) => {
            this.settings_form.search = next;
            this.state.desktop_config = cfg;
            if !next {
                this.circle_search_input
                    .update(cx, |input, cx| input.clear(cx));
            }
        }
        Err(e) => this.state.set_error(e.to_string()),
    }
    cx.notify();
}

fn heading(title: &'static str) -> Div {
    div()
        .mt_7()
        .flex_none()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(title)
}

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let form = &app.settings_form;
    let updater = update_panel(app, cx);
    let shortcuts = shortcuts_table_panel();
    let hint = "専用venv・モデルキャッシュはPCごとに異なるため、配布先で設定してください。モデルパスを指定した場合はHub IDより優先します。";
    let grid = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(rems(7.65 / 16.))
        .child(row("Python実行ファイル", app.cfg_python_input.clone()))
        .child(row("プロジェクトルート", form.root.clone()))
        .child(row("タイムアウト（ms）", app.cfg_timeout_input.clone()))
        .child(
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .w(rems(188.33 / 16.))
                        .whitespace_nowrap()
                        .flex_none()
                        .child("マップOCR（Unlimited OCR）"),
                )
                .child(div().flex_1().min_w_0().child(hint)),
        )
        .child(row("モデル名（Hub ID）", app.cfg_ocr_model_input.clone()))
        .child(row("モデルパス（任意）", form.model_path.clone()))
        .child(row("OCR専用venv（任意）", form.venv.clone()))
        .child(row("HFキャッシュ（任意）", form.hf.clone()))
        .child(row("モデルrevision", form.revision.clone()))
        .child(row(
            "実行デバイス",
            select(
                app,
                0,
                &[
                    ("auto", "自動（CUDA優先 / 既定モデルはCUDA必須）"),
                    ("cuda", "CUDA"),
                    ("cpu", "CPU（CPU対応モデルのみ）"),
                ],
                cx,
            ),
        ))
        .child(row(
            "画像モード",
            select(
                app,
                1,
                &[
                    ("gundam", "gundam（高解像度マップ）"),
                    ("base", "base（標準）"),
                ],
                cx,
            ),
        ))
        .child(row(
            "小文字連番戦略",
            select(
                app,
                2,
                &[
                    ("small_digits", "small_digits（推奨）"),
                    ("gundam_then_base", "gundam → base"),
                    ("balanced", "指定モードのみ"),
                ],
                cx,
            ),
        ))
        .child(row(
            "",
            btn("btn-ocr-doctor", "OCR環境を診断")
                .text_center()
                .on_click(cx.listener(|this, _, _, cx| {
                    let config = form_config(this, cx).normalized();
                    let payload = eap_pipeline::crawl::ocr_doctor_payload(
                        this.state.root.path(),
                        &config.ocr_payload(),
                    );
                    let job = this.state.enqueue_job(
                        eap_pipeline::queue::Kind::UnlimitedOcrDoctor,
                        payload,
                        1,
                    );
                    this.after_enqueue("Unlimited OCR の診断", job, cx);
                })),
        ))
        .child(row("感想フォルダ（Foam）", app.cfg_foam_input.clone()))
        .child(row(
            "全体検索",
            div()
                .id("toggle-global-search")
                .track_focus(&form.search_focus)
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(rems(13. / 16.))
                        .rounded(px(2.))
                        .border_1()
                        .border_color(rgb(if form.search { ACCENT } else { 0x858585 }))
                        .bg(rgb(if form.search { ACCENT } else { 0x3b3b3b }))
                        .text_size(rems(0.625))
                        .line_height(rems(0.6875))
                        .text_center()
                        .when(form.search, |el| el.child("✓")),
                )
                .child("サークルリストに全体検索バーを表示")
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                    if ev.keystroke.key == "space" {
                        toggle_search(this, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.settings_form.search_focus, cx);
                    toggle_search(this, cx);
                })),
        ));
    div()
        .id("settings-tab-scroll")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&app.settings_scroll)
        .p_4()
        .pr(rems(1.9375))
        .bg(rgb(BG_BASE))
        .text_sm()
        .line_height(rems(1.25))
        .flex()
        .flex_col()
        .child(
            div()
                .flex_none()
                .pt_2()
                .pb(rems(6. / 16.))
                .text_base()
                .line_height(rems(1.5))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("設定"),
        )
        .child(grid)
        .child(heading("優先度カラー"))
        .child(
            div()
                .id("color-summary")
                .flex_none()
                .cursor_pointer()
                .py_1()
                .text_xs()
                .text_color(rgb(TEXT_MUTED))
                .line_height(rems(1.))
                .child(if form.colors {
                    "▼ 優先度カラー設定"
                } else {
                    "▶ 優先度カラー設定"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings_form.colors = !this.settings_form.colors;
                    cx.notify();
                })),
        )
        .when(form.colors, |d| d.child(priority_palette(app, cx)))
        .child(div().h_2().flex_none())
        .child(heading("APIキー"))
        .child(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_2()
                .child(row("OpenAI API Key", app.env_openai_input.clone()))
                .child(row("Gemini API Key", app.env_gemini_input.clone()))
                .child(row("Anthropic API Key", app.env_anthropic_input.clone()))
                .child(row("xAI (Grok) API Key", app.env_xai_input.clone())),
        )
        .child(
            div()
                .mt_4()
                .flex()
                .flex_wrap()
                .gap_2()
                .flex_none()
                .child(
                    btn("btn-reload-desktop-cfg", "設定読み込み").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state.reload_settings();
                            this.sync_settings_inputs(cx);
                            this.state.set_info("設定を再読み込みしました");
                            cx.notify();
                        },
                    )),
                )
                .child(
                    btn_primary("btn-save-desktop-cfg", "設定保存")
                        .on_click(cx.listener(|this, _, _, cx| save_desktop_from_inputs(this, cx))),
                )
                .child(
                    btn("settings-ping", "接続確認").on_click(cx.listener(|this, _, _, cx| {
                        let job = this.state.enqueue_job(
                            eap_pipeline::queue::Kind::Ping,
                            serde_json::json!({}),
                            1,
                        );
                        this.after_enqueue("接続確認", job, cx);
                    })),
                )
                .child(btn("settings-jobs", "ジョブ一覧").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.state.refresh_queue();
                        this.settings_form.jobs = !this.settings_form.jobs;
                        cx.notify();
                    },
                ))),
        )
        .when(form.jobs, |d| {
            d.child(
                div()
                    .flex_none()
                    .when(app.state.queue_jobs.is_empty(), |el| {
                        el.child("ジョブはありません")
                    })
                    .children(
                        app.state.queue_jobs.iter().map(|job| {
                            div().child(format!("#{} {} {}", job.id, job.kind, job.state))
                        }),
                    ),
            )
        })
        .child(shortcuts)
        .child(updater)
        .child(
            div()
                .id("settings-advanced")
                .mt_7()
                .py_1()
                .flex_none()
                .cursor_pointer()
                .text_color(rgb(TEXT_SECONDARY))
                .child(if form.advanced {
                    "▼ 詳細設定"
                } else {
                    "▶ 詳細設定"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings_form.advanced = !this.settings_form.advanced;
                    cx.notify();
                })),
        )
        .when(form.advanced, |d| d.child(advanced_settings(app, cx)))
        .when_some(form.menu, |d, (target, position)| {
            d.child(target.menu(position, cx))
        })
        .into_any_element()
}

fn advanced_settings(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let cm = app.state.circle_master_stats.clone();
    let yaml_preview: String = app
        .state
        .config_yaml_raw
        .lines()
        .take(28)
        .collect::<Vec<_>>()
        .join("\n");
    let role_cards: Vec<gpui::AnyElement> = (0..ROLES.len())
        .map(|index| role_card(app, index, cx).into_any_element())
        .collect();
    let grok = grok_panel(app, cx);
    let cookie = cookie_panel(app, cx);
    let monitor = event_monitor_panel(app, cx);
    let catalog = catalog_panel(app, cx);
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_4()
        .child(caption(
            "各設定を右クリックすると、保存や更新などの操作を選べます。",
        ))
        .child(catalog)
        .children(role_cards)
        .child(grok)
        .child(monitor)
        .child(cookie)
        .child(
            // config.yaml 直接編集（未知キー・順序保持）
            AdvancedTarget::Yaml
                .panel(cx)
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(section_header_with_help(
                    "config.yaml 直接編集",
                    "help-config-yaml",
                    HELP_CONFIG_YAML,
                    cx,
                ))
                .child(
                    div().flex().flex_wrap().items_center().gap_2().child(
                        div()
                            .flex_1()
                            .min_w(px(240.0))
                            .child(app.cfg_yaml_patch_input.clone()),
                    ),
                )
                .when(!yaml_preview.is_empty(), |el| {
                    el.child(
                        div()
                            .p_2()
                            .rounded_sm()
                            .bg(rgb(BG_SURFACE))
                            .border_1()
                            .border_color(rgb(BORDER_SUBTLE))
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child(yaml_preview),
                    )
                }),
        )
        .child(
            // circle_master.json / default_cuts 統計
            panel()
                .p_3()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child("サークルマスター（circle_master.json / default_cuts）"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child(format!(
                            "{} | 登録サークル {} 件 | 標準カット {} 件 | default_cuts {} 件",
                            if cm.existed { "読込済" } else { "未作成" },
                            cm.total_circles,
                            cm.default_cuts_registered,
                            cm.default_cut_files
                        )),
                ),
        )
}

fn form_config(this: &EventAutoPinApp, cx: &gpui::App) -> DesktopConfig {
    let form = &this.settings_form;
    let text = |input: &Entity<TextInput>| input.read(cx).text().trim().to_owned();
    let mut config = this.state.desktop_config.clone();
    config.project_root = text(&form.root);
    config.unlimited_ocr_model_path = text(&form.model_path);
    config.unlimited_ocr_venv = text(&form.venv);
    config.unlimited_ocr_hf_home = text(&form.hf);
    config.unlimited_ocr_revision = text(&form.revision);
    config.unlimited_ocr_device = form.selections[0].clone();
    config.unlimited_ocr_strategy = form.selections[2].clone();
    config.foam_dir = text(&this.cfg_foam_input);
    config
        .extra
        .insert("globalSearchEnabled".into(), Value::Bool(form.search));
    config.unlimited_ocr_mode = form.selections[1].clone();
    config.unlimited_ocr_model = text(&this.cfg_ocr_model_input);
    config
}

pub(crate) fn save_desktop_from_inputs(
    this: &mut EventAutoPinApp,
    cx: &mut Context<EventAutoPinApp>,
) {
    if this.state.dirty
        && let Err(error) = this.state.save_current_event()
    {
        this.state
            .set_error(format!("イベントの保存に失敗しました。{error}"));
        cx.notify();
        return;
    }
    let config = form_config(this, cx);
    let form = &this.settings_form;
    let text = |input: &Entity<TextInput>| input.read(cx).text().trim().to_owned();
    let keys = EnvKeys {
        openai_api_key: text(&this.env_openai_input),
        gemini_api_key: text(&this.env_gemini_input),
        anthropic_api_key: text(&this.env_anthropic_input),
        xai_api_key: text(&this.env_xai_input),
    };
    let previous = std::mem::replace(&mut this.state.desktop_config, config);
    match this.state.save_desktop_settings(
        &text(&this.cfg_python_input),
        &text(&this.cfg_timeout_input),
        &form.selections[1],
        &text(&this.cfg_ocr_model_input),
    ) {
        Ok(()) => match this.state.save_env_api_keys(keys) {
            Ok(_) => this.state.set_info("設定を保存しました"),
            Err(error) => this.state.set_error(format!(
                "基本設定は保存済みです。APIキーの保存に失敗しました。{error}"
            )),
        },
        Err(error) => {
            this.state.desktop_config = previous;
            this.state.set_error(format!("{error}"));
        }
    }
    cx.notify();
}

fn shortcuts_table_panel() -> Div {
    const ROWS: &[(&str, &str)] = &[
        ("Alt + 1", "クロール実行タブ"),
        ("Alt + 2", "サークルリスト編集タブ"),
        ("Alt + 3", "マップ編集タブ"),
        ("Alt + 4", "過去出展検索タブ"),
        ("Alt + 5", "モバイル連携タブ"),
        ("Alt + 6", "設定タブ"),
        ("Ctrl + Enter", "実行開始"),
        ("Ctrl + Tab", "次のタブ"),
        ("↑ / ↓", "サークル行移動"),
        ("← / →", "マップ編集タブでマップ切り替え"),
        ("Enter", "アイテムパネル展開"),
        ("Ctrl + Z", "画像Undo"),
    ];
    div()
        .flex_none()
        .flex()
        .flex_col()
        .max_w(rems(32.))
        .child(heading("キーボードショートカット"))
        .child(
            div()
                .flex()
                .px_2()
                .py(px(6.))
                .bg(rgb(BG_ELEVATED))
                .border_b_1()
                .border_color(rgb(BORDER_STRONG))
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT_SECONDARY))
                .child(div().w(px(120.)).child("キー"))
                .child("操作"),
        )
        .children(ROWS.iter().map(|&(keys, desc)| {
            div()
                .flex()
                .items_center()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(rgb(BORDER_SUBTLE))
                .child(
                    div().w(px(120.)).flex().child(
                        div()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(0x374151))
                            .text_color(rgb(0xe5e7eb))
                            .font_family("Consolas")
                            .text_xs()
                            .child(keys),
                    ),
                )
                .child(desc)
        }))
}

/// 主候補または予備候補 1 つの編集欄（プロバイダー・モデル・推論強度）。
#[allow(clippy::too_many_arguments)]
fn slot_editor(
    role: usize,
    which: Which,
    slot: &Slot,
    model_text: &str,
    input: gpui::Entity<crate::text_input::TextInput>,
    fetched: Vec<CatalogModel>,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    let slot_no = usize::from(which == Which::Fallback);
    let efforts = efforts_for(&slot.provider, model_text);
    let selected_effort =
        eap_core::llm_settings::normalize_effort(&efforts, &slot.effort, "medium");
    let suggestions = model_suggestions(&slot.provider);
    let fetched_empty = fetched.is_empty();

    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .w(px(70.0))
                        .text_xs()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child("プロバイダー"),
                )
                .children(PROVIDERS.iter().enumerate().map(|(i, choice)| {
                    let value = choice.value;
                    radio_field(
                        ("llm-provider", chip_id(role, slot_no, 0, i)),
                        choice.label,
                        slot.provider == value,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // モデルが空なら、そのプロバイダーの候補の先頭を入れる。
                        this.choose_role_provider(role, which, value, cx);
                    }))
                })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(70.0))
                        .text_xs()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child("モデル"),
                )
                .child(div().flex_1().child(input.clone())),
        )
        .when(!fetched.is_empty(), |el| {
            // プロバイダーの API から取得した、いま選べるモデル（提供終了は除く）。
            const SHOWN: usize = 24;
            let more = fetched.len().saturating_sub(SHOWN);
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .w(px(70.0))
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("取得済み"),
                    )
                    .children(
                        fetched
                            .into_iter()
                            .take(SHOWN)
                            .enumerate()
                            .map(|(i, model)| {
                                let selected = model_text.trim() == model.id;
                                let id = model.id.clone();
                                radio_field(
                                    ("llm-model", chip_id(role, slot_no, 1, i)),
                                    model.id,
                                    selected,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.choose_role_model(role, which, &id, cx);
                                    },
                                ))
                            }),
                    )
                    .when(more > 0, |d| {
                        d.child(caption(format!(
                            "ほか {more} 件（モデル名は入力欄へ直接入力できます）"
                        )))
                    }),
            )
        })
        .when(!suggestions.is_empty() && fetched_empty, |el| {
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .w(px(70.0))
                            .text_xs()
                            .text_color(rgb(TEXT_MUTED))
                            .child("候補"),
                    )
                    .children(suggestions.iter().enumerate().map(|(i, name)| {
                        let name = *name;
                        radio_field(
                            ("llm-model", chip_id(role, slot_no, 1, i)),
                            name,
                            model_text.trim() == name,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_role_model(role, which, name, cx);
                        }))
                    })),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .w(px(70.0))
                        .text_xs()
                        .text_color(rgb(TEXT_SECONDARY))
                        .child("推論強度"),
                )
                .children(efforts.into_iter().enumerate().map(|(i, effort)| {
                    radio_field(
                        ("llm-effort", chip_id(role, slot_no, 2, i)),
                        effort,
                        selected_effort == effort,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_role_effort(role, which, effort, cx);
                    }))
                })),
        )
}

/// LLM の role 1 つ（主候補・予備候補・保存）。
fn role_card(app: &EventAutoPinApp, index: usize, cx: &mut Context<EventAutoPinApp>) -> Div {
    let (Some(draft), Some((primary_input, fallback_input))) = (
        app.state.settings.roles.get(index).cloned(),
        app.role_model_inputs.get(index).cloned(),
    ) else {
        return div();
    };
    let role = ROLES[index];
    let primary_text = primary_input.read(cx).text().to_string();
    let fallback_text = fallback_input.read(cx).text().to_string();
    let dirty = app
        .state
        .settings
        .role_dirty(index, &primary_text, &fallback_text);
    let unconfigured = draft.primary.is_empty();

    AdvancedTarget::Role(index)
        .panel(cx)
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child(format!("AI設定: {}", role_label(role))),
                        )
                        .when(index == 0, |d| {
                            d.child(section_header_with_help(
                                "使い方",
                                "help-ai-roles",
                                HELP_AI_ROLES,
                                cx,
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .when(unconfigured, |d| d.child(badge("未設定", rgb(WARNING))))
                        .when(dirty, |d| d.child(badge("未保存", rgb(WARNING)))),
                ),
        )
        .child(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(ACCENT))
                        .child("主候補"),
                )
                .child(slot_editor(
                    index,
                    Which::Primary,
                    &draft.primary,
                    &primary_text,
                    primary_input,
                    app.state.catalog_models(&draft.primary.provider),
                    cx,
                )),
        )
        .child(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(BG_ELEVATED))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .child("予備候補"),
                        )
                        .child(
                            check(
                                ("llm-fallback-enabled", index),
                                "予備を使う",
                                draft.fallback_enabled,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(draft) = this.state.settings.roles.get_mut(index) {
                                        let next = !draft.fallback_enabled;
                                        draft.set_fallback_enabled(next);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .when(draft.fallback_inherited, |d| {
                            d.child(caption(
                                "画像解析の予備候補を継承中（変更すると独立した設定になります）",
                            ))
                        }),
                )
                .when(draft.fallback_enabled, |el| {
                    el.child(slot_editor(
                        index,
                        Which::Fallback,
                        &draft.fallback,
                        &fallback_text,
                        fallback_input,
                        app.state.catalog_models(&draft.fallback.provider),
                        cx,
                    ))
                }),
        )
}

/// プロバイダー API のモデル一覧の取得。一覧の GET だけで、モデルは呼び出さない。
fn catalog_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let status: gpui::AnyElement = match &app.state.extras.catalog {
        CatalogState::Idle => caption("未取得").into_any_element(),
        CatalogState::Running => div()
            .text_xs()
            .text_color(rgb(ACCENT))
            .child("取得中…")
            .into_any_element(),
        CatalogState::Done(catalog) => div()
            .text_xs()
            .text_color(rgb(SUCCESS))
            .child(catalog.summary())
            .into_any_element(),
        CatalogState::Failed(reason) => div()
            .text_xs()
            .text_color(rgb(DANGER))
            .child(format!("取得失敗: {reason}"))
            .into_any_element(),
    };
    AdvancedTarget::Catalog
        .panel(cx)
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_header_with_help(
            "モデル一覧（API 取得）",
            "help-catalog",
            HELP_CATALOG,
            cx,
        ))
        .child(status)
}

/// 自己更新。公開リポジトリの `latest.json` を確認し、新しい版を取得して、終了後に差し替える。
fn update_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let version = env!("CARGO_PKG_VERSION");
    let busy = matches!(
        app.state.extras.update,
        UpdateState::Checking | UpdateState::Downloading(_)
    );
    let status = div().text_sm().text_color(rgb(TEXT_MUTED));
    let status = match &app.state.extras.update {
        UpdateState::Idle => None,
        UpdateState::Checking => Some(status.child("確認中...").into_any_element()),
        UpdateState::Checked(info) if info.available => Some(
            status
                .id("update-version")
                .cursor_pointer()
                .underline()
                .text_color(rgb(ACCENT))
                .child(format!("Event AutoPin v{} をダウンロード", info.latest))
                .when(!info.notes.is_empty(), |el| {
                    el.child(format!("（{}）", info.notes))
                })
                .on_click(cx.listener(|this, _, _, cx| this.run_update_download(cx)))
                .into_any_element(),
        ),
        UpdateState::Checked(_) => Some(status.child("最新バージョンです").into_any_element()),
        UpdateState::Downloading(info) => Some(
            status
                .child(format!("{} をダウンロード中…", info.latest))
                .into_any_element(),
        ),
        UpdateState::Ready(info) => Some(
            status
                .id("update-ready")
                .cursor_pointer()
                .underline()
                .text_color(rgb(ACCENT))
                .child(format!("v{} を適用して再起動", info.latest))
                .on_click(cx.listener(|this, _, _, cx| this.apply_update_and_quit(cx)))
                .into_any_element(),
        ),
        UpdateState::Failed(reason) => Some(
            status
                .text_color(rgb(DANGER))
                .child(format!("更新失敗: {reason}"))
                .into_any_element(),
        ),
    };
    let actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
        .child(
            div()
                .text_sm()
                .text_color(rgb(TEXT_MUTED))
                .child(format!("バージョン: {version}")),
        )
        .child(
            btn("btn-update-check", "更新を確認")
                .when(busy, |b| b.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.run_update_check(cx))),
        );
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap_2()
        .child(heading("アプリ情報"))
        .child(actions.when_some(status, |el, s| el.child(s)))
}

/// Grok 検索の方式と、送信しない利用可否の確認（トグル・方式切替で即時保存）。
fn grok_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let settings = &app.state.settings;
    let enabled = settings.grok_enabled;
    let mode = settings.grok_mode.clone();

    let result: Option<gpui::AnyElement> = match &settings.probe {
        ProbeState::Idle => None,
        ProbeState::Running { mode } => Some(
            div()
                .text_xs()
                .text_color(rgb(ACCENT))
                .child(format!("Grok検索（{}）を確認中…", mode.to_uppercase()))
                .into_any_element(),
        ),
        ProbeState::Failed { reason, .. } => Some(
            div()
                .text_xs()
                .text_color(rgb(DANGER))
                .child(format!("確認失敗: {reason}"))
                .into_any_element(),
        ),
        ProbeState::Done { probe, .. } => Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(probe.modes.iter().map(|entry| {
                    let selected = entry.mode == mode;
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(badge(
                            if entry.available {
                                "利用可能"
                            } else {
                                "利用不可"
                            },
                            if entry.available {
                                rgb(SUCCESS)
                            } else {
                                rgb(WARNING)
                            },
                        ))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(if selected {
                                    gpui::FontWeight::BOLD
                                } else {
                                    gpui::FontWeight::NORMAL
                                })
                                .text_color(rgb(if selected {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_SECONDARY
                                }))
                                .child(format!(
                                    "{}{}{}",
                                    entry.mode.to_uppercase(),
                                    if selected { "（選択中）" } else { "" },
                                    entry
                                        .reason
                                        .as_deref()
                                        .map(|reason| format!(": {reason}"))
                                        .unwrap_or_default()
                                )),
                        )
                }))
                .into_any_element(),
        ),
    };

    AdvancedTarget::Grok
        .panel(cx)
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_header_with_help(
            "Grok 検索（config.yaml）",
            "help-grok",
            HELP_GROK,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    check("grok-enabled", "Grok検索", enabled).on_click(cx.listener(
                        |this, _, _, cx| {
                            let next = !this.state.settings.grok_enabled;
                            let mode = this.state.settings.grok_mode.clone();
                            this.state.settings.grok_enabled = next;
                            match this.state.save_grok_search(next, &mode) {
                                Ok(()) => this.state.set_info("Grok検索設定を保存しました"),
                                Err(e) => this.state.set_error(format!("{e}")),
                            }
                            cx.notify();
                        },
                    )),
                )
                .children(GROK_SEARCH_MODES.iter().enumerate().map(|(i, name)| {
                    let name = *name;
                    radio_field(("grok-mode", i), name.to_uppercase(), mode == name).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.state.settings.grok_mode = name.to_string();
                            let enabled = this.state.settings.grok_enabled;
                            match this.state.save_grok_search(enabled, name) {
                                Ok(()) => this.state.set_info("Grok検索方式を保存しました"),
                                Err(e) => this.state.set_error(format!("{e}")),
                            }
                            cx.notify();
                        }),
                    )
                })),
        )
        .when_some(result, |el, r| el.child(r))
}

/// X Cookie の簡易確認（`cookies/` フォルダの集計だけ。名前・中身は出さない）。
fn cookie_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let (headline, ready, detail, failed) = match &app.state.settings.cookie {
        Some(Ok(status)) => (status.headline(), status.is_ready(), status.detail(), false),
        Some(Err(message)) => ("確認失敗".to_string(), false, message.clone(), true),
        None => ("未確認".to_string(), false, String::new(), false),
    };
    AdvancedTarget::Cookie
        .panel(cx)
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(section_header_with_help(
                    "X Cookie（cookies/ フォルダ）",
                    "help-cookie",
                    HELP_COOKIE,
                    cx,
                ))
                .child(badge(
                    format!("状態: {headline}"),
                    if failed {
                        rgb(DANGER)
                    } else if ready {
                        rgb(SUCCESS)
                    } else {
                        rgb(WARNING)
                    },
                )),
        )
        .when(!detail.is_empty(), |el| {
            el.child(
                div()
                    .id("cookie-detail")
                    .text_xs()
                    .text_color(rgb(TEXT_SECONDARY))
                    .child(detail),
            )
        })
}

/// EventMonitor（48）の場所。`.env` の EVENT_AUTOPIN_EVENT_MONITOR_PATH を読み書きする。
fn event_monitor_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let settings = &app.state.settings;
    let saved = settings.event_monitor.clone();
    let typed = app.event_monitor_input.read(cx).text().to_string();
    let live = eap_store::event_monitor::check(&typed);
    let dirty =
        typed.trim().replace('\\', "/") != settings.event_monitor_saved.trim().replace('\\', "/");
    let color = |check: &eap_store::event_monitor::EventMonitorCheck| match check {
        eap_store::event_monitor::EventMonitorCheck::Ready { .. } => rgb(SUCCESS),
        eap_store::event_monitor::EventMonitorCheck::NotConfigured => rgb(TEXT_MUTED),
        eap_store::event_monitor::EventMonitorCheck::Invalid(_) => rgb(DANGER),
    };
    AdvancedTarget::EventMonitor
        .panel(cx)
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(section_header_with_help(
                    "EventMonitor 連携（.env）",
                    "help-event-monitor",
                    HELP_EVENT_MONITOR,
                    cx,
                ))
                .child(badge(saved.label(), color(&saved))),
        )
        .child(app.event_monitor_input.clone())
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(dirty, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(badge("未保存", rgb(WARNING)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color(&live))
                                    .child(format!("入力中: {}", live.label())),
                            ),
                    )
                }),
        )
}
