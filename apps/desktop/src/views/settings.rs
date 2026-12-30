//! タブ 6: 設定画面（旧 UI のセクション構成 + 優先度カラー + キーボードショートカット表 +
//! ? ヘルプ整理 + 直接編集/即時保存）。`config.yaml` / `desktop.config.json` / `.env` の既存形式を保持する。

use eap_core::llm_settings::{
    GROK_SEARCH_MODES, PROVIDERS, ROLES, Slot, Which, efforts_for, model_suggestions, role_label,
};
use eap_core::row_theme::{PRIORITY_OPTIONS, to_hex};
use eap_pipeline::model_catalog::CatalogModel;
use eap_store::config_store::save_desktop_config;
use eap_store::env_file::EnvKeys;
use gpui::{Context, Div, IntoElement, Window, div, prelude::*, px, rgb};
use serde_json::Value;

use crate::app::EventAutoPinApp;
use crate::features::{CatalogState, UpdateState};
use crate::settings_model::ProbeState;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_HOVER, BG_INPUT, BG_SURFACE, BORDER_STRONG, BORDER_SUBTLE,
    DANGER, SUCCESS, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_primary,
    choice_chip, panel, row_gradient, toggle_chip,
};

const HELP_DESKTOP_CFG: &str =
    "desktop.config.json に保存される基本設定です。\n既存の未知キーを保持したまま更新します。";
const HELP_OCR: &str = "マップ画像からスペース番号を自動検出する Unlimited OCR の設定です。\n「OCR環境を診断」は保存済みの設定で専用環境（venv・モデル・CUDA）を読み取り専用で確認し、結果をログへ出力します。";
const HELP_FOAM: &str =
    "Foam の Inbox フォルダを指定します。頒布物の「感想」ボタンからここへノートを作成します。";
const HELP_PRIORITY_COLORS: &str = "サークルリスト行・マップピンで使う優先度カラー（4 段階）です。\nデスクトップとモバイルアプリで共通の配色契約を使用します。サークル編集時は 1〜4 キーで即座に優先度を変更できます。";
const HELP_ENV_KEYS: &str = "プロジェクト直下の .env に API キーを保存します。\n他のキーやコメントを保持したまま安全に更新します。";
const HELP_CATALOG: &str = ".env に設定済みの API キーで各プロバイダーのモデル一覧を 1 回だけ取得します（モデル推論は実行しません）。\n取得できた一覧は AI 設定の「取得済み」候補に表示されます。";
const HELP_AI_ROLES: &str = "config.yaml の各用途（画像解析・投稿解析等）で使う LLM プロバイダー・モデル・推論強度を設定します。\n予備候補をオンにすると主候補失敗時にフォールバックします。";
const HELP_GROK: &str = "config.yaml の use_grok_search / grok_search_mode を設定します。\nON/OFF や方式を切り替えると即時保存されます。「疎通確認」は送信せずに利用可否だけを確認します。";
const HELP_CONFIG_YAML: &str = "フォームに無い config.yaml のキーを直接追記・更新します。\n既存の未知キーと順序を保持したまま安全にマージ保存します。";
const HELP_EVENT_MONITOR: &str = ".env の EVENT_AUTOPIN_EVENT_MONITOR_PATH を設定します。\nEventMonitor チェックアウトの絶対パス（配下に venv の Python と src/event_post_candidates.py が必要）を指定してください。空にして保存すると連携を無効化します。";
const HELP_COOKIE: &str = "プロジェクトの cookies/ フォルダに Netscape 形式の .txt（最大 2MB）を置くと実行時に自動検出します。\n実際のログインは行わず、ファイル名・Cookie 値は画面にもログにも出力しません。\n取得コマンドはブラウザの Console で実行して保存します（HttpOnly Cookie は取得対象外）。";
const HELP_UPDATE: &str = "公開リポジトリの latest.json を 1 回だけ確認し、新しい版があればダウンロードして終了後に差し替えます。\n更新は配布版（EventAutoPin.exe）でのみ利用可能です。";

