//! タブ 6: 設定画面。desktop.config.json、LLM の role（プロバイダー・モデル・推論強度・予備）、
//! Grok 検索の方式と疎通確認、`.env` の API キーと EventMonitor の場所、X Cookie の簡易確認、
//! circle_master。保存は `config.yaml` / `.env` の現行と同じキーへ、他の項目を残して書く。

use eap_core::llm_settings::{
    GROK_SEARCH_MODES, PROVIDERS, ROLES, Slot, Which, efforts_for, model_suggestions, role_label,
};
use eap_pipeline::model_catalog::CatalogModel;
use eap_store::env_file::EnvKeys;
use gpui::{Context, Div, IntoElement, Window, div, prelude::*, px, rgb};

use crate::app::EventAutoPinApp;
use crate::features::{CatalogState, UpdateState};
use crate::settings_model::ProbeState;
use crate::theme::{
    ACCENT, BG_BASE, BG_ELEVATED, BG_SURFACE, BORDER_SUBTLE, DANGER, SUCCESS, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, WARNING, badge, btn, btn_primary, choice_chip, panel,
    toggle_chip,
};

fn section_title(text: &'static str) -> Div {
    div()
        .text_base()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(TEXT_PRIMARY))
        .child(text)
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
    let yaml_preview: String = app
        .state
        .config_yaml_raw
        .lines()
        .take(36)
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
            // 1. desktop.config.json 設定
            panel()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child("デスクトップ動作設定（desktop.config.json）"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(TEXT_MUTED))
                        .child(format!("データルート: {}", app.state.root.path().display())),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("Python 実行ファイル"))
                                .child(app.cfg_python_input.clone()),
                        )
                        .child(
                            div()
                                .w(px(160.0))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("タイムアウト (ms)"))
                                .child(app.cfg_timeout_input.clone()),
                        )
                        .child(
                            div()
                                .w(px(140.0))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("Unlimited OCR モード"))
                                .child(app.cfg_ocr_mode_input.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("Unlimited OCR モデル"))
                                .child(app.cfg_ocr_model_input.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("感想フォルダ（Foam の Inbox。頒布物の「感想」ボタンがここへノートを作ります）"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().child(app.cfg_foam_input.clone()))
                                .child(btn("btn-save-foam", "感想フォルダを保存").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        let dir = this.cfg_foam_input.read(cx).text().to_string();
                                        match this.state.save_foam_dir(&dir) {
                                            Ok(()) => this
                                                .state
                                                .set_info("感想フォルダを保存しました（desktop.config.json）"),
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
                        .items_center()
                        .gap_2()
                        .child(btn("btn-ocr-doctor", "Unlimited OCR の環境を診断").on_click(
                            cx.listener(|this, _, _, cx| {
                                let job = this.state.enqueue_ocr_doctor();
                                this.after_enqueue("Unlimited OCR の診断", job, cx);
                            }),
                        ))
                        .child(caption(
                            "保存済みの設定で、専用環境（venv・モデル・CUDA）を読み取りだけで確認します。結果は「収集・解析キュー」のログに出ます",
                        )),
                )
                .child(
                    div().child(btn_primary("btn-save-desktop-cfg", "desktop.config.json を保存").on_click(
                        cx.listener(|this, _, _, cx| {
                            let py = this.cfg_python_input.read(cx).text().to_string();
                            let timeout = this.cfg_timeout_input.read(cx).text().to_string();
                            let ocr_mode = this.cfg_ocr_mode_input.read(cx).text().to_string();
                            let ocr_model = this.cfg_ocr_model_input.read(cx).text().to_string();
                            match this
                                .state
                                .save_desktop_settings(&py, &timeout, &ocr_mode, &ocr_model)
                            {
                                Ok(()) => this
                                    .state
                                    .set_info("desktop.config.json を保存しました（未知キー保持）"),
                                Err(e) => this.state.set_error(format!("{e}")),
                            }
                            cx.notify();
                        }),
                    )),
                ),
        )
        .child(catalog)
        .children(role_cards)
        .child(grok)
        .child(
            // config.yaml の直接編集（上のフォームに無いキーの追記・更新用）と現在の内容
            panel()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(section_title("config.yaml の直接編集（未知キー・順序を保持してマージ保存）"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().child(app.cfg_yaml_patch_input.clone()))
                        .child(btn_primary("btn-merge-yaml", "config.yaml へマージ保存").on_click(
                            cx.listener(|this, _, _, cx| {
                                let patch = this.cfg_yaml_patch_input.read(cx).text().to_string();
                                if patch.trim().is_empty() {
                                    this.state.set_error("更新する YAML キーを入力してください");
                                    cx.notify();
                                    return;
                                }
                                match this.state.save_config_yaml_patch(&patch) {
                                    Ok(()) => {
                                        this.cfg_yaml_patch_input.update(cx, |i, cx| i.clear(cx));
                                        this.state.set_info(
                                            "config.yaml へ安全にマージ保存しました（未知キー保持）",
                                        );
                                    }
                                    Err(e) => this.state.set_error(format!("YAML 保存エラー: {e}")),
                                }
                                cx.notify();
                            }),
                        )),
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
            // 3. .env API キー管理（マスク表示・未知キー保持）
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
                                .text_base()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(TEXT_PRIMARY))
                                .child("API キー管理（.env / 未知キー・コメント保持）"),
                        )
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
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("OPENAI_API_KEY"))
                                        .child(app.env_openai_input.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("GEMINI_API_KEY"))
                                        .child(app.env_gemini_input.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("ANTHROPIC_API_KEY"))
                                        .child(app.env_anthropic_input.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(div().text_xs().text_color(rgb(TEXT_SECONDARY)).child("XAI_API_KEY"))
                                        .child(app.env_xai_input.clone()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(btn_primary("btn-save-env", ".env を保存").on_click(cx.listener(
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
                                    Ok(true) => this
                                        .state
                                        .set_info(".env を安全に更新しました（他キー・コメント保持）"),
                                    Ok(false) => this.state.set_info(".env に変更はありません"),
                                    Err(e) => this.state.set_error(format!("{e}")),
                                }
                                cx.notify();
                            },
                        )))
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
        .child(monitor)
        .child(cookie)
        .child(updater)
        .child(
            // 4. circle_master.json / default_cuts 統計
            panel()
                .p_4()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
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
                                    "状態: {} | 登録サークル: {} 件 | 標準カット紐付: {} 件 | default_cuts ファイル: {} 件",
                                    if cm.existed { "存在" } else { "未作成" },
                                    cm.total_circles,
                                    cm.default_cuts_registered,
                                    cm.default_cut_files
                                )),
                        ),
                ),
        )
        .into_any_element()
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
                        .text_sm()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(TEXT_PRIMARY))
                        .child(format!("AI設定: {}", role_label(role))),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .when(unconfigured, |d| {
                            d.child(badge("未設定（既定値を入れて選べます）", rgb(WARNING)))
                        })
                        .when(dirty, |d| d.child(badge("未保存の変更あり", rgb(WARNING)))),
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
        CatalogState::Idle => caption(
            "未取得です。「モデル一覧を更新」を押すと、.env に設定済みの API キーで各社の一覧を 1 回だけ取得します（モデルは呼び出しません）。",
        )
        .into_any_element(),
        CatalogState::Running => div()
            .text_xs()
            .text_color(rgb(ACCENT))
            .child("取得しています...")
            .into_any_element(),
        CatalogState::Done(catalog) => div()
            .text_xs()
            .text_color(rgb(SUCCESS))
            .child(catalog.summary())
            .into_any_element(),
        CatalogState::Failed(reason) => div()
            .text_xs()
            .text_color(rgb(DANGER))
            .child(format!("取得できませんでした: {reason}"))
            .into_any_element(),
    };
    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_title("モデル一覧（プロバイダー API から取得）"))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    btn_primary("btn-fetch-catalog", "モデル一覧を更新")
                        .when(running, |b| b.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.run_catalog_fetch(cx))),
                )
                .child(caption(
                    "取得できた一覧は、下の AI 設定の「取得済み」候補に出ます。取得できなかった provider は手入力できます。",
                )),
        )
        .child(status)
}