fn help_btn(
    id: &'static str,
    help_text: &'static str,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(20.0))
        .h(px(20.0))
        .rounded_full()
        .bg(rgb(BG_ELEVATED))
        .border_1()
        .border_color(rgb(BORDER_SUBTLE))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(TEXT_SECONDARY))
        .cursor_pointer()
        .hover(|s| {
            s.bg(rgb(BG_HOVER))
                .border_color(rgb(BORDER_STRONG))
                .text_color(rgb(TEXT_PRIMARY))
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_help_popover(help_text, cx);
        }))
        .child("?")
}

fn section_title(text: &'static str) -> Div {
    div()
        .text_base()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(TEXT_PRIMARY))
        .child(text)
}

fn section_header_with_help(
    title: &'static str,
    help_id: &'static str,
    help_text: &'static str,
    cx: &mut Context<EventAutoPinApp>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(section_title(title))
        .child(help_btn(help_id, help_text, cx))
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

pub fn render(
    app: &mut EventAutoPinApp,
    _window: &mut Window,
    cx: &mut Context<EventAutoPinApp>,
) -> impl IntoElement {
    let cm = app.state.circle_master_stats.clone();
    let configured_keys = app.state.env_keys.configured_names();
    let global_search_enabled = app
        .state
        .desktop_config
        .extra
        .get("globalSearchEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ocr_mode_current = app.cfg_ocr_mode_input.read(cx).text().trim().to_string();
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
    let updater = update_panel(app, cx);
    let priority_colors = priority_colors_panel(cx);
    let shortcuts = shortcuts_table_panel();
    let root_path_display = app.state.root.path().display().to_string();

    div()
        .id("settings-tab-scroll")
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .bg(rgb(BG_BASE))
        .flex()
        .flex_col()
        .gap_4()
        .child(
            // 1. 基本設定・マップOCR・Foam・全体検索（desktop.config.json）
            panel()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(section_header_with_help(
                    "設定（desktop.config.json）",
                    "help-desktop-cfg",
                    HELP_DESKTOP_CFG,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.0))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("Python 実行ファイル"),
                                )
                                .child(app.cfg_python_input.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.0))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("プロジェクトルート"),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(rgb(BG_INPUT))
                                        .border_1()
                                        .border_color(rgb(BORDER_SUBTLE))
                                        .text_xs()
                                        .text_color(rgb(TEXT_MUTED))
                                        .child(root_path_display),
                                ),
                        )
                        .child(
                            div()
                                .w(px(160.0))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("タイムアウト (ms)"),
                                )
                                .child(app.cfg_timeout_input.clone()),
                        ),
                )
                .child(
                    // マップOCR（Unlimited OCR）
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(BG_ELEVATED))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child("マップOCR（Unlimited OCR）"),
                                        )
                                        .child(help_btn("help-ocr", HELP_OCR, cx)),
                                )
                                .child(btn("btn-ocr-doctor", "OCR環境を診断").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let job = this.state.enqueue_ocr_doctor();
                                        this.after_enqueue("Unlimited OCR の診断", job, cx);
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .items_end()
                                .child(
                                    div()
                                        .w(px(180.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(TEXT_SECONDARY))
                                                        .child("画像モード"),
                                                )
                                                .child(
                                                    choice_chip(
                                                        "ocr-mode-gundam",
                                                        "gundam",
                                                        ocr_mode_current == "gundam",
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.cfg_ocr_mode_input.update(
                                                            cx,
                                                            |i, cx| {
                                                                i.set_text("gundam".to_string(), cx)
                                                            },
                                                        );
                                                        save_desktop_from_inputs(this, cx);
                                                    })),
                                                )
                                                .child(
                                                    choice_chip(
                                                        "ocr-mode-base",
                                                        "base",
                                                        ocr_mode_current == "base",
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.cfg_ocr_mode_input.update(
                                                            cx,
                                                            |i, cx| {
                                                                i.set_text("base".to_string(), cx)
                                                            },
                                                        );
                                                        save_desktop_from_inputs(this, cx);
                                                    })),
                                                ),
                                        )
                                        .child(app.cfg_ocr_mode_input.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(200.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_SECONDARY))
                                                .child("モデル名（Hub ID）"),
                                        )
                                        .child(app.cfg_ocr_model_input.clone()),
                                ),
                        ),
                )
                .child(
                    // 感想フォルダ（Foam） + 全体検索トグル
                    div()
                        .flex()
                        .flex_wrap()
                        .items_end()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(260.0))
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
                                                .text_color(rgb(TEXT_SECONDARY))
                                                .child("感想フォルダ（Foam）"),
                                        )
                                        .child(help_btn("help-foam", HELP_FOAM, cx)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().flex_1().child(app.cfg_foam_input.clone()))
                                        .child(btn("btn-save-foam", "保存").on_click(cx.listener(
                                            |this, _, _, cx| {
                                                let dir =
                                                    this.cfg_foam_input.read(cx).text().to_string();
                                                match this.state.save_foam_dir(&dir) {
                                                    Ok(()) => this
                                                        .state
                                                        .set_info("感想フォルダを保存しました"),
                                                    Err(e) => this.state.set_error(format!("{e}")),
                                                }
                                                cx.notify();
                                            },
                                        ))),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(TEXT_SECONDARY))
                                        .child("全体検索（横断検索）"),
                                )
                                .child(
                                    toggle_chip(
                                        "toggle-global-search",
                                        "サークルリストに全体検索バーを表示",
                                        global_search_enabled,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let next = !global_search_enabled;
                                            let mut cfg = this.state.desktop_config.clone();
                                            cfg.extra.insert(
                                                "globalSearchEnabled".to_string(),
                                                Value::Bool(next),
                                            );
                                            match save_desktop_config(
                                                &this.state.desktop_config_path,
                                                &cfg,
                                            ) {
                                                Ok(()) => {
                                                    this.state.desktop_config = cfg;
                                                    this.state.set_info(if next {
                                                        "全体検索バーを表示に設定しました"
                                                    } else {
                                                        "全体検索バーを非表示に設定しました"
                                                    });
                                                }
                                                Err(e) => this.state.set_error(format!("{e}")),
                                            }
                                            cx.notify();
                                        },
                                    )),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(btn_primary("btn-save-desktop-cfg", "設定保存").on_click(
                            cx.listener(|this, _, _, cx| {
                                save_desktop_from_inputs(this, cx);
                            }),
                        ))
                        .child(btn("btn-reload-desktop-cfg", "設定読み込み").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.state.reload_settings();
                                this.sync_settings_inputs(cx);
                                this.state.set_info("設定を再読み込みしました");
                                cx.notify();
                            }),
                        )),
                ),
        )
        .child(priority_colors)
        .child(
            // 3. API キー（.env / 未知キー・コメント保持）
            panel()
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
                            "API キー（.env）",
                            "help-env-keys",
                            HELP_ENV_KEYS,
                            cx,
                        ))
                        .child(badge(
                            if configured_keys.is_empty() {
                                "設定済みキーなし".to_string()
                            } else {
                                format!("設定済: {}", configured_keys.join(", "))
                            },
                            if configured_keys.is_empty() {
                                rgb(WARNING)
                            } else {
                                rgb(SUCCESS)
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(220.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_SECONDARY))
                                                .child("OpenAI API Key"),
                                        )
                                        .child(app.env_openai_input.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(220.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_SECONDARY))
                                                .child("Gemini API Key"),
                                        )
                                        .child(app.env_gemini_input.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(220.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_SECONDARY))
                                                .child("Anthropic API Key"),
                                        )
                                        .child(app.env_anthropic_input.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(220.0))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(TEXT_SECONDARY))
                                                .child("xAI (Grok) API Key"),
                                        )
                                        .child(app.env_xai_input.clone()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            btn_primary("btn-save-env", ".env を保存").on_click(cx.listener(
                                |this, _, _, cx| {
                                    let keys = EnvKeys {
                                        openai_api_key: this
                                            .env_openai_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_string(),
                                        gemini_api_key: this
                                            .env_gemini_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_string(),
                                        anthropic_api_key: this
                                            .env_anthropic_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_string(),
                                        xai_api_key: this
                                            .env_xai_input
                                            .read(cx)
                                            .text()
                                            .trim()
                                            .to_string(),
                                    };
                                    match this.state.save_env_api_keys(keys) {
                                        Ok(true) => this.state.set_info(".env を更新しました"),
                                        Ok(false) => this.state.set_info(".env に変更はありません"),
                                        Err(e) => this.state.set_error(format!("{e}")),
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(btn("btn-reload-settings", "再読込").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.state.reload_settings();
                                this.sync_settings_inputs(cx);
                                this.state.set_info("設定を再読み込みしました");
                                cx.notify();
                            },
                        ))),
                ),
        )
        .child(shortcuts)
        .child(updater)
        .child(catalog)
        .children(role_cards)
        .child(grok)
        .child(monitor)
        .child(cookie)
        .child(
            // config.yaml 直接編集（未知キー・順序保持）
            panel()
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
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(240.0))
                                .child(app.cfg_yaml_patch_input.clone()),
                        )
                        .child(
                            btn_primary("btn-merge-yaml", "マージ保存").on_click(cx.listener(
                                |this, _, _, cx| {
                                    let patch =
                                        this.cfg_yaml_patch_input.read(cx).text().to_string();
                                    if patch.trim().is_empty() {
                                        this.state
                                            .set_error("更新する YAML キーを入力してください");
                                        cx.notify();
                                        return;
                                    }
                                    match this.state.save_config_yaml_patch(&patch) {
                                        Ok(()) => {
                                            this.cfg_yaml_patch_input
                                                .update(cx, |i, cx| i.clear(cx));
                                            this.state.set_info("config.yaml へマージ保存しました");
                                        }
                                        Err(e) => {
                                            this.state.set_error(format!("YAML 保存エラー: {e}"))
                                        }
                                    }
                                    cx.notify();
                                },
                            )),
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
        .into_any_element()
}

fn save_desktop_from_inputs(this: &mut EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) {
    let py = this.cfg_python_input.read(cx).text().to_string();
    let timeout = this.cfg_timeout_input.read(cx).text().to_string();
    let ocr_mode = this.cfg_ocr_mode_input.read(cx).text().to_string();
    let ocr_model = this.cfg_ocr_model_input.read(cx).text().to_string();
    match this
        .state
        .save_desktop_settings(&py, &timeout, &ocr_mode, &ocr_model)
    {
        Ok(()) => this.state.set_info("desktop.config.json を保存しました"),
        Err(e) => this.state.set_error(format!("{e}")),
    }
    cx.notify();
}

/// 旧 UI の「優先度カラー」セクション（4 段階の配色・ショートカットキー・行プレビュー）。
fn priority_colors_panel(cx: &mut Context<EventAutoPinApp>) -> Div {
    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_header_with_help(
            "優先度カラー",
            "help-priority-colors",
            HELP_PRIORITY_COLORS,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(PRIORITY_OPTIONS.iter().enumerate().map(|(i, opt)| {
                    let hex = to_hex(opt.color);
                    let row_start = eap_core::row_theme::mix(opt.color, 0.24, BG_SURFACE);
                    let row_end = eap_core::row_theme::mix(opt.color, 0.08, BG_SURFACE);
                    div()
                        .min_w(px(150.0))
                        .flex_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .bg(row_gradient(row_start, row_end))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .child(div().w(px(5.0)).h_full().bg(rgb(opt.color)))
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .flex()
                                .items_center()
                                .justify_between()
                                .flex_1()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(px(12.0))
                                                .h(px(12.0))
                                                .rounded_sm()
                                                .bg(rgb(opt.color)),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child(opt.label),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(rgb(BG_ELEVATED))
                                                .border_1()
                                                .border_color(rgb(BORDER_STRONG))
                                                .text_xs()
                                                .text_color(rgb(TEXT_PRIMARY))
                                                .child(format!("{}", i + 1)),
                                        )
                                        .child(
                                            div().text_xs().text_color(rgb(TEXT_MUTED)).child(hex),
                                        ),
                                ),
                        )
                })),
        )
}