/// 自己更新。公開リポジトリの `latest.json` を確認し、新しい版を取得して、終了後に差し替える。
fn update_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let version = env!("CARGO_PKG_VERSION");
    let busy = matches!(
        app.state.extras.update,
        UpdateState::Checking | UpdateState::Downloading(_)
    );
    let mut actions = div().flex().items_center().gap_2().child(
        btn("btn-update-check", "更新を確認")
            .when(busy, |b| b.opacity(0.5))
            .on_click(cx.listener(|this, _, _, cx| this.run_update_check(cx))),
    );
    let status: gpui::AnyElement = match &app.state.extras.update {
        UpdateState::Idle => caption(format!(
            "現在の版: {version}。「更新を確認」で公開リポジトリの latest.json を 1 回だけ取得します。"
        ))
        .into_any_element(),
        UpdateState::Checking => div()
            .text_xs()
            .text_color(rgb(ACCENT))
            .child("確認しています...")
            .into_any_element(),
        UpdateState::Checked(info) if info.available => {
            actions = actions.child(btn_primary("btn-update-download", "ダウンロード").on_click(
                cx.listener(|this, _, _, cx| this.run_update_download(cx)),
            ));
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(badge(
                    format!("新しい版 {} があります（現在 {}）", info.latest, info.current),
                    rgb(WARNING),
                ))
                .child(caption(info.notes.clone()))
                .into_any_element()
        }
        UpdateState::Checked(info) => div()
            .text_xs()
            .text_color(rgb(SUCCESS))
            .child(format!("最新です（現在 {}、公開されている版 {}）", info.current, info.latest))
            .into_any_element(),
        UpdateState::Downloading(info) => div()
            .text_xs()
            .text_color(rgb(ACCENT))
            .child(format!("{} をダウンロードしています...", info.latest))
            .into_any_element(),
        UpdateState::Ready(info) => {
            actions = actions.child(btn_primary("btn-update-apply", "適用して再起動").on_click(
                cx.listener(|this, _, _, cx| this.apply_update_and_quit(cx)),
            ));
            div()
                .text_xs()
                .text_color(rgb(SUCCESS))
                .child(format!(
                    "{} をダウンロードしました。「適用して再起動」でアプリを終了し、差し替えて起動し直します（未保存の変更が無いこと）。",
                    info.latest
                ))
                .into_any_element()
        }
        UpdateState::Failed(reason) => div()
            .text_xs()
            .text_color(rgb(DANGER))
            .child(format!("更新に失敗しました: {reason}"))
            .into_any_element(),
    };
    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .child(section_title("アプリの更新"))
        .child(actions)
        .child(status)
        .child(caption(
            "更新は配布版（EventAutoPin.exe）でだけ使えます。取得先は公開リポジトリのリリースに限り、取得したファイルは実行ファイルの形式を確かめてから適用します。",
        ))
}