/// 旧 UI の「キーボードショートカット」一覧表（Wave 1 実装済みショートカットを網羅）。
fn shortcuts_table_panel() -> Div {
    const ROWS: [(&str, &str); 19] = [
        ("Alt + 1", "クロール実行タブ"),
        ("Alt + 2", "サークルリスト編集タブ"),
        ("Alt + 3", "マップ編集タブ"),
        ("Alt + 4", "過去出展検索タブ"),
        ("Alt + 5", "モバイル連携タブ"),
        ("Alt + 6", "設定タブ"),
        ("Ctrl + Tab", "次のタブへ移動"),
        ("Ctrl + Shift + Tab", "前のタブへ移動"),
        ("Tab / Shift + Tab", "フォーカス移動（次 / 前）"),
        ("Ctrl + Enter", "巡回・解析を実行開始"),
        ("↑ / ↓", "サークル行を上下移動"),
        ("← / →", "マップ切替 / 画像ビューア前後移動"),
        ("Enter", "サークル詳細（頒布物）を展開・折りたたみ"),
        ("1 〜 4", "優先度ドロップダウン表示中に優先度を即決"),
        ("F2", "選択中イベントをインライン編集"),
        ("Delete", "選択中イベントの削除確認"),
        ("Ctrl + S", "現在のイベントを手動保存"),
        ("F5", "データ・設定を再読み込み"),
        (
            "Escape",
            "ポップオーバー / メニュー / フォーム / ビューアを閉じる",
        ),
    ];

    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_title("キーボードショートカット"))
        .child(
            div()
                .w_full()
                .max_w(px(640.0))
                .rounded_sm()
                .border_1()
                .border_color(rgb(BORDER_SUBTLE))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    // テーブルヘッダ
                    div()
                        .px_3()
                        .py_1()
                        .bg(rgb(BG_ELEVATED))
                        .border_b_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .w(px(180.0))
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .child("キー"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_SECONDARY))
                                .child("操作"),
                        ),
                )
                .children(ROWS.iter().enumerate().map(|(idx, (keys, desc))| {
                    div()
                        .px_3()
                        .py(px(5.0))
                        .bg(rgb(if idx % 2 == 0 { BG_SURFACE } else { BG_BASE }))
                        .border_t_1()
                        .border_color(rgb(BORDER_SUBTLE))
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div().w(px(180.0)).flex().child(
                                div()
                                    .px_2()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(rgb(BG_ELEVATED))
                                    .border_1()
                                    .border_color(rgb(BORDER_STRONG))
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT_PRIMARY))
                                    .child(*keys),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(TEXT_SECONDARY))
                                .child(*desc),
                        )
                })),
        )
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
                    choice_chip(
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
                                choice_chip(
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
                        choice_chip(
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
                    choice_chip(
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

    panel()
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
                            d.child(help_btn("help-ai-roles", HELP_AI_ROLES, cx))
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
        .when(unconfigured, |el| {
            el.child(
                btn(("btn-role-defaults", index), "現行の既定値を入れる").on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(draft) = this.state.settings.roles.get_mut(index) {
                            draft.fill_defaults();
                        }
                        this.sync_role_inputs(index, cx);
                        cx.notify();
                    },
                )),
            )
        })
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
                            toggle_chip(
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
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    btn_primary(("btn-save-role", index), "この設定を保存").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.save_role_from_inputs(index, cx);
                        },
                    )),
                )
                .child(
                    btn(("btn-reload-role", index), "保存済みに戻す").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.state.reload_settings();
                            this.sync_role_inputs(index, cx);
                            cx.notify();
                        },
                    )),
                ),
        )
}