/// Grok 検索の方式と、送信しない利用可否の確認。
fn grok_panel(app: &EventAutoPinApp, cx: &mut Context<EventAutoPinApp>) -> Div {
    let settings = &app.state.settings;
    let enabled = settings.grok_enabled;
    let mode = settings.grok_mode.clone();
    let running = app.state.grok_probe.is_running();

    let result: gpui::AnyElement = match &settings.probe {
        ProbeState::Idle => {
            caption("未確認（「疎通確認」を押すと、送信せずに利用可否だけを1回確認します）")
                .into_any_element()
        }
        ProbeState::Running { mode } => div()
            .text_xs()
            .text_color(rgb(ACCENT))
            .child(format!(
                "Grok検索（{}）の利用可否を確認中…",
                mode.to_uppercase()
            ))
            .into_any_element(),
        ProbeState::Failed { reason, .. } => div()
            .text_xs()
            .text_color(rgb(DANGER))
            .child(format!("Grok検索の確認に失敗しました: {reason}"))
            .into_any_element(),
        ProbeState::Done { probe, .. } => div()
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
    };

    panel()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_title(
            "Grok 検索（config.yaml の use_grok_search / grok_search_mode）",
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    toggle_chip("grok-enabled", "Grok検索を使う", enabled).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state.settings.grok_enabled = !this.state.settings.grok_enabled;
                            cx.notify();
                        },
                    )),
                )
                .child(div().w(px(12.0)))
                .children(GROK_SEARCH_MODES.iter().enumerate().map(|(i, name)| {
                    let name = *name;
                    choice_chip(("grok-mode", i), name.to_uppercase(), mode == name).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.state.settings.grok_mode = name.to_string();
                            cx.notify();
                        }),
                    )
                })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    btn_primary("btn-save-grok", "Grok設定を保存").on_click(cx.listener(
                        |this, _, _, cx| {
                            let (enabled, mode) = (
                                this.state.settings.grok_enabled,
                                this.state.settings.grok_mode.clone(),
                            );
                            match this.state.save_grok_search(enabled, &mode) {
                                Ok(()) => this.state.set_info(
                                    "Grok検索の設定を保存しました（config.yaml の他の項目は保持）",
                                ),
                                Err(e) => this.state.set_error(format!("{e}")),
                            }
                            cx.notify();
                        },
                    )),
                )
                .child(
                    btn(
                        "btn-probe-grok",
                        if running {
                            "確認中…"
                        } else {
                            "疎通確認（送信しません）"
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        // 押すたびに 1 回だけ確認する。実行中の連打は無視する。
                        this.run_grok_probe(cx);
                    })),
                ),
        )
        .child(result)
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
                .items_center()
                .justify_between()
                .child(section_title("X Cookie（cookies/ フォルダ）"))
                .child(badge(
                    format!("正常 / 検出: {headline}"),
                    if failed {
                        rgb(DANGER)
                    } else if ready {
                        rgb(SUCCESS)
                    } else {
                        rgb(WARNING)
                    },
                )),
        )
        .child(caption(
            "プロジェクトの cookies/ フォルダに Netscape 形式の .txt（最大2MB）を置くと、実行時に自動検出します。実際のログインは行わず、ファイル名・Cookie の値は画面にもログにも出しません。",
        ))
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
                .child(btn("btn-cookie-refresh", "Cookieフォルダを再確認").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.state.refresh_cookie_status();
                        cx.notify();
                    }),
                ))
                .child(
                    btn("btn-cookie-copy-command", "取得コマンドをコピー（コマンド文字列のみ）")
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
        .child(caption(
            "ブラウザのConsoleで実行すると、そのページのCookie（HttpOnlyを除く）をNetscape形式の cookies.txt として保存します。HttpOnly Cookieは取得できないため、完全な認証Cookieの取得は保証されません。",
        ))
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
                .items_center()
                .justify_between()
                .child(section_title("EventMonitor 連携（.env の EVENT_AUTOPIN_EVENT_MONITOR_PATH）"))
                .child(badge(saved.label(), color(&saved))),
        )
        .child(caption(
            "EventMonitor のチェックアウトの絶対パス。配下に venv の Python と src/event_post_candidates.py が必要です。空にして保存すると連携を無効にし、通常の探索だけを使います。保存は .env のこのキーだけを更新します。",
        ))
        .child(app.event_monitor_input.clone())
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(btn_primary("btn-save-event-monitor", "EventMonitor の場所を保存").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.save_event_monitor_from_input(cx);
                    }),
                ))
                .when(dirty, |d| {
                    d.child(div().flex().items_center().gap_2().child(badge("未保存の変更あり", rgb(WARNING))).child(
                        div().text_xs().text_color(color(&live)).child(format!("入力中: {}", live.label())),
                    ))
                }),
        )
}