/// プロバイダー API のモデル一覧の取得。一覧の GET だけで、モデルは呼び出さない。
fn catalog_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let running = matches!(app.state.extras.catalog, CatalogState::Running);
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
    panel()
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
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    btn_primary("btn-fetch-catalog", "モデル一覧を更新")
                        .when(running, |b| b.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.run_catalog_fetch(cx))),
                )
                .child(status),
        )
}

/// 自己更新。公開リポジトリの `latest.json` を確認し、新しい版を取得して、終了後に差し替える。
fn update_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let version = env!("CARGO_PKG_VERSION");
    let busy = matches!(
        app.state.extras.update,
        UpdateState::Checking | UpdateState::Downloading(_)
    );
    let mut actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
        .child(
            div()
                .text_sm()
                .text_color(rgb(TEXT_SECONDARY))
                .child(format!("バージョン: v{version}")),
        )
        .child(
            btn("btn-update-check", "更新を確認")
                .when(busy, |b| b.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.run_update_check(cx))),
        );
    let status: Option<gpui::AnyElement> = match &app.state.extras.update {
        UpdateState::Idle => None,
        UpdateState::Checking => Some(
            div()
                .text_xs()
                .text_color(rgb(ACCENT))
                .child("確認中…")
                .into_any_element(),
        ),
        UpdateState::Checked(info) if info.available => {
            actions = actions.child(
                btn_primary("btn-update-download", "ダウンロード")
                    .on_click(cx.listener(|this, _, _, cx| this.run_update_download(cx))),
            );
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(badge(
                        format!("新しい版 {} あり（現在 {}）", info.latest, info.current),
                        rgb(WARNING),
                    ))
                    .child(caption(info.notes.clone()))
                    .into_any_element(),
            )
        }
        UpdateState::Checked(info) => Some(
            div()
                .text_xs()
                .text_color(rgb(SUCCESS))
                .child(format!(
                    "最新です（現在 {} / 公開 {}）",
                    info.current, info.latest
                ))
                .into_any_element(),
        ),
        UpdateState::Downloading(info) => Some(
            div()
                .text_xs()
                .text_color(rgb(ACCENT))
                .child(format!("{} をダウンロード中…", info.latest))
                .into_any_element(),
        ),
        UpdateState::Ready(info) => {
            actions = actions.child(
                btn_primary("btn-update-apply", "適用して再起動")
                    .on_click(cx.listener(|this, _, _, cx| this.apply_update_and_quit(cx))),
            );
            Some(
                div()
                    .text_xs()
                    .text_color(rgb(SUCCESS))
                    .child(format!(
                        "{} の準備完了（「適用して再起動」で更新）",
                        info.latest
                    ))
                    .into_any_element(),
            )
        }
        UpdateState::Failed(reason) => Some(
            div()
                .text_xs()
                .text_color(rgb(DANGER))
                .child(format!("更新失敗: {reason}"))
                .into_any_element(),
        ),
    };
    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_header_with_help(
            "アプリ情報",
            "help-update",
            HELP_UPDATE,
            cx,
        ))
        .child(actions)
        .when_some(status, |el, s| el.child(s))
}

/// Grok 検索の方式と、送信しない利用可否の確認（トグル・方式切替で即時保存）。
fn grok_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let settings = &app.state.settings;
    let enabled = settings.grok_enabled;
    let mode = settings.grok_mode.clone();
    let running = app.state.grok_probe.is_running();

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

    panel()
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
                    toggle_chip("grok-enabled", "Grok検索", enabled).on_click(cx.listener(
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
                    choice_chip(("grok-mode", i), name.to_uppercase(), mode == name).on_click(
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
                }))
                .child(
                    btn(
                        "btn-probe-grok",
                        if running {
                            "確認中…"
                        } else {
                            "疎通確認"
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_grok_probe(cx);
                    })),
                ),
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
    panel()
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
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    btn("btn-cookie-refresh", "Cookieフォルダを再確認").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state.refresh_cookie_status();
                            cx.notify();
                        },
                    )),
                )
                .child(
                    btn(
                        "btn-cookie-copy-command",
                        "取得コマンドをコピー（コマンド文字列のみ）",
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                            eap_store::cookie::CONSOLE_COMMAND.to_string(),
                        ));
                        this.state
                            .set_info("Cookie取得コマンドをコピーしました（コマンド文字列のみ）");
                        cx.notify();
                    })),
                ),
        )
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
    panel()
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
                .child(
                    btn_primary("btn-save-event-monitor", "保存").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.save_event_monitor_from_input(cx);
                        },
                    )),
                )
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
